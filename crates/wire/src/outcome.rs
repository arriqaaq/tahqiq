use crate::{Bytes, ControlKind, OpKind, Value};
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Certainty {
    Definite,
    Indefinite,
}
impl Certainty {
    #[must_use]
    pub fn weakest(self, other: Certainty) -> Certainty {
        self.max(other)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub name: String,
    pub certainty: Certainty,
    #[serde(default)]
    pub detail: String,
}
impl Refusal {
    #[must_use]
    pub fn definite(name: impl Into<String>, detail: impl Into<String>) -> Refusal {
        Refusal { name: name.into(), certainty: Certainty::Definite, detail: detail.into() }
    }
    #[must_use]
    pub fn indefinite(name: impl Into<String>, detail: impl Into<String>) -> Refusal {
        Refusal { name: name.into(), certainty: Certainty::Indefinite, detail: detail.into() }
    }
    #[must_use]
    pub fn not_supported(detail: impl Into<String>) -> Refusal {
        Refusal::definite(names::NOT_SUPPORTED, detail)
    }
    #[must_use]
    pub fn mismatch(detail: impl Into<String>) -> Refusal {
        Refusal::definite(names::MISMATCH, detail)
    }
    #[must_use]
    pub fn bad_call(detail: impl Into<String>) -> Refusal {
        Refusal::definite(names::BAD_CALL, detail)
    }
}
pub mod names {
    pub const NOT_SUPPORTED: &str = "NotSupported";
    pub const MISMATCH: &str = "Mismatch";
    pub const BAD_CALL: &str = "BadCall";
    pub const VERIFY_MISMATCH: &str = "VerifyMismatch";
    pub const OVERSIZED: &str = "Oversized";
    pub const ALL: [&str; 5] = [NOT_SUPPORTED, MISMATCH, BAD_CALL, VERIFY_MISMATCH, OVERSIZED];
    #[must_use]
    pub fn is_reserved(name: &str) -> bool {
        ALL.contains(&name)
    }
}
pub type Row = (Bytes, Bytes);
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Answer {
    Done,
    Committed { commit_version: Option<u64> },
    Ticket { ticket: u64 },
    Value { value: Option<Bytes> },
    Values { values: Vec<Option<Bytes>> },
    Page { rows: Vec<Row>, next: Option<Bytes> },
    Count { count: u64 },
    Timestamp { value: u64 },
    Status { detail: Value },
}
impl Answer {
    #[must_use]
    pub fn fits_op(&self, op: OpKind, autocommit: bool) -> bool {
        use OpKind::*;
        match self {
            Answer::Done => match op {
                Begin | Abort | Savepoint | RollbackTo | Release => true,
                Put | Insert | Cas | Delete | DeleteRange => !autocommit,
                _ => false,
            },
            Answer::Committed { .. } => match op {
                Commit | AwaitAck => true,
                Put | Insert | Cas | Delete | DeleteRange => autocommit,
                _ => false,
            },
            Answer::Ticket { .. } => op == Publish,
            Answer::Value { .. } => matches!(op, Get | GetLocked | GetAt),
            Answer::Values { .. } => op == GetMany,
            Answer::Page { .. } => op == Scan,
            Answer::Count { .. } => op == Count,
            Answer::Timestamp { .. } => op == Timestamp,
            Answer::Status { .. } => false,
        }
    }
    #[must_use]
    pub fn fits_control(&self, control: ControlKind) -> bool {
        match self {
            Answer::Done => {
                matches!(
                    control,
                    ControlKind::Shutdown
                        | ControlKind::Maintain
                        | ControlKind::Setup
                        | ControlKind::Join
                        | ControlKind::Leave
                        | ControlKind::Endpoints
                )
            }
            Answer::Page { .. } => control == ControlKind::Verify,
            Answer::Status { .. } => control == ControlKind::Status,
            _ => false,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Outcome {
    Ok { answer: Answer },
    Err(Refusal),
}
impl Outcome {
    #[must_use]
    pub fn ok(answer: Answer) -> Outcome {
        Outcome::Ok { answer }
    }
}
impl From<Result<Answer, Refusal>> for Outcome {
    fn from(r: Result<Answer, Refusal>) -> Outcome {
        match r {
            Ok(answer) => Outcome::Ok { answer },
            Err(refusal) => Outcome::Err(refusal),
        }
    }
}
