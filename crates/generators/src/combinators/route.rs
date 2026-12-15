use super::{Pair, Soonest, pair};
use crate::generator::unshare;
use crate::{Ctx, Event, Gen, Next, NodeState, WorkerSet};
use random::Choices;
use std::sync::Arc;
use types::{NodeId, WorkerId};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Clients,
    Faults,
    Node(NodeId),
    Ready,
}
impl Route {
    fn admits(self, ctx: &Ctx, w: WorkerId) -> bool {
        match self {
            Route::Clients => w != ctx.fault_worker(),
            Route::Faults => w == ctx.fault_worker(),
            Route::Node(n) => ctx.node_of(w) == Some(n),
            Route::Ready => ctx.node_of(w).is_none_or(|n| ctx.node_state(n) == NodeState::Ready),
        }
    }
    fn hears(self, ctx: &Ctx, w: WorkerId) -> bool {
        self == Route::Ready || self.admits(ctx, w)
    }
}
#[derive(Debug, Clone)]
pub struct Restrict<G> {
    route: Route,
    inner: G,
}
pub fn clients<G: Gen>(g: G) -> Restrict<G> {
    Restrict { route: Route::Clients, inner: g }
}
pub fn faults<G: Gen>(g: G) -> Restrict<G> {
    Restrict { route: Route::Faults, inner: g }
}
pub fn on_node<G: Gen>(n: NodeId, g: G) -> Restrict<G> {
    Restrict { route: Route::Node(n), inner: g }
}
pub fn on_ready<G: Gen>(g: G) -> Restrict<G> {
    Restrict { route: Route::Ready, inner: g }
}
impl<G: Gen> Restrict<G> {
    fn view(&self, ctx: &Ctx) -> Ctx {
        let route = self.route;
        ctx.restrict_by(|c, w| route.admits(c, w))
    }
}
impl<G: Gen> Gen for Restrict<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let route = self.route;
        self.inner.op(&self.view(ctx), rng).map(|inner| Restrict { route, inner })
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        if let Some(w) = event.worker()
            && !self.route.hears(ctx, w)
        {
            return Some(self);
        }
        let view = self.view(ctx);
        let route = self.route;
        let inner = self.inner.update(&view, event)?;
        Some(Restrict { route, inner })
    }
}
#[derive(Debug, Clone)]
enum Slot<G> {
    Fresh,
    Live(Arc<G>),
    Done,
}
#[derive(Debug, Clone)]
pub struct EachWorker<G> {
    fresh: G,
    slots: Vec<Slot<G>>,
}
pub fn each_worker<G: Gen>(g: G) -> EachWorker<G> {
    EachWorker { fresh: g, slots: Vec::new() }
}
impl<G: Gen> EachWorker<G> {
    fn sized(&self, ctx: &Ctx) -> EachWorker<G> {
        let mut at = self.clone();
        let n = ctx.worker_count() as usize;
        if at.slots.len() < n {
            at.slots.resize(n, Slot::Fresh);
        }
        at
    }
    fn all_done(&self, ctx: &Ctx) -> bool {
        ctx.workers().iter().all(|w| matches!(self.slots.get(w.0 as usize), Some(Slot::Done)))
    }
}
impl<G: Gen> Gen for EachWorker<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let mut at = self.sized(ctx);
        let mut soonest = Soonest::new(ctx.time());
        for w in ctx.free().iter() {
            let i = w.0 as usize;
            let view = ctx.restrict(&WorkerSet::one(w));
            let next = match &at.slots[i] {
                Slot::Fresh => at.fresh.op(&view, rng),
                Slot::Live(g) => g.op(&view, rng),
                Slot::Done => continue,
            };
            match next {
                Next::Op(op, g) => soonest.offer(op.time, (i, op, g), rng),
                Next::Pending(g) => at.slots[i] = Slot::Live(Arc::new(g)),
                Next::Done => at.slots[i] = Slot::Done,
            }
        }
        if let Some((i, op, g)) = soonest.take() {
            at.slots[i] = Slot::Live(Arc::new(g));
            return Next::Op(op, at);
        }
        if at.all_done(ctx) { Next::Done } else { Next::Pending(at) }
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        let mut at = self.sized(ctx);
        let workers: Vec<WorkerId> = match event.worker() {
            Some(w) if ctx.workers().contains(w) => vec![w],
            Some(_) => return Some(self),
            None => ctx.workers().iter().collect(),
        };
        for w in workers {
            let i = w.0 as usize;
            let view = ctx.restrict(&WorkerSet::one(w));
            let g = match std::mem::replace(&mut at.slots[i], Slot::Done) {
                Slot::Fresh if event.worker().is_none() => {
                    at.slots[i] = Slot::Fresh;
                    continue;
                }
                Slot::Fresh => at.fresh.clone(),
                Slot::Live(g) => unshare(g),
                Slot::Done => continue,
            };
            if let Some(g) = g.update(&view, event) {
                at.slots[i] = Slot::Live(Arc::new(g));
            }
        }
        (!at.all_done(ctx)).then_some(at)
    }
}
#[derive(Debug, Clone)]
pub struct EachNode<G> {
    fresh: G,
    slots: Vec<Slot<G>>,
}
pub fn each_node<G: Gen>(g: G) -> EachNode<G> {
    EachNode { fresh: g, slots: Vec::new() }
}
impl<G: Gen> EachNode<G> {
    fn sized(&self, ctx: &Ctx) -> EachNode<G> {
        let mut at = self.clone();
        let n = ctx.topology().nodes() as usize;
        if at.slots.len() < n {
            at.slots.resize(n, Slot::Fresh);
        }
        at
    }
    fn view(ctx: &Ctx, n: NodeId) -> Ctx {
        ctx.restrict_by(|c, w| c.node_of(w) == Some(n))
    }
    fn all_done(&self, ctx: &Ctx) -> bool {
        ctx.topology().node_ids().all(|n| {
            matches!(self.slots.get(n.0 as usize), Some(Slot::Done))
                || Self::view(ctx, n).workers().is_empty()
        })
    }
}
impl<G: Gen> Gen for EachNode<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let mut at = self.sized(ctx);
        let mut soonest = Soonest::new(ctx.time());
        for n in ctx.topology().node_ids() {
            let i = n.0 as usize;
            let view = Self::view(ctx, n);
            if view.workers().is_empty() {
                continue;
            }
            let next = match &at.slots[i] {
                Slot::Fresh => at.fresh.op(&view, rng),
                Slot::Live(g) => g.op(&view, rng),
                Slot::Done => continue,
            };
            match next {
                Next::Op(op, g) => soonest.offer(op.time, (i, op, g), rng),
                Next::Pending(g) => at.slots[i] = Slot::Live(Arc::new(g)),
                Next::Done => at.slots[i] = Slot::Done,
            }
        }
        if let Some((i, op, g)) = soonest.take() {
            at.slots[i] = Slot::Live(Arc::new(g));
            return Next::Op(op, at);
        }
        if at.all_done(ctx) { Next::Done } else { Next::Pending(at) }
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        let mut at = self.sized(ctx);
        let nodes: Vec<NodeId> = match event.worker() {
            Some(w) if ctx.workers().contains(w) => match ctx.node_of(w) {
                Some(n) => vec![n],
                None => return Some(self),
            },
            Some(_) => return Some(self),
            None => ctx.topology().node_ids().collect(),
        };
        for n in nodes {
            let i = n.0 as usize;
            let g = match std::mem::replace(&mut at.slots[i], Slot::Done) {
                Slot::Fresh => at.fresh.clone(),
                Slot::Live(g) => unshare(g),
                Slot::Done => continue,
            };
            if let Some(g) = g.update(&Self::view(ctx, n), event) {
                at.slots[i] = Slot::Live(Arc::new(g));
            }
        }
        (!at.all_done(ctx)).then_some(at)
    }
}
#[derive(Debug, Clone)]
pub struct Reserve<A, B> {
    n: usize,
    a: Option<A>,
    b: Option<B>,
    group: Option<WorkerSet>,
}
pub fn reserve<A: Gen, B: Gen<Call = A::Call>>(n: usize, a: A, rest: B) -> Reserve<A, B> {
    Reserve { n, a: Some(a), b: Some(rest), group: None }
}
impl<A: Gen, B: Gen<Call = A::Call>> Reserve<A, B> {
    fn grouped(&self, ctx: &Ctx) -> (Reserve<A, B>, WorkerSet) {
        let mut at = self.clone();
        let group = at
            .group
            .get_or_insert_with(|| {
                let fault = ctx.fault_worker();
                ctx.workers().iter().filter(|&w| w != fault).take(self.n).collect()
            })
            .clone();
        (at, group)
    }
}
impl<A: Gen, B: Gen<Call = A::Call>> Gen for Reserve<A, B> {
    type Call = A::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let (at, group) = self.grouped(ctx);
        let rest = ctx.workers().difference(&group);
        let (va, vb) = (ctx.restrict(&group), ctx.restrict(&rest));
        match pair(at.a.as_ref(), &va, at.b.as_ref(), &vb, ctx.time(), rng) {
            Pair::Done => Next::Done,
            Pair::Pending(a, b) => Next::Pending(Reserve { a, b, ..at }),
            Pair::Op(op, a, b) => Next::Op(op, Reserve { a, b, ..at }),
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<A::Call>) -> Option<Self> {
        let (mut at, group) = self.grouped(ctx);
        let rest = ctx.workers().difference(&group);
        let (to_a, to_b) = match event.worker() {
            Some(w) => (group.contains(w), rest.contains(w)),
            None => (true, true),
        };
        if to_a {
            at.a = at.a.take().and_then(|a| a.update(&ctx.restrict(&group), event));
        }
        if to_b {
            at.b = at.b.take().and_then(|b| b.update(&ctx.restrict(&rest), event));
        }
        (at.a.is_some() || at.b.is_some()).then_some(at)
    }
}
