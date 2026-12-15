use check::linear::model::{Register, RegisterOp, RegisterOut};
use check::linear::search::{self, Op, Outcome};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use validate::linear::{self as oracle, End, LinOp, RegOp};
pub type Value = u64;
pub type OpId = u64;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Call {
    Read,
    Write(Value),
    Delete,
    Cas { expected: Option<Value>, new: Option<Value> },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    Read(Option<Value>),
    Done,
    Cas(bool),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ended {
    Ok { at: u64, answer: Answer },
    Failed { at: u64 },
    Unknown { deadline: Option<u64> },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    pub process: u64,
    pub key: String,
    pub call: Call,
    pub invoked: u64,
    pub ended: Option<Ended>,
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HistoryError {
    #[error("process {process} has operation {outstanding} outstanding")]
    Outstanding { process: u64, outstanding: OpId },
    #[error("no operation {0}")]
    NoSuchOp(OpId),
    #[error("operation {0} has ended already")]
    Ended(OpId),
    #[error("operation {op} ends at {at}, before its invocation at {invoked}")]
    EndsBeforeInvoked { op: OpId, at: u64, invoked: u64 },
    #[error("operation {op}: {answer:?} is not an answer to {call:?}")]
    WrongAnswer { op: OpId, call: Call, answer: Answer },
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    ops: Vec<Operation>,
    #[serde(skip)]
    open: BTreeMap<u64, OpId>,
}
impl History {
    #[must_use]
    pub fn new() -> History {
        History::default()
    }
    pub fn invoke(
        &mut self,
        process: u64,
        key: &str,
        call: Call,
        at: u64,
    ) -> Result<OpId, HistoryError> {
        if let Some(&outstanding) = self.open.get(&process) {
            return Err(HistoryError::Outstanding { process, outstanding });
        }
        let id = self.ops.len() as u64;
        self.ops.push(Operation { process, key: key.to_string(), call, invoked: at, ended: None });
        self.open.insert(process, id);
        Ok(id)
    }
    pub fn ok(&mut self, op: OpId, at: u64, answer: Answer) -> Result<(), HistoryError> {
        let call = self.get(op)?.call;
        let fits = matches!(
            (call, answer),
            (Call::Read, Answer::Read(_))
                | (Call::Write(_) | Call::Delete, Answer::Done)
                | (Call::Cas { .. }, Answer::Cas(_))
        );
        if !fits {
            return Err(HistoryError::WrongAnswer { op, call, answer });
        }
        self.end(op, Ended::Ok { at, answer }, Some(at))
    }
    pub fn fail(&mut self, op: OpId, at: u64) -> Result<(), HistoryError> {
        self.end(op, Ended::Failed { at }, Some(at))
    }
    pub fn unknown(&mut self, op: OpId, deadline: Option<u64>) -> Result<(), HistoryError> {
        self.end(op, Ended::Unknown { deadline }, deadline)
    }
    #[must_use]
    pub fn operations(&self) -> &[Operation] {
        &self.ops
    }
    fn get(&self, op: OpId) -> Result<&Operation, HistoryError> {
        let o = self
            .ops
            .get(usize::try_from(op).unwrap_or(usize::MAX))
            .ok_or(HistoryError::NoSuchOp(op))?;
        if o.ended.is_some() {
            return Err(HistoryError::Ended(op));
        }
        Ok(o)
    }
    fn end(&mut self, op: OpId, ended: Ended, at: Option<u64>) -> Result<(), HistoryError> {
        let invoked = self.get(op)?.invoked;
        if let Some(at) = at.filter(|&a| a < invoked) {
            return Err(HistoryError::EndsBeforeInvoked { op, at, invoked });
        }
        let i = usize::try_from(op).unwrap_or(usize::MAX);
        let process = self.ops[i].process;
        self.ops[i].ended = Some(ended);
        self.open.remove(&process);
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub budget: u64,
}
impl Default for Options {
    fn default() -> Options {
        Options { budget: check::linear::DEFAULT_BUDGET }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Validity {
    Valid,
    Invalid,
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyVerdict {
    Linearizable { order: Vec<OpId> },
    NotLinearizable { partial: Vec<OpId>, stuck: Vec<OpId> },
    Unknown { why: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub validity: Validity,
    pub keys: BTreeMap<String, KeyVerdict>,
}
#[must_use]
pub fn check(h: &History, o: &Options) -> Verdict {
    let mut by_key: BTreeMap<&str, Vec<(OpId, &Operation)>> = BTreeMap::new();
    for (id, op) in (0..).zip(&h.ops) {
        by_key.entry(op.key.as_str()).or_default().push((id, op));
    }
    let keys: BTreeMap<String, KeyVerdict> = by_key
        .into_iter()
        .map(|(key, ops)| (key.to_string(), key_verdict(&ops, o.budget)))
        .collect();
    let validity = if keys.values().any(|k| matches!(k, KeyVerdict::NotLinearizable { .. })) {
        Validity::Invalid
    } else if keys.values().any(|k| matches!(k, KeyVerdict::Unknown { .. })) {
        Validity::Unknown
    } else {
        Validity::Valid
    };
    Verdict { validity, keys }
}
fn key_verdict(ops: &[(OpId, &Operation)], budget: u64) -> KeyVerdict {
    let searched: Vec<Op<RegisterOp, RegisterOut>> =
        ops.iter().filter_map(|&(id, op)| search_op(id, op)).collect();
    let decided: Vec<LinOp> = ops.iter().filter_map(|&(id, op)| oracle_op(id, op)).collect();
    match search::search(&Register, &searched, budget) {
        Outcome::Linearizable(order) => match oracle::order_valid(&decided, &order) {
            Ok(()) => KeyVerdict::Linearizable { order },
            Err(e) => KeyVerdict::Unknown { why: format!("the validator refused the order: {e}") },
        },
        Outcome::NotLinearizable { partial, stuck } => {
            match oracle::register_linearizable(&decided, budget) {
                oracle::Answer::NotLinearizable => KeyVerdict::NotLinearizable { partial, stuck },
                oracle::Answer::Linearizable(order) => KeyVerdict::Unknown {
                    why: format!(
                        "the search found no linearization, the validator found {order:?}"
                    ),
                },
                oracle::Answer::Unknown => {
                    KeyVerdict::Unknown { why: "the validator's budget ran out".into() }
                }
            }
        }
        Outcome::Unknown { steps } => {
            KeyVerdict::Unknown { why: format!("the search's budget ran out after {steps} steps") }
        }
    }
}
fn vid(v: Value) -> check::linear::model::Vid {
    (v, 0)
}
fn search_op(id: OpId, op: &Operation) -> Option<Op<RegisterOp, RegisterOut>> {
    let input = match op.call {
        Call::Read => RegisterOp::Read,
        Call::Write(v) => RegisterOp::Write(vid(v)),
        Call::Delete => RegisterOp::Delete,
        Call::Cas { expected, new } => {
            RegisterOp::Cas { expected: expected.map(vid), new: new.map(vid) }
        }
    };
    let (ret, output) = match op.ended.unwrap_or(Ended::Unknown { deadline: None }) {
        Ended::Failed { .. } => return None,
        Ended::Ok { at, answer } => {
            let out = match answer {
                Answer::Read(v) => RegisterOut::Read(v.map(vid)),
                Answer::Done => RegisterOut::Done,
                Answer::Cas(applied) => RegisterOut::Cas(applied),
            };
            (Some(at), Some(out))
        }
        Ended::Unknown { .. } if op.call == Call::Read => return None,
        Ended::Unknown { deadline } => (deadline, None),
    };
    let lazy = output.is_none();
    Some(Op { id, call: op.invoked, ret, input, output, lazy })
}
fn oracle_op(id: OpId, op: &Operation) -> Option<LinOp> {
    let ended = op.ended.unwrap_or(Ended::Unknown { deadline: None });
    let end = match ended {
        Ended::Failed { .. } => return None,
        Ended::Ok { at, .. } => End::Returned(at),
        Ended::Unknown { deadline } => End::Unknown { deadline },
    };
    let answer = match ended {
        Ended::Ok { answer, .. } => Some(answer),
        _ => None,
    };
    let rop = match (op.call, answer) {
        (Call::Read, Some(Answer::Read(saw))) => RegOp::Read { saw },
        (Call::Read, _) => return None,
        (Call::Write(v), _) => RegOp::Write(v),
        (Call::Delete, _) => RegOp::Delete,
        (Call::Cas { expected, new }, a) => {
            RegOp::Cas { expected, new, applied: matches!(a, Some(Answer::Cas(true))) }
        }
    };
    Some(LinOp { id, call: op.invoked, end, op: rop })
}
