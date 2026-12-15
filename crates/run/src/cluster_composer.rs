use crate::composer::RunCall;
use generators::{Body, BoxGen, CallId, Ctx, Event, Gen, Next, NodeChange, NodeState, Op, Outcome};
use random::Choices;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use types::{NodeId, Phase, WorkerId};
use workloads::{Workload, WorkloadState};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Settle,
    Drive,
    Heal { sent: bool, done: bool },
    Final { queued: bool },
    Done,
}
#[derive(Debug, Clone)]
struct Recovery<I> {
    queue: VecDeque<(NodeId, I, Phase)>,
    running: BTreeMap<CallId, NodeId>,
    phase: Phase,
}
pub const SETTLE_GAP: u64 = 20_000_000;
#[derive(Debug, Clone)]
struct Settle<I> {
    intent: I,
    budget: u64,
    without: Option<NodeId>,
    since: Option<u64>,
    running: Option<CallId>,
    next_at: u64,
}
pub struct ClusterComposer<W: Workload> {
    w: W,
    max_events: u64,
    state: Arc<WorkloadState>,
    drive: BoxGen<RunCall<W::Intent>>,
    faults: Option<BoxGen<RunCall<W::Intent>>>,
    stage: Stage,
    nodes: BTreeSet<NodeId>,
    recovery: Option<Recovery<W::Intent>>,
    settle: Option<Settle<W::Intent>>,
    set_up: bool,
    setup_ok: usize,
    setup_queued: bool,
    events: u64,
}
impl<W: Workload + Clone> Clone for ClusterComposer<W> {
    fn clone(&self) -> Self {
        ClusterComposer {
            w: self.w.clone(),
            max_events: self.max_events,
            state: Arc::clone(&self.state),
            drive: self.drive.clone(),
            faults: self.faults.clone(),
            stage: self.stage,
            nodes: self.nodes.clone(),
            recovery: self.recovery.clone(),
            settle: self.settle.clone(),
            set_up: self.set_up,
            setup_ok: self.setup_ok,
            setup_queued: self.setup_queued,
            events: self.events,
        }
    }
}
impl<W: Workload> std::fmt::Debug for ClusterComposer<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClusterComposer").field("stage", &self.stage).finish_non_exhaustive()
    }
}
impl<W: Workload + Clone> ClusterComposer<W> {
    #[must_use]
    pub fn new(
        w: W,
        nodes: impl IntoIterator<Item = NodeId>,
        max_events: u64,
        drive: BoxGen<RunCall<W::Intent>>,
        faults: Option<BoxGen<RunCall<W::Intent>>>,
    ) -> ClusterComposer<W> {
        let set_up = w.setup().is_empty();
        ClusterComposer {
            set_up,
            setup_ok: 0,
            setup_queued: false,
            w,
            max_events,
            state: Arc::new(WorkloadState::new()),
            drive,
            faults,
            stage: Stage::Drive,
            nodes: nodes.into_iter().collect(),
            recovery: None,
            settle: None,
            events: 0,
        }
    }
    #[must_use]
    pub fn settled(self, intent: W::Intent, budget: u64) -> ClusterComposer<W> {
        self.settled_without(intent, budget, None)
    }
    #[must_use]
    pub fn settled_without(
        mut self,
        intent: W::Intent,
        budget: u64,
        without: Option<NodeId>,
    ) -> ClusterComposer<W> {
        self.settle =
            Some(Settle { intent, budget, without, since: None, running: None, next_at: 0 });
        self.stage = Stage::Settle;
        self
    }
    #[must_use]
    pub fn warmed(mut self, keys: impl IntoIterator<Item = history::Key>) -> ClusterComposer<W> {
        let s = Arc::make_mut(&mut self.state);
        for k in keys {
            s.note(k);
        }
        self
    }
    fn end_drive(&mut self) {
        if matches!(self.stage, Stage::Drive | Stage::Settle) {
            self.stage = Stage::Heal { sent: false, done: false };
        }
    }
    fn ready(&self, ctx: &Ctx) -> BTreeSet<NodeId> {
        self.nodes.iter().copied().filter(|&n| ctx.node_state(n) == NodeState::Ready).collect()
    }
    fn queue_recovery(&mut self, ctx: &Ctx, phase: Phase) {
        let intents = self.w.recovery(&self.state);
        let mut r = self.recovery.take().unwrap_or(Recovery {
            queue: VecDeque::new(),
            running: BTreeMap::new(),
            phase,
        });
        r.phase = phase;
        let queued: BTreeSet<NodeId> = r.queue.iter().map(|(n, _, _)| *n).collect();
        let ready = self.ready(ctx);
        for &n in &ready {
            if queued.contains(&n) {
                continue;
            }
            for i in &intents {
                r.queue.push_back((n, i.clone(), phase));
            }
        }
        if phase == Phase::Recovery {
            self.queue_setup(&mut r, &ready);
        }
        self.recovery = Some(r);
        self.maybe_recovered();
    }
    fn queue_setup(&mut self, r: &mut Recovery<W::Intent>, ready: &BTreeSet<NodeId>) {
        let setting_up = r.queue.iter().any(|(_, _, p)| *p == Phase::Setup);
        if self.set_up || setting_up {
            return;
        }
        let Some(&n) = ready.iter().next() else { return };
        self.setup_ok = 0;
        self.setup_queued = true;
        for i in self.w.setup() {
            r.queue.push_back((n, i, Phase::Setup));
        }
    }
    fn maybe_recovered(&mut self) {
        if self.recovery.as_ref().is_some_and(|r| r.queue.is_empty() && r.running.is_empty()) {
            let phase = self.recovery.take().map(|r| r.phase);
            if phase == Some(Phase::Final) {
                self.stage = Stage::Done;
            }
        }
    }
    fn clients_free(ctx: &Ctx) -> bool {
        ctx.free().len() == ctx.workers().len()
    }
    fn worker_on(ctx: &Ctx, node: NodeId) -> Option<WorkerId> {
        let fw = ctx.fault_worker();
        ctx.free().iter().find(|&w| w != fw && ctx.node_of(w) == Some(node))
    }
}
impl<W: Workload + Clone> Gen for ClusterComposer<W> {
    type Call = RunCall<W::Intent>;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let mut me = self.clone();
        let now = ctx.time();
        let fw = ctx.fault_worker();
        if matches!(me.stage, Stage::Drive | Stage::Settle) && me.events >= me.max_events {
            me.end_drive();
        }
        if matches!(me.stage, Stage::Drive | Stage::Settle)
            && !me.set_up
            && !me.setup_queued
            && me.recovery.is_none()
        {
            let mut r = Recovery {
                queue: VecDeque::new(),
                running: BTreeMap::new(),
                phase: Phase::Recovery,
            };
            let ready = me.ready(ctx);
            me.queue_setup(&mut r, &ready);
            if !r.queue.is_empty() {
                me.recovery = Some(r);
            }
        }
        if let Some(r) = &me.recovery {
            let next = r.queue.iter().position(|(n, _, _)| Self::worker_on(ctx, *n).is_some());
            let Some(at) = next else { return Next::Pending(me) };
            let r = me.recovery.as_mut().expect("checked above");
            let Some((node, intent, phase)) = r.queue.remove(at) else { return Next::Pending(me) };
            let Some(worker) = Self::worker_on(ctx, node) else { return Next::Pending(me) };
            return Next::Op(Op::call(now, worker, RunCall::txn(intent, phase)), me);
        }
        match me.stage {
            Stage::Done => Next::Done,
            Stage::Settle => {
                let s = me.settle.as_mut().expect("the settle stage has its settle");
                if s.running.is_some() {
                    return Next::Pending(me);
                }
                let since = *s.since.get_or_insert(now);
                let at = s.next_at.max(now);
                if at.saturating_sub(since) >= s.budget {
                    me.end_drive();
                    return me.op(ctx, rng);
                }
                let without = s.without;
                let Some(worker) = ctx
                    .workers()
                    .iter()
                    .filter(|&w| w != fw)
                    .filter(|&w| without.is_none() || ctx.node_of(w) != without)
                    .min()
                else {
                    return Next::Pending(me);
                };
                if !ctx.free().contains(worker) {
                    return Next::Pending(me);
                }
                let intent = s.intent.clone();
                Next::Op(Op::call(at, worker, RunCall::txn(intent, Phase::Settle)), me)
            }
            Stage::Drive => {
                let drive = match self.drive.op(ctx, rng) {
                    Next::Op(op, g) => Some((op, g)),
                    Next::Pending(g) => {
                        me.drive = g;
                        None
                    }
                    Next::Done => {
                        me.end_drive();
                        return me.op(ctx, rng);
                    }
                };
                let fault = match &self.faults {
                    Some(f) => match f.op(ctx, rng) {
                        Next::Op(op, g) => Some((op, g)),
                        Next::Pending(g) => {
                            me.faults = Some(g);
                            None
                        }
                        Next::Done => {
                            me.faults = None;
                            None
                        }
                    },
                    None => None,
                };
                let at = |t: u64| t.max(now);
                match (fault, drive) {
                    (Some((f, fg)), Some((d, dg))) => {
                        if at(f.time) <= at(d.time) {
                            me.faults = Some(fg);
                            Next::Op(f, me)
                        } else {
                            me.drive = dg;
                            Next::Op(d, me)
                        }
                    }
                    (Some((f, fg)), None) => {
                        me.faults = Some(fg);
                        Next::Op(f, me)
                    }
                    (None, Some((d, dg))) => {
                        me.drive = dg;
                        Next::Op(d, me)
                    }
                    (None, None) => Next::Pending(me),
                }
            }
            Stage::Heal { sent: false, .. } => {
                if Self::clients_free(ctx) {
                    me.stage = Stage::Heal { sent: true, done: false };
                    return Next::Op(Op::call(now, fw, RunCall::HealAll), me);
                }
                Next::Pending(me)
            }
            Stage::Heal { sent: true, done } => {
                if done && me.ready(ctx) == me.nodes && Self::clients_free(ctx) {
                    me.stage = Stage::Final { queued: true };
                    me.queue_recovery(ctx, Phase::Final);
                    return me.op(ctx, rng);
                }
                Next::Pending(me)
            }
            Stage::Final { .. } => Next::Pending(me),
        }
    }
    fn update(mut self, ctx: &Ctx, event: &Event<RunCall<W::Intent>>) -> Option<Self> {
        self.events += 1;
        match event {
            Event::Invoked {
                call,
                worker,
                body: Body::Call(RunCall::Txn { intent, phase, .. }),
                ..
            } => {
                Arc::make_mut(&mut self.state).invoked(&self.w, intent);
                if *phase == Phase::Settle
                    && let Some(s) = &mut self.settle
                {
                    s.running = Some(*call);
                }
                if let Some(r) = &mut self.recovery
                    && matches!(phase, Phase::Recovery | Phase::Final | Phase::Setup)
                    && let Some(node) = ctx.node_of(*worker)
                {
                    r.running.insert(*call, node);
                }
            }
            Event::Completed {
                call,
                outcome,
                body: Body::Call(RunCall::Txn { phase, .. }),
                ..
            } => {
                if *phase == Phase::Settle
                    && let Some(s) = &mut self.settle
                    && s.running == Some(*call)
                {
                    s.running = None;
                    s.next_at = ctx.time().saturating_add(SETTLE_GAP);
                    if *outcome == Outcome::Ok && self.stage == Stage::Settle {
                        self.stage = Stage::Drive;
                    }
                }
                if *outcome == Outcome::Ok && *phase == Phase::Setup {
                    self.setup_ok += 1;
                    if self.setup_ok >= self.w.setup().len() {
                        self.set_up = true;
                    }
                }
                if let Some(r) = &mut self.recovery {
                    r.running.remove(call);
                }
                self.maybe_recovered();
            }
            Event::Completed { body: Body::Call(RunCall::HealAll), .. } => {
                if let Stage::Heal { sent: true, .. } = self.stage {
                    self.stage = Stage::Heal { sent: true, done: true };
                }
            }
            Event::Node { node, change } => {
                if !matches!(change, NodeChange::Left { .. }) {
                    self.nodes.insert(*node);
                }
                match change {
                    NodeChange::Launched => {}
                    NodeChange::Ready => {
                        if matches!(self.stage, Stage::Drive | Stage::Settle) {
                            self.queue_recovery(ctx, Phase::Recovery);
                        }
                    }
                    NodeChange::Died { .. } => {
                        if let Some(r) = &mut self.recovery {
                            r.queue.retain(|(n, _, _)| n != node);
                            r.running.retain(|_, n| n != node);
                        }
                        self.maybe_recovered();
                    }
                    NodeChange::Left { by } => {
                        self.nodes.remove(node);
                        self.nodes.insert(*by);
                        if let Some(r) = &mut self.recovery {
                            r.queue.retain(|(n, _, _)| n != node);
                            r.running.retain(|_, n| n != node);
                        }
                        self.maybe_recovered();
                    }
                }
            }
            _ => {}
        }
        if self.stage == Stage::Drive {
            match self.drive.clone().update(ctx, event) {
                Some(g) => self.drive = g,
                None => self.end_drive(),
            }
            if let Some(f) = self.faults.clone() {
                self.faults = f.update(ctx, event);
            }
        }
        Some(self)
    }
}
