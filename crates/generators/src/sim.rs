use crate::interp::{Abandon, Completion, Input, Interpreter, Invocation, Poll, Received};
use crate::{CallId, Gen, Nanos, NodeChange, Outcome, TopologyKind};
use random::{Choices, Stream};
use std::collections::BTreeMap;
use std::fmt;
use types::{NodeId, WorkerId};
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply<C> {
    After { latency: Nanos, outcome: Outcome, value: C },
    Never,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry<C> {
    Invoke(Invocation<C>),
    Complete(Completion<C>),
    Abandon(Abandon),
    Late { time: Nanos, call: CallId, outcome: Outcome },
    Node { time: Nanos, node: NodeId, change: NodeChange },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Done,
    Stuck,
    Until,
}
enum Due<C> {
    Reply { call: CallId, worker: WorkerId, outcome: Outcome, value: C },
    Kill { node: NodeId, downtime: Nanos, recovery: Nanos },
    Node { node: NodeId, change: NodeChange },
    RandomDeath,
}
#[derive(Debug, Clone, Copy)]
struct Deaths {
    mean_gap: Nanos,
    downtime: Nanos,
    recovery: Nanos,
}
type Respond<C> = dyn FnMut(&Invocation<C>, &mut Choices) -> Reply<C> + Send;
pub struct Sim<G: Gen> {
    interp: Interpreter<G>,
    now: Nanos,
    latency: Choices,
    faults: Choices,
    lo: Nanos,
    hi: Nanos,
    weights: [u64; 3],
    respond: Option<Box<Respond<G::Call>>>,
    queue: BTreeMap<(Nanos, u64), Due<G::Call>>,
    seq: u64,
    up: Vec<bool>,
    deaths: Option<Deaths>,
    deaths_started: bool,
    poll_every: Option<Nanos>,
    history: Vec<Entry<G::Call>>,
}
impl<G: Gen> fmt::Debug for Sim<G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sim")
            .field("now", &self.now)
            .field("history", &self.history.len())
            .finish_non_exhaustive()
    }
}
impl<G: Gen> Sim<G> {
    #[must_use]
    pub fn new(interp: Interpreter<G>, stream: &Stream) -> Sim<G> {
        let nodes = interp.ctx().topology().nodes() as usize;
        Sim {
            interp,
            now: 0,
            latency: Choices::live(stream.fork("latency")),
            faults: Choices::live(stream.fork("faults")),
            lo: 10_000,
            hi: 1_000_000,
            weights: [1, 0, 0],
            respond: None,
            queue: BTreeMap::new(),
            seq: 0,
            up: vec![true; nodes],
            deaths: None,
            deaths_started: false,
            poll_every: None,
            history: Vec::new(),
        }
    }
    #[must_use]
    pub fn latency(mut self, lo: Nanos, hi: Nanos) -> Sim<G> {
        self.lo = lo.max(1);
        self.hi = hi.max(self.lo);
        self
    }
    #[must_use]
    pub fn outcomes(mut self, ok: u64, fail: u64, info: u64) -> Sim<G> {
        self.weights = [ok, fail, info];
        self
    }
    #[must_use]
    pub fn respond(
        mut self,
        f: impl FnMut(&Invocation<G::Call>, &mut Choices) -> Reply<G::Call> + Send + 'static,
    ) -> Sim<G> {
        self.respond = Some(Box::new(f));
        self
    }
    #[must_use]
    pub fn kill(mut self, node: NodeId, at: Nanos, downtime: Nanos, recovery: Nanos) -> Sim<G> {
        self.schedule(at, Due::Kill { node, downtime, recovery });
        self
    }
    #[must_use]
    pub fn random_deaths(mut self, mean_gap: Nanos, downtime: Nanos, recovery: Nanos) -> Sim<G> {
        self.deaths = Some(Deaths { mean_gap: mean_gap.max(1), downtime, recovery });
        self
    }
    #[must_use]
    pub fn poll_every(mut self, every: Nanos) -> Sim<G> {
        self.poll_every = Some(every.max(1));
        self
    }
    #[must_use]
    pub fn now(&self) -> Nanos {
        self.now
    }
    #[must_use]
    pub fn history(&self) -> &[Entry<G::Call>] {
        &self.history
    }
    #[must_use]
    pub fn into_history(self) -> Vec<Entry<G::Call>> {
        self.history
    }
    #[must_use]
    pub fn interpreter(&self) -> &Interpreter<G> {
        &self.interp
    }
    pub fn run(&mut self) -> End {
        loop {
            if let Some(end) = self.step() {
                return end;
            }
        }
    }
    pub fn run_until(&mut self, until: Nanos) -> End {
        loop {
            if let Some(end) = self.step() {
                return end;
            }
            if self.now >= until {
                return End::Until;
            }
        }
    }
    pub fn step(&mut self) -> Option<End> {
        if let Some(d) = self.deaths
            && !self.deaths_started
        {
            self.deaths_started = true;
            let gap = crate::exponential(d.mean_gap, &mut self.faults);
            self.schedule(self.now.saturating_add(gap), Due::RandomDeath);
        }
        let wait = loop {
            match self.interp.poll(self.now) {
                Poll::Dispatch(inv) => self.perform(inv),
                Poll::Complete(c) => self.history.push(Entry::Complete(c)),
                Poll::Abandon(a) => self.history.push(Entry::Abandon(a)),
                wait => break wait,
            }
        };
        let due = self.queue.keys().next().map(|&(t, _)| t);
        let next = match wait {
            Poll::Done => return Some(End::Done),
            Poll::Wake(t) => Some(due.map_or(t, |d| d.min(t))),
            _ => due,
        };
        let Some(mut next) = next else { return Some(End::Stuck) };
        if let Some(every) = self.poll_every {
            next = next.min((self.now / every + 1) * every);
        }
        self.now = self.now.max(next);
        while let Some(entry) = self.queue.first_entry() {
            if entry.key().0 > self.now {
                break;
            }
            let ((at, _), due) = entry.remove_entry();
            self.deliver(at, due);
        }
        None
    }
    fn schedule(&mut self, at: Nanos, due: Due<G::Call>) {
        self.queue.insert((at, self.seq), due);
        self.seq += 1;
    }
    fn perform(&mut self, inv: Invocation<G::Call>) {
        let now = self.now;
        if let Some(n) = inv.node
            && !self.up[n.0 as usize]
        {
            let due = Due::Reply {
                call: inv.call,
                worker: inv.worker,
                outcome: Outcome::Fail,
                value: inv.value.clone(),
            };
            self.schedule(now, due);
            self.history.push(Entry::Invoke(inv));
            return;
        }
        let reply = match self.respond.as_mut() {
            Some(f) => f(&inv, &mut self.latency),
            None => {
                let latency = self.latency.log_uniform(self.lo, self.hi);
                let outcome = [Outcome::Ok, Outcome::Fail, Outcome::Info]
                    [self.latency.weighted(&self.weights)];
                Reply::After { latency, outcome, value: inv.value.clone() }
            }
        };
        if let Reply::After { latency, outcome, value } = reply {
            let due = Due::Reply { call: inv.call, worker: inv.worker, outcome, value };
            self.schedule(now.saturating_add(latency), due);
        }
        self.history.push(Entry::Invoke(inv));
    }
    fn deliver(&mut self, at: Nanos, due: Due<G::Call>) {
        match due {
            Due::Reply { call, outcome, value, .. } => {
                let input = Input::Completed { call, outcome, value };
                if let Received::Late { call } = self.interp.on_event(at, input) {
                    self.history.push(Entry::Late { time: at, call, outcome });
                }
            }
            Due::Kill { node, downtime, recovery } => {
                self.kill_now(at, node, downtime, recovery);
            }
            Due::RandomDeath => {
                let Some(d) = self.deaths else { return };
                let nodes = self.up.len() as u64;
                if nodes > 0 {
                    let n = NodeId(u32::try_from(self.faults.choose(nodes)).unwrap_or(0));
                    self.kill_now(at, n, d.downtime, d.recovery);
                }
                let gap = crate::exponential(d.mean_gap, &mut self.faults);
                self.schedule(at.saturating_add(gap), Due::RandomDeath);
            }
            Due::Node { node, change } => {
                if change == NodeChange::Ready {
                    self.up[node.0 as usize] = true;
                }
                self.history.push(Entry::Node { time: at, node, change });
                self.interp.on_event(at, Input::Node { node, change });
            }
        }
    }
    fn kill_now(&mut self, at: Nanos, node: NodeId, downtime: Nanos, recovery: Nanos) {
        let i = node.0 as usize;
        if !self.up[i] {
            return;
        }
        self.up[i] = false;
        let embedded = self.interp.ctx().topology().kind() == TopologyKind::Embedded;
        let ctx = self.interp.ctx();
        let lost: Vec<(Nanos, u64)> = self
            .queue
            .iter()
            .filter(|(_, d)| {
                matches!(
                    d, Due::Reply { worker, .. } if ctx.node_of(* worker) == Some(node)
                )
            })
            .map(|(&k, _)| k)
            .collect();
        for k in lost {
            if let Some(Due::Reply { call, worker, value, .. }) = self.queue.remove(&k)
                && !embedded
            {
                self.schedule(at, Due::Reply { call, worker, outcome: Outcome::Info, value });
            }
        }
        self.history.push(Entry::Node {
            time: at,
            node,
            change: NodeChange::Died { explained: false },
        });
        self.interp
            .on_event(at, Input::Node { node, change: NodeChange::Died { explained: false } });
        let launched = at.saturating_add(downtime);
        self.schedule(launched, Due::Node { node, change: NodeChange::Launched });
        self.schedule(
            launched.saturating_add(recovery),
            Due::Node { node, change: NodeChange::Ready },
        );
    }
}
