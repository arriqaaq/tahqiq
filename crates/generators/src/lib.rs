mod combinators;
mod ctx;
mod event;
mod generator;
pub mod interp;
pub mod sim;
pub use combinators::*;
pub use ctx::{Ctx, NodeState, Topology, TopologyKind, WorkerSet};
pub use event::{Body, CallId, Cause, Event, NodeChange, Op, Outcome};
pub use generator::{BoxGen, Gen, Next, Payload};
pub use interp::{Deadline, Input, Interpreter, Poll, Received};
use random::Choices;
pub use sim::Sim;
use types::NodeId;
pub type Nanos = u64;
pub const MICROSECOND: Nanos = 1_000;
pub const MILLISECOND: Nanos = 1_000_000;
pub const SECOND: Nanos = 1_000_000_000;
pub trait GenExt: Gen + Sized {
    fn boxed(self) -> BoxGen<Self::Call> {
        BoxGen::new(self)
    }
    fn limit(self, n: u64) -> Limit<Self> {
        limit(n, self)
    }
    fn once(self) -> Limit<Self> {
        once(self)
    }
    fn repeat(self) -> Repeat<Self> {
        repeat(self)
    }
    fn repeat_n(self, n: u64) -> Repeat<Self> {
        repeat_n(n, self)
    }
    fn cycle(self) -> Cycle<Self> {
        cycle(self)
    }
    fn stagger(self, mean: Nanos) -> Stagger<Self> {
        stagger(mean, self)
    }
    fn time_limit(self, d: Nanos) -> TimeLimit<Self> {
        time_limit(d, self)
    }
    fn until_ok(self) -> UntilOk<Self> {
        until_ok(self)
    }
    fn early_stop(self, every: u64, p: f64) -> EarlyStop<Self> {
        early_stop(every, p, self)
    }
    fn clients(self) -> Restrict<Self> {
        clients(self)
    }
    fn faults(self) -> Restrict<Self> {
        faults(self)
    }
    fn on_node(self, n: NodeId) -> Restrict<Self> {
        on_node(n, self)
    }
    fn on_ready(self) -> Restrict<Self> {
        on_ready(self)
    }
    fn each_worker(self) -> EachWorker<Self> {
        each_worker(self)
    }
    fn each_node(self) -> EachNode<Self> {
        each_node(self)
    }
}
impl<G: Gen> GenExt for G {}
pub(crate) fn exponential(mean: Nanos, rng: &mut Choices) -> Nanos {
    #[allow(clippy::cast_precision_loss)]
    let x = -(1.0 - rng.unit()).ln() * mean as f64;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let gap = x.round() as Nanos;
    gap
}
