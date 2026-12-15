use crate::handshake::Rejection;
use proc::{Exit, Killer};
use std::time::Duration;
use types::{Endpoint, Incarnation, SessionId};
use wire::{Certainty, FrameError, Hello, Outcome, Value};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    Hello,
    Open,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KillReason {
    Requested,
    Deadline,
    Hung(Stage),
    Rejected,
    Violation,
    Lingered,
}
#[derive(Debug, Clone, PartialEq)]
pub enum Ending {
    Killed { by: Killer, reason: Option<KillReason> },
    Shutdown,
    Restart { reason: String },
    Refused { name: String, detail: String, declared: bool },
    Failed { msg: String },
    Rejected(Vec<Rejection>),
    Hung { stage: Stage, waited: Duration },
    Violation { rule: &'static str, detail: String },
    Crashed { after_restart: Option<String> },
}
impl Ending {
    #[must_use]
    pub fn is_expected(&self) -> bool {
        matches!(
            self,
            Ending::Killed {
                reason: None | Some(KillReason::Requested | KillReason::Deadline),
                ..
            } | Ending::Shutdown
        )
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct End {
    pub ending: Ending,
    pub exit: Exit,
    pub verified: Result<(), String>,
}
#[derive(Debug, Clone, Default)]
pub(crate) struct Facts {
    pub(crate) kill_reason: Option<KillReason>,
    pub(crate) violation: Option<(&'static str, String)>,
    pub(crate) restart: Option<String>,
    pub(crate) refused: Option<(String, String, bool)>,
    pub(crate) failed: Option<String>,
    pub(crate) rejected: Option<Vec<Rejection>>,
    pub(crate) hung: Option<(Stage, Duration)>,
    pub(crate) shutdown_answered: bool,
}
impl Facts {
    pub(crate) fn ending(&self, exit: &Exit) -> Ending {
        if let Some((rule, detail)) = &self.violation {
            return Ending::Violation { rule, detail: detail.clone() };
        }
        match exit.killed_by {
            Some(Killer::Disk) => Ending::Killed { by: Killer::Disk, reason: None },
            Some(Killer::Harness) => self.harness_kill(),
            None => self.by_itself(exit),
        }
    }
    fn harness_kill(&self) -> Ending {
        let killed = |reason| Ending::Killed { by: Killer::Harness, reason };
        match self.kill_reason {
            Some(KillReason::Hung(stage)) => {
                let waited = self.hung.map_or(Duration::ZERO, |(_, w)| w);
                Ending::Hung { stage, waited }
            }
            Some(KillReason::Rejected) => {
                Ending::Rejected(self.rejected.clone().unwrap_or_default())
            }
            Some(KillReason::Violation) => Ending::Violation {
                rule: "end",
                detail: "killed for a violation that was not recorded".into(),
            },
            Some(KillReason::Lingered | KillReason::Requested) if self.restart.is_some() => {
                Ending::Restart { reason: self.restart.clone().unwrap_or_default() }
            }
            Some(KillReason::Lingered) => self.lingered(),
            reason => killed(reason),
        }
    }
    fn lingered(&self) -> Ending {
        if let Some((name, detail, declared)) = &self.refused {
            Ending::Refused { name: name.clone(), detail: detail.clone(), declared: *declared }
        } else if let Some(msg) = &self.failed {
            Ending::Failed { msg: msg.clone() }
        } else if self.shutdown_answered {
            Ending::Violation {
                rule: "end",
                detail: "did not exit after answering shutdown".into(),
            }
        } else {
            Ending::Violation { rule: "end", detail: "closed stdout and did not exit".into() }
        }
    }
    fn by_itself(&self, exit: &Exit) -> Ending {
        if let Some(reason) = &self.restart {
            return if exit.success() {
                Ending::Restart { reason: reason.clone() }
            } else {
                Ending::Crashed { after_restart: Some(reason.clone()) }
            };
        }
        if self.shutdown_answered && exit.success() {
            return Ending::Shutdown;
        }
        if let Some((name, detail, declared)) = &self.refused {
            return Ending::Refused {
                name: name.clone(),
                detail: detail.clone(),
                declared: *declared,
            };
        }
        if let Some(msg) = &self.failed {
            return Ending::Failed { msg: msg.clone() };
        }
        Ending::Crashed { after_restart: None }
    }
}
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum LaunchError {
    #[error("cannot launch the driver: {0}")]
    Spawn(String),
    #[error("{who} already runs (pid {pid})")]
    Running { who: Endpoint, pid: u32 },
    #[error("handshake: {}", list(.0))]
    Rejected(Vec<Rejection>),
    #[error("no answer to {} within {waited:?}", stage_name(*.stage))]
    Hung { stage: Stage, waited: Duration },
    #[error("the store refused to open: {name}: {detail}")]
    Refused { name: String, detail: String, declared: bool },
    #[error("the driver failed: {msg}")]
    Failed { msg: String },
    #[error("{rule}: {detail}")]
    Violation { rule: &'static str, detail: String },
    #[error("the driver ended before it was ready: {}", .0.exit)]
    Ended(Box<End>),
}
fn stage_name(s: Stage) -> &'static str {
    match s {
        Stage::Hello => "init",
        Stage::Open => "open",
    }
}
fn list(rs: &[Rejection]) -> String {
    rs.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
}
impl LaunchError {
    pub(crate) fn from_end(end: End) -> LaunchError {
        match end.ending {
            Ending::Rejected(r) => LaunchError::Rejected(r),
            Ending::Hung { stage, waited } => LaunchError::Hung { stage, waited },
            Ending::Refused { name, detail, declared } => {
                LaunchError::Refused { name, detail, declared }
            }
            Ending::Failed { msg } => LaunchError::Failed { msg },
            Ending::Violation { rule, detail } => LaunchError::Violation { rule, detail },
            _ => LaunchError::Ended(Box::new(end)),
        }
    }
    #[must_use]
    pub fn is_recovery_hung(&self) -> bool {
        matches!(self, LaunchError::Hung { stage: Stage::Open, .. })
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Abandoned {
    Sent,
    Killed,
}
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CallError {
    #[error("worker {worker} has no session")]
    NoRoute { worker: types::WorkerId },
    #[error("the driver is not serving")]
    NotServing,
    #[error("session {session} of {sessions}")]
    NoSuchSession { session: SessionId, sessions: u32 },
    #[error("call {outstanding} is outstanding")]
    Busy { outstanding: u64 },
    #[error("cannot send the call: {0}")]
    Unencodable(FrameError),
    #[error("the call passed its deadline (abandon: {abandon:?})")]
    Deadline { abandon: Abandoned },
    #[error("the driver restarted: {reason}")]
    Restarted { reason: String },
    #[error("the driver ended with the call outstanding: {}", .0.exit)]
    Died(Box<End>),
}
impl CallError {
    #[must_use]
    pub fn certainty(&self) -> Certainty {
        if self.sent() { Certainty::Indefinite } else { Certainty::Definite }
    }
    #[must_use]
    pub fn sent(&self) -> bool {
        matches!(
            self,
            CallError::Deadline { .. } | CallError::Restarted { .. } | CallError::Died(_)
        )
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub who: Endpoint,
    pub incarnation: Incarnation,
    pub kind: EventKind,
}
#[derive(Debug, Clone, PartialEq)]
pub enum EventKind {
    Launched { pid: u32 },
    Hello(Box<Hello>),
    Ready { after: Duration },
    Note { kind: String, detail: Value },
    Restart { reason: String },
    Late { session: SessionId, id: u64, outcome: Outcome },
    Ended(End),
}
