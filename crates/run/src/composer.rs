use crate::config::{KillConfig, MaintainConfig, NodeCallConfig};
use faults::phase::{Admit, Balance, Observed as Phased};
use generators::{Body, BoxGen, CallId, Ctx, Event, Gen, Nanos, Next, NodeChange, Op, Outcome};
use history::{Completion, Observed};
use random::{Choices, Stream};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;
use types::{NodeId, Phase};
use workloads::{Workload, WorkloadState};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KillWhy {
    Timer,
    Recovery,
    AfterAck,
    Heal,
    Replay,
}
#[derive(Debug, Clone, PartialEq)]
pub struct TxnResult {
    pub completion: Completion,
    pub observed: Observed,
}
#[derive(Debug, Clone, PartialEq)]
pub enum RunCall<I> {
    Txn { intent: I, phase: Phase, result: Option<Arc<TxnResult>> },
    Kill { node: NodeId, why: KillWhy, delay_ns: Nanos },
    Lifecycle { node: NodeId, call: NodeCall, kill_ns: Option<Nanos> },
    Verify { node: NodeId },
    Fault { call: faults::FaultCall, acted: Option<Arc<faults::Resolved>> },
    HealAll,
    Act { resolved: Arc<faults::Resolved> },
    Cut,
}
impl<I> RunCall<I> {
    #[must_use]
    pub fn txn(intent: I, phase: Phase) -> RunCall<I> {
        RunCall::Txn { intent, phase, result: None }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NodeCall {
    Maintain { action: String },
    Shutdown,
}
impl NodeCall {
    #[must_use]
    pub fn package(&self) -> &'static str {
        match self {
            NodeCall::Maintain { .. } => faults::act::MAINTAIN,
            NodeCall::Shutdown => faults::act::SHUTDOWN,
        }
    }
    #[must_use]
    pub fn cause(&self) -> history::KillCause {
        match self {
            NodeCall::Maintain { .. } => history::KillCause::Maintain,
            NodeCall::Shutdown => history::KillCause::Shutdown,
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub incarnations: u32,
    pub max_events: u64,
    pub max_vacuous: u32,
    pub progress: Option<Nanos>,
    pub verify: bool,
    pub defer: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Drive,
    Heal { sent: bool },
    Final,
    Verify { sent: bool },
    Done,
}
#[derive(Debug, Clone)]
struct Recovery<I> {
    queue: VecDeque<(I, Phase)>,
    running: BTreeSet<CallId>,
}
#[derive(Debug, Clone, Default)]
struct Stall {
    writes: BTreeSet<CallId>,
    fault: bool,
    accum: Nanos,
    since: Nanos,
}
impl Stall {
    fn advance(&mut self, now: Nanos) {
        if !self.writes.is_empty() && !self.fault {
            self.accum = self.accum.saturating_add(now.saturating_sub(self.since));
        }
        self.since = now.max(self.since);
    }
    fn due(&self, bound: Nanos) -> Option<Nanos> {
        (!self.writes.is_empty() && !self.fault)
            .then(|| self.since.saturating_add(bound.saturating_sub(self.accum)))
    }
}
pub struct Composer<W: Workload> {
    w: W,
    s: Arc<Settings>,
    state: Arc<WorkloadState>,
    drive: BoxGen<RunCall<W::Intent>>,
    kills: Option<KillGen>,
    calls: Vec<NodeCallGen>,
    dormant: Option<(Option<KillGen>, Vec<NodeCallGen>)>,
    in_call: Option<NodeCall>,
    balance: Balance,
    stage: Stage,
    node: NodeId,
    ready: bool,
    recovery: Option<Recovery<W::Intent>>,
    set_up: bool,
    setup_ok: usize,
    events: u64,
    ok_here: bool,
    good: u32,
    streak: u32,
    stall: Stall,
}
impl<W: Workload + Clone> Clone for Composer<W> {
    fn clone(&self) -> Self {
        Composer {
            w: self.w.clone(),
            s: Arc::clone(&self.s),
            state: Arc::clone(&self.state),
            drive: self.drive.clone(),
            kills: self.kills.clone(),
            calls: self.calls.clone(),
            dormant: self.dormant.clone(),
            in_call: self.in_call.clone(),
            balance: self.balance.clone(),
            stage: self.stage,
            node: self.node,
            ready: self.ready,
            recovery: self.recovery.clone(),
            set_up: self.set_up,
            setup_ok: self.setup_ok,
            events: self.events,
            ok_here: self.ok_here,
            good: self.good,
            streak: self.streak,
            stall: self.stall.clone(),
        }
    }
}
impl<W: Workload> std::fmt::Debug for Composer<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Composer")
            .field("stage", &self.stage)
            .field("ready", &self.ready)
            .finish_non_exhaustive()
    }
}
impl<W: Workload + Clone> Composer<W> {
    #[must_use]
    pub fn warmed(mut self, keys: impl IntoIterator<Item = history::Key>) -> Composer<W> {
        let s = Arc::make_mut(&mut self.state);
        for k in keys {
            s.note(k);
        }
        self
    }
    #[must_use]
    pub fn new(
        w: W,
        settings: Settings,
        drive: BoxGen<RunCall<W::Intent>>,
        kills: Option<KillGen>,
        calls: Vec<NodeCallGen>,
    ) -> Composer<W> {
        let set_up = w.setup().is_empty();
        let balance = Balance::new(settings.defer);
        Composer {
            w,
            s: Arc::new(settings),
            state: Arc::new(WorkloadState::new()),
            drive,
            kills,
            calls,
            dormant: None,
            in_call: None,
            balance,
            stage: Stage::Drive,
            node: NodeId(0),
            ready: false,
            recovery: None,
            set_up,
            setup_ok: 0,
            events: 0,
            ok_here: false,
            good: 0,
            streak: 0,
            stall: Stall::default(),
        }
    }
    #[must_use]
    pub fn cut(mut self, kills: Option<KillGen>, calls: Vec<NodeCallGen>) -> Composer<W> {
        self.dormant = Some((kills, calls));
        self
    }
    fn start_cut(&mut self, now: Nanos) {
        let Some((kills, calls)) = self.dormant.take() else { return };
        self.kills = kills.map(|mut k| {
            k.launched(now, false);
            if self.ready {
                k.ready(now);
            }
            k
        });
        self.calls = calls
            .into_iter()
            .map(|mut g| {
                if self.ready {
                    g.ready(now);
                }
                g
            })
            .collect();
    }
    fn phase(&self) -> Phased {
        match (&self.in_call, self.ready) {
            (_, false) => Phased::Recovering,
            (Some(NodeCall::Maintain { .. }), true) => Phased::Maintaining,
            (Some(NodeCall::Shutdown), true) => Phased::ShuttingDown,
            (None, true) => Phased::Serving,
        }
    }
    fn balanced(&mut self, now: Nanos, answer: KillAnswer) -> KillAnswer {
        let KillAnswer::Op(op, mut k) = answer else { return answer };
        let phase = self.phase();
        match self.balance.admit("kill", &[phase].into()) {
            Admit::Run(_) => KillAnswer::Op(op, k),
            Admit::Defer => {
                k.defer(now, op.why);
                KillAnswer::Pending(k)
            }
        }
    }
    fn drive_over(&self) -> bool {
        self.good >= self.s.incarnations
            || self.streak >= self.s.max_vacuous
            || self.events >= self.s.max_events
    }
    fn end_drive(&mut self) {
        if self.stage == Stage::Drive {
            self.stage = Stage::Heal { sent: false };
        }
    }
    fn finish_recovery(&mut self) {
        self.recovery = None;
        if self.stage == Stage::Final {
            self.stage = if self.s.verify { Stage::Verify { sent: false } } else { Stage::Done };
        }
    }
    fn clients_free(ctx: &Ctx) -> bool {
        ctx.free().len() == ctx.workers().len()
    }
    fn free_client(ctx: &Ctx) -> Option<generators::WorkerSet> {
        let fw = ctx.fault_worker();
        let set: generators::WorkerSet = ctx.free().iter().filter(|&w| w != fw).collect();
        (!set.is_empty()).then_some(set)
    }
}
impl<W: Workload + Clone> Gen for Composer<W> {
    type Call = RunCall<W::Intent>;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let mut me = self.clone();
        let now = ctx.time();
        let fw = ctx.fault_worker();
        if me.stage == Stage::Drive && me.drive_over() {
            me.end_drive();
        }
        if let Some(r) = &me.recovery {
            if !me.ready {
                return Next::Pending(me);
            }
            if r.queue.is_empty() {
                return Next::Pending(me);
            }
            let Some(free) = Self::free_client(ctx) else { return Next::Pending(me) };
            let worker = free.first_member().unwrap_or(fw);
            let next = me.recovery.as_mut().and_then(|r| r.queue.pop_front());
            let Some((intent, phase)) = next else { return Next::Pending(me) };
            return Next::Op(Op::call(now, worker, RunCall::txn(intent, phase)), me);
        }
        match me.stage {
            Stage::Done => Next::Done,
            Stage::Drive => {
                if !me.ready {
                    if ctx.is_free(fw)
                        && let Some(k) = &self.kills
                    {
                        let answer = k.ask(now, me.node);
                        match me.balanced(now, answer) {
                            KillAnswer::Op(op, k) => {
                                me.kills = Some(k);
                                return Next::Op(op.on(fw), me);
                            }
                            KillAnswer::Pending(k) => me.kills = Some(k),
                            KillAnswer::Nothing => {}
                        }
                    }
                    return Next::Pending(me);
                }
                if me.stall.fault {
                    return Next::Pending(me);
                }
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
                let mut kill = None;
                let mut stall = None;
                let mut call = None;
                if ctx.is_free(fw) {
                    for (i, g) in self.calls.iter().enumerate() {
                        let (due, kept) = g.ask(me.node);
                        me.calls[i] = kept;
                        if let Some((t, c)) = due
                            && call.as_ref().is_none_or(|(_, ct, _)| t.max(now) < *ct)
                        {
                            call = Some((i, t.max(now), c));
                        }
                    }
                    if let Some(k) = &self.kills {
                        let answer = k.ask(now, me.node);
                        match me.balanced(now, answer) {
                            KillAnswer::Op(op, k) => kill = Some((op, k)),
                            KillAnswer::Pending(k) => me.kills = Some(k),
                            KillAnswer::Nothing => {}
                        }
                    }
                    if let Some(bound) = self.s.progress {
                        stall = me.stall.due(bound);
                    }
                }
                let at = |t: Nanos| t.max(now);
                let times = [
                    kill.as_ref().map(|(op, _)| at(op.time)),
                    stall.map(at),
                    call.as_ref().map(|(_, t, _)| *t),
                    drive.as_ref().map(|(op, _)| at(op.time)),
                ];
                let Some(first) = times.iter().flatten().min().copied() else {
                    return Next::Pending(me);
                };
                if let Some((op, k)) = kill.filter(|_| times[0] == Some(first)) {
                    let mut m = me;
                    m.kills = Some(k);
                    return Next::Op(op.on(fw), m);
                }
                if let Some(due) = stall.filter(|_| times[1] == Some(first)) {
                    let mut m = me;
                    m.end_drive();
                    return Next::Op(Op::sleep(due, fw, 0), m);
                }
                if let Some((_, t, c)) = call.filter(|(_, t, _)| *t == first) {
                    let shutdown = matches!(c, RunCall::Lifecycle { call: NodeCall::Shutdown, .. });
                    if shutdown && !Self::clients_free(ctx) {
                        return Next::Pending(me);
                    }
                    return Next::Op(Op::call(t, fw, c), me);
                }
                match drive {
                    Some((op, g)) => {
                        let mut m = me;
                        m.drive = g;
                        Next::Op(op, m)
                    }
                    None => Next::Pending(me),
                }
            }
            Stage::Heal { sent } => {
                if !sent && me.ready && Self::clients_free(ctx) && ctx.is_free(fw) {
                    me.stage = Stage::Heal { sent: true };
                    let op = RunCall::Kill { node: me.node, why: KillWhy::Heal, delay_ns: 0 };
                    return Next::Op(Op::call(now, fw, op), me);
                }
                Next::Pending(me)
            }
            Stage::Final => Next::Pending(me),
            Stage::Verify { sent } => {
                if !sent && me.ready && Self::clients_free(ctx) && ctx.is_free(fw) {
                    me.stage = Stage::Verify { sent: true };
                    return Next::Op(Op::call(now, fw, RunCall::Verify { node: me.node }), me);
                }
                Next::Pending(me)
            }
        }
    }
    fn update(mut self, ctx: &Ctx, event: &Event<RunCall<W::Intent>>) -> Option<Self> {
        let now = ctx.time();
        self.events += 1;
        self.stall.advance(now);
        match event {
            Event::Invoked {
                call, body: Body::Call(RunCall::Txn { intent, phase, .. }), ..
            } => {
                Arc::make_mut(&mut self.state).invoked(&self.w, intent);
                if *phase == Phase::Drive && !self.w.read_only(intent) {
                    self.stall.writes.insert(*call);
                }
                if let Some(r) = &mut self.recovery
                    && matches!(phase, Phase::Recovery | Phase::Final | Phase::Setup)
                {
                    r.running.insert(*call);
                }
            }
            Event::Invoked {
                body: Body::Call(RunCall::Lifecycle { call, kill_ns, .. }), ..
            } => {
                self.in_call = Some(call.clone());
                if kill_ns.is_some() {
                    let phase = self.phase();
                    self.balance.charge("kill", &phase);
                }
                if *call == NodeCall::Shutdown {
                    self.stall.fault = true;
                }
                if let Some(g) = self.calls.iter_mut().find(|g| g.asks(call)) {
                    g.started(now);
                }
            }
            Event::Completed { body: Body::Call(RunCall::Lifecycle { call, .. }), .. } => {
                self.in_call = None;
                if let Some(g) = self.calls.iter_mut().find(|g| g.asks(call)) {
                    g.ended(now);
                }
                if *call == NodeCall::Shutdown && self.ready {
                    self.stall.fault = false;
                }
            }
            Event::Invoked { body: Body::Call(RunCall::Cut), .. } => self.start_cut(now),
            Event::Invoked { body: Body::Call(RunCall::Kill { why, .. }), .. } => {
                if !matches!(why, KillWhy::Heal | KillWhy::Replay) {
                    let phase = self.phase();
                    self.balance.charge("kill", &phase);
                }
                self.stall.fault = true;
                if let Some(k) = &mut self.kills {
                    k.fired();
                }
            }
            Event::Completed {
                call,
                outcome,
                body: Body::Call(RunCall::Txn { intent, phase, .. }),
                ..
            } => {
                self.stall.writes.remove(call);
                if *outcome == Outcome::Ok && *phase == Phase::Setup {
                    self.setup_ok += 1;
                    if self.setup_ok >= self.w.setup().len() {
                        self.set_up = true;
                    }
                }
                if *outcome == Outcome::Ok {
                    self.ok_here = true;
                    if *phase == Phase::Drive && !self.w.read_only(intent) {
                        self.stall.accum = 0;
                        if let Some(k) = &mut self.kills {
                            k.acked();
                        }
                    }
                }
                if let Some(r) = &mut self.recovery
                    && r.running.remove(call)
                    && r.running.is_empty()
                    && r.queue.is_empty()
                {
                    self.finish_recovery();
                }
            }
            Event::Completed { body: Body::Call(RunCall::Verify { .. }), .. } => {
                self.stage = Stage::Done;
            }
            Event::Node { node, change } if *node == self.node => match change {
                NodeChange::Launched => {
                    self.ready = false;
                    self.recovery = None;
                    self.stall.fault = true;
                    if let Some(k) = &mut self.kills {
                        k.launched(now, self.streak == 0);
                    }
                }
                NodeChange::Ready => {
                    self.ready = true;
                    self.stall.fault = false;
                    if let Some(k) = &mut self.kills {
                        k.ready(now);
                    }
                    for g in &mut self.calls {
                        g.ready(now);
                    }
                    let phase = match self.stage {
                        Stage::Heal { sent: true } => {
                            self.stage = Stage::Final;
                            Phase::Final
                        }
                        _ => Phase::Recovery,
                    };
                    let mut queue: VecDeque<(W::Intent, Phase)> =
                        self.w.recovery(&self.state).into_iter().map(|i| (i, phase)).collect();
                    self.setup_ok = 0;
                    if !self.set_up && phase == Phase::Recovery {
                        queue.extend(self.w.setup().into_iter().map(|i| (i, Phase::Setup)));
                    }
                    self.recovery = Some(Recovery { queue, running: BTreeSet::new() });
                    if self.recovery.as_ref().is_some_and(|r| r.queue.is_empty()) {
                        self.finish_recovery();
                    }
                }
                NodeChange::Died { explained } => {
                    self.ready = false;
                    self.recovery = None;
                    self.stall.fault = true;
                    if self.ok_here {
                        self.good += 1;
                        self.streak = 0;
                    } else if !explained {
                        self.streak += 1;
                    }
                    self.ok_here = false;
                    if let Some(k) = &mut self.kills {
                        k.died();
                    }
                    for g in &mut self.calls {
                        g.died();
                    }
                    if self.stage == (Stage::Verify { sent: true }) {
                        self.stage = Stage::Done;
                    }
                }
                NodeChange::Left { .. } => {}
            },
            _ => {}
        }
        if self.stage == Stage::Drive {
            match self.drive.clone().update(ctx, event) {
                Some(g) => self.drive = g,
                None => self.end_drive(),
            }
        }
        Some(self)
    }
}
#[derive(Debug, Clone)]
pub struct Lift<G>(pub G);
pub fn lift<G: Gen>(g: G) -> Lift<G> {
    Lift(g)
}
impl<G: Gen> Gen for Lift<G> {
    type Call = RunCall<G::Call>;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        match self.0.op(ctx, rng) {
            Next::Done => Next::Done,
            Next::Pending(g) => Next::Pending(Lift(g)),
            Next::Op(op, g) => {
                let body = match op.body {
                    Body::Call(i) => Body::Call(RunCall::txn(i, Phase::Drive)),
                    Body::Sleep(d) => Body::Sleep(d),
                };
                Next::Op(Op { time: op.time, worker: op.worker, body }, Lift(g))
            }
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<RunCall<G::Call>>) -> Option<Self> {
        let body = |b: &Body<RunCall<G::Call>>| match b {
            Body::Call(RunCall::Txn { intent, .. }) => Some(Body::Call(intent.clone())),
            Body::Call(_) => None,
            Body::Sleep(d) => Some(Body::Sleep(*d)),
        };
        let ev = match event {
            Event::Invoked { call, worker, process, body: b } => match body(b) {
                Some(b) => {
                    Event::Invoked { call: *call, worker: *worker, process: *process, body: b }
                }
                None => return Some(self),
            },
            Event::Completed { call, worker, process, outcome, cause, body: b } => match body(b) {
                Some(b) => Event::Completed {
                    call: *call,
                    worker: *worker,
                    process: *process,
                    outcome: *outcome,
                    cause: *cause,
                    body: b,
                },
                None => return Some(self),
            },
            Event::Node { node, change } => Event::Node { node: *node, change: *change },
        };
        self.0.update(ctx, &ev).map(Lift)
    }
}
#[derive(Debug, Clone)]
pub struct KillGen {
    cfg: KillConfig,
    root: Stream,
    launches: u64,
    recovery_rng: Choices,
    rng: Choices,
    ack_rng: Choices,
    launched_at: Nanos,
    ready_at: Nanos,
    previous_ttr: Option<Nanos>,
    ready: bool,
    armed: bool,
    recovery: Option<Option<(Nanos, Nanos)>>,
    timer: Option<(Nanos, Nanos)>,
    acks: u32,
}
enum KillAnswer {
    Op(PendingKill, KillGen),
    Pending(KillGen),
    Nothing,
}
struct PendingKill {
    time: Nanos,
    why: KillWhy,
    delay: Nanos,
    node: NodeId,
}
impl PendingKill {
    fn on<I>(self, fw: types::WorkerId) -> Op<RunCall<I>> {
        Op::call(
            self.time,
            fw,
            RunCall::Kill { node: self.node, why: self.why, delay_ns: self.delay },
        )
    }
}
impl KillGen {
    #[must_use]
    pub fn new(cfg: KillConfig, root: Stream) -> KillGen {
        KillGen {
            cfg,
            recovery_rng: Choices::live(root.fork("recovery/0")),
            rng: Choices::live(root.fork("timer/0")),
            ack_rng: Choices::live(root.fork("after-ack")),
            launches: 0,
            root,
            launched_at: 0,
            ready_at: 0,
            previous_ttr: None,
            ready: false,
            armed: false,
            recovery: None,
            timer: None,
            acks: 0,
        }
    }
    fn ask(&self, now: Nanos, node: NodeId) -> KillAnswer {
        if !self.armed {
            return KillAnswer::Nothing;
        }
        let mut k = self.clone();
        if !k.ready {
            if k.recovery.is_none() {
                let at = match k.previous_ttr {
                    Some(ttr) if ttr > 0 && k.recovery_rng.chance(k.cfg.recovery) => {
                        let d = k.recovery_rng.range(0, ttr);
                        Some((k.launched_at.saturating_add(d), d))
                    }
                    _ => None,
                };
                k.recovery = Some(at);
            }
            return match k.recovery {
                Some(Some((time, delay))) => {
                    KillAnswer::Op(PendingKill { time, why: KillWhy::Recovery, delay, node }, k)
                }
                _ => KillAnswer::Pending(k),
            };
        }
        if k.acks > 0 {
            let acks = std::mem::take(&mut k.acks);
            let p = k.cfg.after_ack;
            let killed = (0..acks).fold(false, |any, _| (p > 0.0 && k.ack_rng.chance(p)) || any);
            if killed {
                return KillAnswer::Op(
                    PendingKill { time: now, why: KillWhy::AfterAck, delay: 0, node },
                    k,
                );
            }
        }
        if k.timer.is_none() {
            let d = k.rng.log_uniform(k.cfg.min.max(1), k.cfg.max.max(1));
            k.timer = Some((k.ready_at.saturating_add(d), d));
        }
        match k.timer {
            Some((time, delay)) => {
                KillAnswer::Op(PendingKill { time, why: KillWhy::Timer, delay, node }, k)
            }
            None => KillAnswer::Pending(k),
        }
    }
    fn launched(&mut self, now: Nanos, recovery: bool) {
        let n = self.launches.to_string();
        self.recovery_rng = Choices::live(self.root.fork("recovery").fork(&n));
        self.rng = Choices::live(self.root.fork("timer").fork(&n));
        self.launches += 1;
        self.launched_at = now;
        self.ready = false;
        self.armed = true;
        self.recovery = if recovery { None } else { Some(None) };
        self.timer = None;
        self.acks = 0;
    }
    fn ready(&mut self, now: Nanos) {
        self.previous_ttr = Some(now.saturating_sub(self.launched_at));
        self.ready_at = now;
        self.ready = true;
        self.recovery = Some(None);
    }
    fn acked(&mut self) {
        if self.ready && self.armed {
            self.acks += 1;
        }
    }
    fn fired(&mut self) {
        self.armed = false;
    }
    fn defer(&mut self, now: Nanos, why: KillWhy) {
        match why {
            KillWhy::Recovery => self.recovery = Some(None),
            KillWhy::Timer => {
                let d = self.rng.log_uniform(self.cfg.min.max(1), self.cfg.max.max(1));
                self.timer = Some((now.saturating_add(d), d));
            }
            KillWhy::AfterAck | KillWhy::Heal | KillWhy::Replay => {}
        }
    }
    fn died(&mut self) {
        self.ready = false;
        self.armed = false;
    }
}
#[derive(Debug, Clone)]
pub struct NodeCallGen {
    cfg: NodeCallConfig,
    actions: Vec<String>,
    shutdown: bool,
    root: Stream,
    readies: u64,
    drawn: u64,
    rng: Choices,
    since: Nanos,
    ready: bool,
    running: Option<Nanos>,
    took: Option<Nanos>,
    next: Option<(Nanos, NodeCall, Option<Nanos>)>,
}
impl NodeCallGen {
    #[must_use]
    pub fn maintain(cfg: &MaintainConfig, declared: &[String], rng: Stream) -> NodeCallGen {
        let actions = if cfg.actions.is_empty() { declared.to_vec() } else { cfg.actions.clone() };
        NodeCallGen::new(cfg.schedule, actions, false, rng)
    }
    #[must_use]
    pub fn shutdown(cfg: NodeCallConfig, rng: Stream) -> NodeCallGen {
        NodeCallGen::new(cfg, Vec::new(), true, rng)
    }
    fn new(cfg: NodeCallConfig, actions: Vec<String>, shutdown: bool, root: Stream) -> NodeCallGen {
        NodeCallGen {
            cfg,
            actions,
            shutdown,
            rng: Choices::live(root.fork("idle")),
            root,
            readies: 0,
            drawn: 0,
            since: 0,
            ready: false,
            running: None,
            took: None,
            next: None,
        }
    }
    fn asks(&self, call: &NodeCall) -> bool {
        self.shutdown == (*call == NodeCall::Shutdown)
    }
    fn ask<I>(&self, node: NodeId) -> (Option<(Nanos, RunCall<I>)>, NodeCallGen) {
        let mut g = self.clone();
        if !g.ready || g.running.is_some() || (!g.shutdown && g.actions.is_empty()) {
            return (None, g);
        }
        if g.next.is_none() {
            g.rng = Choices::live(g.root.fork(&g.readies.to_string()).fork(&g.drawn.to_string()));
            g.drawn += 1;
            let delay = g.rng.log_uniform(g.cfg.min.max(1), g.cfg.max.max(1));
            let call = if g.shutdown {
                NodeCall::Shutdown
            } else {
                let i = g.rng.choose(g.actions.len() as u64) as usize;
                NodeCall::Maintain { action: g.actions[i].clone() }
            };
            let kill = match g.took {
                Some(took) if took > 0 && g.rng.chance(g.cfg.kill) => Some(g.rng.range(0, took)),
                _ => None,
            };
            g.next = Some((g.since.saturating_add(delay), call, kill));
        }
        let due = g
            .next
            .clone()
            .map(|(t, call, kill_ns)| (t, RunCall::Lifecycle { node, call, kill_ns }));
        (due, g)
    }
    fn started(&mut self, now: Nanos) {
        self.running = Some(now);
        self.next = None;
    }
    fn ended(&mut self, now: Nanos) {
        if let Some(at) = self.running.take() {
            self.took = Some(now.saturating_sub(at));
        }
        self.since = now;
    }
    fn ready(&mut self, now: Nanos) {
        self.readies += 1;
        self.drawn = 0;
        self.ready = true;
        self.since = now;
    }
    fn died(&mut self) {
        self.ready = false;
        self.next = None;
    }
}
