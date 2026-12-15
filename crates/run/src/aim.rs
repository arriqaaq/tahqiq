use crate::composer::RunCall;
use faults::act::Act;
use generators::{Body, Ctx, Event, Gen, Nanos, Next};
use random::Choices;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use types::NodeId;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Aim {
    pub isolated: Nanos,
    pub after: Nanos,
    pub majority: Nanos,
}
impl Default for Aim {
    fn default() -> Aim {
        let ms = 1_000_000;
        Aim { isolated: 150 * ms, after: 500 * ms, majority: 500 * ms }
    }
}
#[derive(Debug, Clone)]
pub struct Aimed<G> {
    aim: Aim,
    last: Option<(Nanos, BTreeSet<NodeId>)>,
    inner: G,
}
pub fn aimed<G>(aim: Aim, g: G) -> Aimed<G> {
    Aimed { aim, last: None, inner: g }
}
impl<G> Aimed<G> {
    fn target(&self, ctx: &Ctx) -> Option<(bool, &BTreeSet<NodeId>)> {
        let (at, nodes) = self.last.as_ref()?;
        let now = ctx.time();
        let a = &self.aim;
        if now < at.saturating_add(a.isolated) {
            return Some((true, nodes));
        }
        let from = at.saturating_add(a.after);
        (now >= from && now < from.saturating_add(a.majority)).then_some((false, nodes))
    }
}
impl<I: generators::Payload, G: Gen<Call = RunCall<I>>> Gen for Aimed<G> {
    type Call = RunCall<I>;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let wrap = |inner| Aimed { aim: self.aim, last: self.last.clone(), inner };
        match self.target(ctx) {
            None => self.inner.op(ctx, rng).map(wrap),
            Some((inside, nodes)) => {
                let fw = ctx.fault_worker();
                let view = ctx.restrict_by(|c, w| {
                    w == fw || c.node_of(w).is_some_and(|n| nodes.contains(&n) == inside)
                });
                self.inner.op(&view, rng).map(wrap)
            }
        }
    }
    fn update(mut self, ctx: &Ctx, event: &Event<RunCall<I>>) -> Option<Self> {
        if let Event::Completed {
            body: Body::Call(RunCall::Fault { acted: Some(r), .. }), ..
        } = event
        {
            match &r.act {
                Act::Partition(p) => {
                    self.last = Some((ctx.time(), p.nodes.iter().copied().collect()));
                }
                Act::Pause { nodes } => {
                    self.last = Some((ctx.time(), nodes.iter().copied().collect()));
                }
                _ => {}
            }
        }
        let inner = self.inner.update(ctx, event)?;
        Some(Aimed { aim: self.aim, last: self.last, inner })
    }
}
