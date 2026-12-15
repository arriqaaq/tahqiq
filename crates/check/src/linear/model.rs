use std::collections::{BTreeSet, VecDeque};
use std::fmt::Debug;
use std::hash::Hash;
pub type Vid = (u64, u32);
pub trait Model {
    type State: Clone + Eq + Ord + Hash + Debug;
    type Input: Clone + Debug;
    type Output: Clone + Debug + PartialEq;
    fn init(&self) -> Vec<Self::State>;
    fn step(
        &self,
        s: &Self::State,
        input: &Self::Input,
        output: Option<&Self::Output>,
    ) -> Vec<Self::State>;
    fn describe(&self, input: &Self::Input, output: Option<&Self::Output>) -> String;
    fn show(&self, s: &Self::State) -> String {
        format!("{s:?}")
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterOp {
    Read,
    Write(Vid),
    Delete,
    Cas { expected: Option<Vid>, new: Option<Vid> },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterOut {
    Read(Option<Vid>),
    Done,
    Cas(bool),
}
#[derive(Debug, Clone, Copy, Default)]
pub struct Register;
impl Model for Register {
    type State = Option<Vid>;
    type Input = RegisterOp;
    type Output = RegisterOut;
    fn init(&self) -> Vec<Option<Vid>> {
        vec![None]
    }
    fn step(
        &self,
        s: &Option<Vid>,
        input: &RegisterOp,
        output: Option<&RegisterOut>,
    ) -> Vec<Option<Vid>> {
        match (input, output) {
            (RegisterOp::Read, Some(RegisterOut::Read(v))) => {
                if v == s {
                    vec![*s]
                } else {
                    vec![]
                }
            }
            (RegisterOp::Read, None) => vec![*s],
            (RegisterOp::Write(v), None | Some(RegisterOut::Done)) => vec![Some(*v)],
            (RegisterOp::Delete, None | Some(RegisterOut::Done)) => vec![None],
            (RegisterOp::Cas { expected, new }, out) => {
                let holds = expected == s;
                match out {
                    Some(RegisterOut::Cas(true)) if holds => vec![*new],
                    Some(RegisterOut::Cas(false)) if !holds => vec![*s],
                    None if holds => vec![*new],
                    None => vec![],
                    _ => vec![],
                }
            }
            _ => vec![],
        }
    }
    fn describe(&self, input: &RegisterOp, output: Option<&RegisterOut>) -> String {
        format!("{input:?} -> {output:?}")
    }
    fn show(&self, s: &Option<Vid>) -> String {
        s.map_or_else(|| "absent".to_string(), |(w, q)| format!("{w}.{q}"))
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetOp {
    Add(u64),
    Read,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetOut {
    Done,
    Read(BTreeSet<u64>),
}
#[derive(Debug, Clone, Copy, Default)]
pub struct Set;
impl Model for Set {
    type State = BTreeSet<u64>;
    type Input = SetOp;
    type Output = SetOut;
    fn init(&self) -> Vec<BTreeSet<u64>> {
        vec![BTreeSet::new()]
    }
    fn step(
        &self,
        s: &BTreeSet<u64>,
        input: &SetOp,
        output: Option<&SetOut>,
    ) -> Vec<BTreeSet<u64>> {
        match (input, output) {
            (SetOp::Add(e), None | Some(SetOut::Done)) => {
                let mut n = s.clone();
                n.insert(*e);
                vec![n]
            }
            (SetOp::Read, Some(SetOut::Read(r))) => {
                if r == s {
                    vec![s.clone()]
                } else {
                    vec![]
                }
            }
            (SetOp::Read, None) => vec![s.clone()],
            _ => vec![],
        }
    }
    fn describe(&self, input: &SetOp, output: Option<&SetOut>) -> String {
        format!("{input:?} -> {output:?}")
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CounterOp {
    Add(i64),
    Read,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CounterOut {
    Done,
    Read(i64),
}
#[derive(Debug, Clone, Copy, Default)]
pub struct Counter;
impl Model for Counter {
    type State = i64;
    type Input = CounterOp;
    type Output = CounterOut;
    fn init(&self) -> Vec<i64> {
        vec![0]
    }
    fn step(&self, s: &i64, input: &CounterOp, output: Option<&CounterOut>) -> Vec<i64> {
        match (input, output) {
            (CounterOp::Add(d), None | Some(CounterOut::Done)) => {
                s.checked_add(*d).into_iter().collect()
            }
            (CounterOp::Read, Some(CounterOut::Read(v))) => {
                if v == s {
                    vec![*s]
                } else {
                    vec![]
                }
            }
            (CounterOp::Read, None) => vec![*s],
            _ => vec![],
        }
    }
    fn describe(&self, input: &CounterOp, output: Option<&CounterOut>) -> String {
        format!("{input:?} -> {output:?}")
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueOp {
    Enqueue(u64),
    Dequeue,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueOut {
    Done,
    Dequeued(Option<u64>),
}
#[derive(Debug, Clone, Copy, Default)]
pub struct Queue;
impl Model for Queue {
    type State = VecDeque<u64>;
    type Input = QueueOp;
    type Output = QueueOut;
    fn init(&self) -> Vec<VecDeque<u64>> {
        vec![VecDeque::new()]
    }
    fn step(
        &self,
        s: &VecDeque<u64>,
        input: &QueueOp,
        output: Option<&QueueOut>,
    ) -> Vec<VecDeque<u64>> {
        match (input, output) {
            (QueueOp::Enqueue(e), None | Some(QueueOut::Done)) => {
                let mut n = s.clone();
                n.push_back(*e);
                vec![n]
            }
            (QueueOp::Dequeue, Some(QueueOut::Dequeued(got))) => {
                let mut n = s.clone();
                if n.pop_front() == *got { vec![n] } else { vec![] }
            }
            (QueueOp::Dequeue, None) => {
                let mut n = s.clone();
                n.pop_front();
                vec![n]
            }
            _ => vec![],
        }
    }
    fn describe(&self, input: &QueueOp, output: Option<&QueueOut>) -> String {
        format!("{input:?} -> {output:?}")
    }
}
