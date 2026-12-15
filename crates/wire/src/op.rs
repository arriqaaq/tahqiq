use crate::Bytes;
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Op {
    Begin {
        write: bool,
        mode: String,
    },
    Commit,
    Abort,
    Publish,
    AwaitAck {
        ticket: u64,
    },
    Get {
        key: Bytes,
    },
    GetMany {
        keys: Vec<Bytes>,
    },
    GetLocked {
        key: Bytes,
    },
    GetAt {
        key: Bytes,
        at: u64,
    },
    Put {
        key: Bytes,
        value: Bytes,
    },
    Insert {
        key: Bytes,
        value: Bytes,
    },
    Cas {
        key: Bytes,
        expected: Option<Bytes>,
        value: Option<Bytes>,
    },
    Delete {
        key: Bytes,
    },
    DeleteRange {
        lo: Bytes,
        hi: Bytes,
    },
    Scan {
        lo: Bytes,
        hi: Bytes,
        limit: Option<u32>,
        reverse: bool,
        page: u32,
        after: Option<Bytes>,
    },
    Count {
        lo: Bytes,
        hi: Bytes,
    },
    Timestamp,
    Savepoint,
    RollbackTo,
    Release,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[allow(missing_docs)]
pub enum OpKind {
    Begin,
    Commit,
    Abort,
    Publish,
    AwaitAck,
    Get,
    GetMany,
    GetLocked,
    GetAt,
    Put,
    Insert,
    Cas,
    Delete,
    DeleteRange,
    Scan,
    Count,
    Timestamp,
    Savepoint,
    RollbackTo,
    Release,
}
impl OpKind {
    pub const ALL: [OpKind; 20] = [
        OpKind::Begin,
        OpKind::Commit,
        OpKind::Abort,
        OpKind::Publish,
        OpKind::AwaitAck,
        OpKind::Get,
        OpKind::GetMany,
        OpKind::GetLocked,
        OpKind::GetAt,
        OpKind::Put,
        OpKind::Insert,
        OpKind::Cas,
        OpKind::Delete,
        OpKind::DeleteRange,
        OpKind::Scan,
        OpKind::Count,
        OpKind::Timestamp,
        OpKind::Savepoint,
        OpKind::RollbackTo,
        OpKind::Release,
    ];
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            OpKind::Begin => "begin",
            OpKind::Commit => "commit",
            OpKind::Abort => "abort",
            OpKind::Publish => "publish",
            OpKind::AwaitAck => "await-ack",
            OpKind::Get => "get",
            OpKind::GetMany => "get-many",
            OpKind::GetLocked => "get-locked",
            OpKind::GetAt => "get-at",
            OpKind::Put => "put",
            OpKind::Insert => "insert",
            OpKind::Cas => "cas",
            OpKind::Delete => "delete",
            OpKind::DeleteRange => "delete-range",
            OpKind::Scan => "scan",
            OpKind::Count => "count",
            OpKind::Timestamp => "timestamp",
            OpKind::Savepoint => "savepoint",
            OpKind::RollbackTo => "rollback-to",
            OpKind::Release => "release",
        }
    }
    #[must_use]
    pub fn writes(self) -> bool {
        matches!(
            self,
            OpKind::Commit
                | OpKind::Publish
                | OpKind::AwaitAck
                | OpKind::Put
                | OpKind::Insert
                | OpKind::Cas
                | OpKind::Delete
                | OpKind::DeleteRange
        )
    }
    #[must_use]
    pub fn is_data(self) -> bool {
        !matches!(
            self,
            OpKind::Begin
                | OpKind::Commit
                | OpKind::Abort
                | OpKind::Publish
                | OpKind::AwaitAck
                | OpKind::Savepoint
                | OpKind::RollbackTo
                | OpKind::Release
        )
    }
}
impl std::fmt::Display for OpKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}
impl Op {
    #[must_use]
    pub fn kind(&self) -> OpKind {
        match self {
            Op::Begin { .. } => OpKind::Begin,
            Op::Commit => OpKind::Commit,
            Op::Abort => OpKind::Abort,
            Op::Publish => OpKind::Publish,
            Op::AwaitAck { .. } => OpKind::AwaitAck,
            Op::Get { .. } => OpKind::Get,
            Op::GetMany { .. } => OpKind::GetMany,
            Op::GetLocked { .. } => OpKind::GetLocked,
            Op::GetAt { .. } => OpKind::GetAt,
            Op::Put { .. } => OpKind::Put,
            Op::Insert { .. } => OpKind::Insert,
            Op::Cas { .. } => OpKind::Cas,
            Op::Delete { .. } => OpKind::Delete,
            Op::DeleteRange { .. } => OpKind::DeleteRange,
            Op::Scan { .. } => OpKind::Scan,
            Op::Count { .. } => OpKind::Count,
            Op::Timestamp => OpKind::Timestamp,
            Op::Savepoint => OpKind::Savepoint,
            Op::RollbackTo => OpKind::RollbackTo,
            Op::Release => OpKind::Release,
        }
    }
}
