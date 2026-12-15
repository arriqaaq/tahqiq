use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Dentry {
    pub path: String,
    pub gone: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum FsEvent {
    Existing {
        path: String,
        entry: ExistingEntry,
    },
    Create {
        path: String,
    },
    Mkdir {
        path: String,
    },
    Link {
        from: String,
        to: String,
    },
    Unlink {
        path: String,
        saved: String,
    },
    Rmdir {
        path: String,
    },
    Rename {
        from: String,
        to: String,
        saved: Option<String>,
    },
    Write {
        path: String,
        offset: u64,
        data: Vec<u8>,
        old: Vec<u8>,
    },
    Truncate {
        path: String,
        size: u64,
        cut: Vec<u8>,
    },
    Fsync {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dentry: Option<Dentry>,
    },
    Fdatasync {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dentry: Option<Dentry>,
    },
    Fsyncdir {
        path: String,
    },
    WritebackError {
        path: String,
    },
    Release {
        path: String,
    },
    Evict {
        path: String,
    },
    Damage {
        path: String,
        offset: u64,
        before: Vec<u8>,
        after: Vec<u8>,
    },
    Unreadable {
        path: String,
        offset: u64,
        len: u64,
    },
    Misread {
        path: String,
        offset: u64,
        before: Vec<u8>,
        seen: Vec<u8>,
        transient: bool,
    },
    Meta {
        path: String,
        change: MetaChange,
    },
    Misdirect {
        path: String,
        intended: u64,
        kept: Vec<u8>,
        landed: u64,
        replaced: Vec<u8>,
        data: Vec<u8>,
    },
    Lose {
        path: String,
        offset: u64,
        before: Vec<u8>,
        after: Vec<u8>,
    },
    Kill,
    Launch,
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MetaChange {
    Vanish,
    Unopenable,
    Resize { size: u64 },
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExistingEntry {
    Dir,
    File { size: u64 },
    Link { of: String },
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recorded {
    pub changed: bool,
    pub released: Vec<String>,
    pub cleared: Vec<u64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecordError {
    Dead,
    NotFound(String),
    Exists(String),
    NotADirectory(String),
    IsADirectory(String),
    NotEmpty(String),
    Invalid(String),
}
impl std::fmt::Display for RecordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RecordError::Dead => write!(f, "the disk is dead after a kill"),
            RecordError::NotFound(p) => write!(f, "no such entry: {p:?}"),
            RecordError::Exists(p) => write!(f, "entry exists: {p:?}"),
            RecordError::NotADirectory(p) => write!(f, "not a directory: {p:?}"),
            RecordError::IsADirectory(p) => write!(f, "is a directory: {p:?}"),
            RecordError::NotEmpty(p) => write!(f, "directory not empty: {p:?}"),
            RecordError::Invalid(why) => write!(f, "invalid event: {why}"),
        }
    }
}
impl std::error::Error for RecordError {}
impl FsEvent {
    #[must_use]
    pub fn at_rest(&self) -> bool {
        matches!(self, FsEvent::Damage { .. } | FsEvent::Unreadable { .. } | FsEvent::Meta { .. })
    }
}
