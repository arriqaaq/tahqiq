use crate::event::{Entry, Event, FaultOp, FaultStep};
use crate::fold::Fold;
use crate::observed::Outcome;
use std::collections::BTreeMap;
use types::ProcessId;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Other,
    Invoke,
    Complete,
    Abandon,
    Late,
    FaultInvoke,
    FaultComplete,
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PairError {
    #[error("not-dense: entry {position} has index {index}")]
    NotDense { position: u64, index: u64 },
    #[error("double-invocation: process {process} invoked at {index} while {running} was running")]
    DoubleInvocation { process: ProcessId, running: u64, index: u64 },
    #[error("invoke-after-info: process {process} invoked at {index} after its info at {info}")]
    InvokeAfterInfo { process: ProcessId, info: u64, index: u64 },
    #[error("completion-without-invocation: entry {index} completes {invoke}, not an invocation")]
    CompletionWithoutInvocation { invoke: u64, index: u64 },
    #[error("double-completion: entry {index} completes {invoke}, already completed at {first}")]
    DoubleCompletion { invoke: u64, first: u64, index: u64 },
    #[error("late-without-abandon: entry {index} is a late reply to {invoke}, never abandoned")]
    LateWithoutAbandon { invoke: u64, index: u64 },
}
impl PairError {
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            PairError::NotDense { .. } => "not-dense",
            PairError::DoubleInvocation { .. } => "double-invocation",
            PairError::InvokeAfterInfo { .. } => "invoke-after-info",
            PairError::CompletionWithoutInvocation { .. } => "completion-without-invocation",
            PairError::DoubleCompletion { .. } => "double-completion",
            PairError::LateWithoutAbandon { .. } => "late-without-abandon",
        }
    }
    #[must_use]
    pub fn index(&self) -> u64 {
        match self {
            PairError::NotDense { position, .. } => *position,
            PairError::DoubleInvocation { index, .. }
            | PairError::InvokeAfterInfo { index, .. }
            | PairError::CompletionWithoutInvocation { index, .. }
            | PairError::DoubleCompletion { index, .. }
            | PairError::LateWithoutAbandon { index, .. } => *index,
        }
    }
}
const NONE: u64 = u64::MAX;
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PairIndex {
    role: Vec<Role>,
    partner: Vec<u64>,
    late: BTreeMap<u64, u64>,
}
impl PairIndex {
    pub fn build<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> Result<PairIndex, PairError> {
        crate::fold::run(PairIndexFold::default(), entries)
    }
    #[must_use]
    pub fn len(&self) -> usize {
        self.role.len()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.role.is_empty()
    }
    #[must_use]
    pub fn role(&self, index: u64) -> Option<Role> {
        self.role.get(usize::try_from(index).ok()?).copied()
    }
    fn partner(&self, index: u64) -> Option<u64> {
        let p = *self.partner.get(usize::try_from(index).ok()?)?;
        (p != NONE).then_some(p)
    }
    #[must_use]
    pub fn completion(&self, invoke: u64) -> Option<u64> {
        match self.role(invoke)? {
            Role::Invoke | Role::FaultInvoke => self.partner(invoke),
            _ => None,
        }
    }
    #[must_use]
    pub fn invocation(&self, index: u64) -> Option<u64> {
        match self.role(index)? {
            Role::Complete | Role::Abandon | Role::Late | Role::FaultComplete => {
                self.partner(index)
            }
            _ => None,
        }
    }
    #[must_use]
    pub fn late_reply(&self, invoke: u64) -> Option<u64> {
        self.late.get(&invoke).copied()
    }
    pub fn open(&self) -> impl Iterator<Item = u64> + '_ {
        (0u64..)
            .zip(self.role.iter().zip(&self.partner))
            .filter_map(|(i, (r, p))| (*r == Role::Invoke && *p == NONE).then_some(i))
    }
}
#[derive(Debug, Default)]
pub struct PairIndexFold {
    index: PairIndex,
    running: BTreeMap<ProcessId, u64>,
    open: BTreeMap<u64, ProcessId>,
    retired: BTreeMap<ProcessId, u64>,
    error: Option<PairError>,
}
impl PairIndexFold {
    fn push(&mut self, role: Role, partner: u64) {
        self.index.role.push(role);
        self.index.partner.push(partner);
    }
    fn target(&self, invoke: u64, index: u64, want: Role) -> Result<(), PairError> {
        if invoke >= index || self.index.role(invoke) != Some(want) {
            return Err(PairError::CompletionWithoutInvocation { invoke, index });
        }
        if let Some(first) = self.index.partner(invoke) {
            return Err(PairError::DoubleCompletion { invoke, first, index });
        }
        Ok(())
    }
    fn complete(&mut self, invoke: u64, index: u64, role: Role, info: bool) {
        self.index.partner[usize::try_from(invoke).unwrap_or(usize::MAX)] = index;
        self.push(role, invoke);
        if let Some(process) = self.open.remove(&invoke) {
            self.running.remove(&process);
            if info {
                self.retired.insert(process, index);
            }
        }
    }
    fn step_checked(&mut self, position: u64, entry: &Entry) -> Result<(), PairError> {
        if entry.index != position {
            return Err(PairError::NotDense { position, index: entry.index });
        }
        let i = position;
        match &entry.event {
            Event::Invoke { process, .. } => {
                if let Some(&info) = self.retired.get(process) {
                    return Err(PairError::InvokeAfterInfo { process: *process, info, index: i });
                }
                if let Some(&running) = self.running.get(process) {
                    return Err(PairError::DoubleInvocation {
                        process: *process,
                        running,
                        index: i,
                    });
                }
                self.running.insert(*process, i);
                self.open.insert(i, *process);
                self.push(Role::Invoke, NONE);
            }
            Event::Complete { invoke, completion, .. } => {
                self.target(*invoke, i, Role::Invoke)?;
                self.complete(*invoke, i, Role::Complete, completion.outcome == Outcome::Info);
            }
            Event::Abandon { invoke, .. } => {
                self.target(*invoke, i, Role::Invoke)?;
                self.complete(*invoke, i, Role::Abandon, true);
            }
            Event::Late { invoke, .. } => {
                let invoke = *invoke;
                if invoke >= i || self.index.role(invoke) != Some(Role::Invoke) {
                    return Err(PairError::CompletionWithoutInvocation { invoke, index: i });
                }
                let abandoned = self
                    .index
                    .partner(invoke)
                    .is_some_and(|c| self.index.role(c) == Some(Role::Abandon));
                if !abandoned {
                    return Err(PairError::LateWithoutAbandon { invoke, index: i });
                }
                if let Some(&first) = self.index.late.get(&invoke) {
                    return Err(PairError::DoubleCompletion { invoke, first, index: i });
                }
                self.index.late.insert(invoke, i);
                self.push(Role::Late, invoke);
            }
            Event::FaultOp { op: FaultOp { step, .. }, .. } => match step {
                FaultStep::Invoke => self.push(Role::FaultInvoke, NONE),
                FaultStep::Complete { invoke } => {
                    self.target(*invoke, i, Role::FaultInvoke)?;
                    self.index.partner[usize::try_from(*invoke).unwrap_or(usize::MAX)] = i;
                    self.push(Role::FaultComplete, *invoke);
                }
            },
            _ => self.push(Role::Other, NONE),
        }
        Ok(())
    }
}
impl Fold for PairIndexFold {
    type Output = Result<PairIndex, PairError>;
    fn step(&mut self, entry: &Entry) {
        if self.error.is_some() {
            return;
        }
        let position = self.index.role.len() as u64;
        if let Err(e) = self.step_checked(position, entry) {
            self.error = Some(e);
        }
    }
    fn finish(self) -> Self::Output {
        match self.error {
            Some(e) => Err(e),
            None => Ok(self.index),
        }
    }
}
