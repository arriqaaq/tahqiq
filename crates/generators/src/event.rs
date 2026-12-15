use crate::Nanos;
use std::fmt;
use types::{NodeId, ProcessId, WorkerId};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallId(pub u64);
impl fmt::Display for CallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body<C> {
    Call(C),
    Sleep(Nanos),
}
impl<C> Body<C> {
    #[must_use]
    pub fn call(&self) -> Option<&C> {
        match self {
            Body::Call(c) => Some(c),
            Body::Sleep(_) => None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op<C> {
    pub time: Nanos,
    pub worker: WorkerId,
    pub body: Body<C>,
}
impl<C> Op<C> {
    #[must_use]
    pub fn call(time: Nanos, worker: WorkerId, call: C) -> Op<C> {
        Op { time, worker, body: Body::Call(call) }
    }
    #[must_use]
    pub fn sleep(time: Nanos, worker: WorkerId, d: Nanos) -> Op<C> {
        Op { time, worker, body: Body::Sleep(d) }
    }
    #[must_use]
    pub fn at(self, time: Nanos) -> Op<C> {
        Op { time, ..self }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Outcome {
    Ok,
    Fail,
    Info,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cause {
    Reported,
    NodeDied(NodeId),
    Deadline,
    Slept,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NodeChange {
    Launched,
    Ready,
    Died { explained: bool },
    Left { by: NodeId },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event<C> {
    Invoked {
        call: CallId,
        worker: WorkerId,
        process: ProcessId,
        body: Body<C>,
    },
    Completed {
        call: CallId,
        worker: WorkerId,
        process: ProcessId,
        outcome: Outcome,
        cause: Cause,
        body: Body<C>,
    },
    Node {
        node: NodeId,
        change: NodeChange,
    },
}
impl<C> Event<C> {
    #[must_use]
    pub fn worker(&self) -> Option<WorkerId> {
        match self {
            Event::Invoked { worker, .. } | Event::Completed { worker, .. } => Some(*worker),
            Event::Node { .. } => None,
        }
    }
}
