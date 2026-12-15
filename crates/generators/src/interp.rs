use crate::{
    Body, CallId, Cause, Ctx, Event, Gen, Nanos, Next, NodeChange, NodeState, Op, Outcome,
    Topology, TopologyKind,
};
use random::{Checkpoint, Choices};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use types::{NodeId, ProcessId, WorkerId};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deadline {
    pub within: Nanos,
    pub idempotent: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input<C> {
    Completed { call: CallId, outcome: Outcome, value: C },
    Node { node: NodeId, change: NodeChange },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    Applied,
    Late { call: CallId },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation<C> {
    pub call: CallId,
    pub worker: WorkerId,
    pub process: ProcessId,
    pub node: Option<NodeId>,
    pub scheduled: Nanos,
    pub time: Nanos,
    pub deadline: Option<Nanos>,
    pub value: C,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion<C> {
    pub call: CallId,
    pub worker: WorkerId,
    pub process: ProcessId,
    pub time: Nanos,
    pub outcome: Outcome,
    pub cause: Cause,
    pub value: C,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Abandon {
    pub call: CallId,
    pub worker: WorkerId,
    pub process: ProcessId,
    pub time: Nanos,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Poll<C> {
    Dispatch(Invocation<C>),
    Complete(Completion<C>),
    Abandon(Abandon),
    Wake(Nanos),
    Idle,
    Done,
}
impl<C> Poll<C> {
    #[must_use]
    pub fn is_action(&self) -> bool {
        matches!(self, Poll::Dispatch(_) | Poll::Complete(_) | Poll::Abandon(_))
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step<C> {
    pub actions: Vec<Poll<C>>,
    pub wait: Poll<C>,
}
#[derive(Debug, Clone, Copy)]
enum Expiry {
    Sleep,
    Deadline { idempotent: bool },
}
#[derive(Debug, Clone)]
struct Running<C> {
    worker: WorkerId,
    process: ProcessId,
    body: Body<C>,
    timer: Option<(Nanos, Expiry)>,
}
enum Answer<G: Gen> {
    Stale,
    Later { op: Op<G::Call>, inner: G, before: Checkpoint },
    Pending { since: Nanos },
    Done,
}
type DeadlineFn<C> = dyn Fn(&Op<C>) -> Option<Deadline> + Send;
pub struct Interpreter<G: Gen> {
    inner: Option<G>,
    ctx: Ctx,
    rng: Choices,
    answer: Answer<G>,
    deadlines: Option<Box<DeadlineFn<G::Call>>>,
    recheck: Option<Nanos>,
    next_call: u64,
    running: BTreeMap<CallId, Running<G::Call>>,
    timers: BTreeSet<(Nanos, CallId)>,
    out: VecDeque<Poll<G::Call>>,
    now: Nanos,
}
impl<G: Gen> fmt::Debug for Interpreter<G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interpreter")
            .field("now", &self.now)
            .field("running", &self.running.len())
            .field("done", &self.inner.is_none())
            .finish_non_exhaustive()
    }
}
impl<G: Gen> Interpreter<G> {
    #[must_use]
    pub fn new(generator: G, topology: Topology, clients: u32, rng: Choices) -> Interpreter<G> {
        Interpreter {
            inner: Some(generator),
            ctx: Ctx::new(topology, clients),
            rng,
            answer: Answer::Stale,
            deadlines: None,
            recheck: None,
            next_call: 0,
            running: BTreeMap::new(),
            timers: BTreeSet::new(),
            out: VecDeque::new(),
            now: 0,
        }
    }
    #[must_use]
    pub fn with_processes_past(mut self, used: ProcessId) -> Interpreter<G> {
        self.ctx.fresh_past(used);
        self
    }
    #[must_use]
    pub fn with_deadlines(
        mut self,
        f: impl Fn(&Op<G::Call>) -> Option<Deadline> + Send + 'static,
    ) -> Interpreter<G> {
        self.deadlines = Some(Box::new(f));
        self
    }
    #[must_use]
    pub fn with_pending_recheck(mut self, every: Nanos) -> Interpreter<G> {
        self.recheck = Some(every.max(1));
        self
    }
    #[must_use]
    pub fn ctx(&self) -> &Ctx {
        &self.ctx
    }
    pub fn choices_mut(&mut self) -> &mut Choices {
        &mut self.rng
    }
    #[must_use]
    pub fn outstanding(&self) -> usize {
        self.running.len()
    }
    #[must_use]
    pub fn now(&self) -> Nanos {
        self.now
    }
    pub fn on_event(&mut self, now: Nanos, input: Input<G::Call>) -> Received {
        let now = self.advance(now);
        match input {
            Input::Completed { call, outcome, value } => {
                match self.running.get(&call) {
                    Some(r) if matches!(r.body, Body::Call(_)) => {}
                    _ => return Received::Late { call },
                }
                self.complete(call, now, outcome, Cause::Reported, Some(value));
            }
            Input::Node { node, change } => {
                assert!(node.0 < self.ctx.topology().nodes(), "no node {node}");
                match change {
                    NodeChange::Launched => self.ctx.set_node(node, NodeState::Launching),
                    NodeChange::Ready => self.ctx.set_node(node, NodeState::Ready),
                    NodeChange::Died { .. } => self.ctx.set_node(node, NodeState::Down),
                    NodeChange::Left { by } => {
                        assert_eq!(
                            self.ctx.topology().kind(),
                            TopologyKind::Cluster,
                            "only a cluster's node is replaced"
                        );
                        self.ctx.replace_node(node, by);
                    }
                }
                if matches!(change, NodeChange::Died { .. })
                    && self.ctx.topology().kind() == TopologyKind::Embedded
                {
                    let lost: Vec<CallId> = self
                        .running
                        .iter()
                        .filter(|(_, r)| {
                            matches!(r.body, Body::Call(_))
                                && self.ctx.node_of(r.worker) == Some(node)
                        })
                        .map(|(&c, _)| c)
                        .collect();
                    for call in lost {
                        self.complete(call, now, Outcome::Info, Cause::NodeDied(node), None);
                    }
                }
                self.ctx.set_time(now);
                self.tell(&Event::Node { node, change });
            }
        }
        Received::Applied
    }
    pub fn poll(&mut self, now: Nanos) -> Poll<G::Call> {
        let now = self.advance(now);
        loop {
            if let Some(action) = self.out.pop_front() {
                return action;
            }
            if let Some(&(at, call)) = self.timers.first()
                && at <= now
            {
                self.timers.pop_first();
                self.expire(call, now);
                continue;
            }
            match std::mem::replace(&mut self.answer, Answer::Stale) {
                Answer::Later { op, inner, .. } if op.time <= now => {
                    self.dispatch(now, op, inner);
                    continue;
                }
                Answer::Pending { since } if self.recheck.is_some_and(|r| now >= since + r) => {}
                Answer::Stale => {}
                kept => {
                    self.answer = kept;
                    return self.wait();
                }
            }
            let Some(inner) = self.inner.take() else {
                self.answer = Answer::Done;
                return self.wait();
            };
            self.ctx.set_time(now);
            let before = self.rng.checkpoint();
            match inner.op(&self.ctx, &mut self.rng) {
                Next::Done => {
                    self.rng.rollback(&before);
                    self.answer = Answer::Done;
                    return self.wait();
                }
                Next::Pending(g) => {
                    self.inner = Some(g);
                    self.answer = Answer::Pending { since: now };
                    return self.wait();
                }
                Next::Op(op, g) if op.time <= now => {
                    self.dispatch(now, op, g);
                }
                Next::Op(op, g) => {
                    self.inner = Some(inner);
                    self.answer = Answer::Later { op, inner: g, before };
                    return self.wait();
                }
            }
        }
    }
    pub fn step(&mut self, now: Nanos) -> Step<G::Call> {
        let mut actions = Vec::new();
        loop {
            let p = self.poll(now);
            if p.is_action() {
                actions.push(p);
            } else {
                return Step { actions, wait: p };
            }
        }
    }
    fn advance(&mut self, now: Nanos) -> Nanos {
        self.now = self.now.max(now);
        self.now
    }
    fn wait(&self) -> Poll<G::Call> {
        let mut at = self.timers.first().map(|&(t, _)| t);
        let mut sooner = |t: Nanos| at = Some(at.map_or(t, |a| a.min(t)));
        match &self.answer {
            Answer::Later { op, .. } => sooner(op.time),
            Answer::Pending { since } => {
                if let Some(r) = self.recheck {
                    sooner(since + r);
                }
            }
            Answer::Done if self.running.is_empty() => return Poll::Done,
            Answer::Done | Answer::Stale => {}
        }
        at.map_or(Poll::Idle, Poll::Wake)
    }
    fn tell(&mut self, event: &Event<G::Call>) {
        if let Answer::Later { before, .. } = std::mem::replace(&mut self.answer, Answer::Stale) {
            self.rng.rollback(&before);
        }
        self.inner = self.inner.take().and_then(|g| g.update(&self.ctx, event));
        self.answer = if self.inner.is_some() { Answer::Stale } else { Answer::Done };
    }
    fn dispatch(&mut self, now: Nanos, op: Op<G::Call>, inner: G) {
        let w = op.worker;
        assert!(
            w.0 < self.ctx.worker_count() && self.ctx.is_free(w),
            "the generator emitted {op:?} for worker {w}, which is not free"
        );
        self.inner = Some(inner);
        let call = CallId(self.next_call);
        self.next_call += 1;
        let process = self.ctx.process(w);
        self.ctx.set_time(now);
        self.ctx.busy(w);
        let timer = match &op.body {
            Body::Call(value) => {
                let deadline = self.deadlines.as_ref().and_then(|f| f(&op));
                let timer = deadline.map(|d| {
                    (now.saturating_add(d.within), Expiry::Deadline { idempotent: d.idempotent })
                });
                self.out.push_back(Poll::Dispatch(Invocation {
                    call,
                    worker: w,
                    process,
                    node: self.ctx.node_of(w),
                    scheduled: op.time,
                    time: now,
                    deadline: timer.map(|(t, _)| t),
                    value: value.clone(),
                }));
                timer
            }
            Body::Sleep(d) => Some((now.saturating_add(*d), Expiry::Sleep)),
        };
        if let Some((t, _)) = timer {
            self.timers.insert((t, call));
        }
        self.running.insert(call, Running { worker: w, process, body: op.body.clone(), timer });
        self.tell(&Event::Invoked { call, worker: w, process, body: op.body });
    }
    fn expire(&mut self, call: CallId, now: Nanos) {
        let Some(expiry) = self.running.get(&call).and_then(|r| r.timer).map(|(_, e)| e) else {
            return;
        };
        match expiry {
            Expiry::Sleep => self.complete(call, now, Outcome::Ok, Cause::Slept, None),
            Expiry::Deadline { idempotent } => {
                let outcome = if idempotent { Outcome::Fail } else { Outcome::Info };
                self.complete(call, now, outcome, Cause::Deadline, None);
            }
        }
    }
    fn complete(
        &mut self,
        call: CallId,
        now: Nanos,
        outcome: Outcome,
        cause: Cause,
        value: Option<G::Call>,
    ) {
        let Some(r) = self.running.remove(&call) else { return };
        if let Some((t, _)) = r.timer {
            self.timers.remove(&(t, call));
        }
        self.ctx.set_time(now);
        self.ctx.release(r.worker);
        let body = match (r.body, value) {
            (Body::Call(_), Some(v)) => Body::Call(v),
            (body, _) => body,
        };
        if let Body::Call(value) = &body {
            self.out.push_back(Poll::Complete(Completion {
                call,
                worker: r.worker,
                process: r.process,
                time: now,
                outcome,
                cause,
                value: value.clone(),
            }));
        }
        self.tell(&Event::Completed {
            call,
            worker: r.worker,
            process: r.process,
            outcome,
            cause,
            body,
        });
        if outcome == Outcome::Info || cause == Cause::Deadline {
            self.ctx.renumber(r.worker);
        }
        if cause == Cause::Deadline {
            self.out.push_back(Poll::Abandon(Abandon {
                call,
                worker: r.worker,
                process: r.process,
                time: now,
            }));
        }
    }
}
