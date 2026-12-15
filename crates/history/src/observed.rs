use crate::bytes::{Bytes, byte_string};
use serde::{Deserialize, Serialize};
use types::TxnId;
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Key(#[serde(with = "byte_string")] pub Vec<u8>);
impl From<&[u8]> for Key {
    fn from(v: &[u8]) -> Self {
        Key(v.to_vec())
    }
}
impl From<Vec<u8>> for Key {
    fn from(v: Vec<u8>) -> Self {
        Key(v)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyBound {
    #[default]
    Unbounded,
    Included(Key),
    Excluded(Key),
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct KeyRange {
    pub start: KeyBound,
    pub end: KeyBound,
}
impl KeyRange {
    #[must_use]
    pub fn all() -> KeyRange {
        KeyRange::default()
    }
    pub fn half_open(start: impl Into<Key>, end: impl Into<Key>) -> KeyRange {
        KeyRange { start: KeyBound::Included(start.into()), end: KeyBound::Excluded(end.into()) }
    }
    #[must_use]
    pub fn contains(&self, key: &Key) -> bool {
        let above = match &self.start {
            KeyBound::Unbounded => true,
            KeyBound::Included(k) => key >= k,
            KeyBound::Excluded(k) => key > k,
        };
        let below = match &self.end {
            KeyBound::Unbounded => true,
            KeyBound::Included(k) => key <= k,
            KeyBound::Excluded(k) => key < k,
        };
        above && below
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct VersionRef {
    pub writer: TxnId,
    pub seq: u32,
    pub prev: Option<(TxnId, u32)>,
}
impl VersionRef {
    pub fn listed(list: impl IntoIterator<Item = (TxnId, u32)>) -> Vec<VersionRef> {
        let mut prev = None;
        list.into_iter()
            .map(|(writer, seq)| {
                let v = VersionRef { writer, seq, prev };
                prev = Some((writer, seq));
                v
            })
            .collect()
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mop {
    Read {
        key: Key,
        version: Option<VersionRef>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        elements: Vec<VersionRef>,
    },
    Write {
        key: Key,
        version: VersionRef,
    },
    Delete {
        key: Key,
    },
    Scan {
        range: KeyRange,
        limit: Option<u32>,
        reverse: bool,
        rows: Vec<(Key, VersionRef)>,
    },
    DeleteRange {
        range: KeyRange,
    },
    Cas {
        key: Key,
        expected: Option<VersionRef>,
        version: VersionRef,
        applied: bool,
    },
    Stamp {
        value: u64,
    },
    Count {
        range: KeyRange,
        count: u64,
    },
}
impl Mop {
    #[must_use]
    pub fn key(&self) -> Option<&Key> {
        match self {
            Mop::Read { key, .. }
            | Mop::Write { key, .. }
            | Mop::Delete { key }
            | Mop::Cas { key, .. } => Some(key),
            Mop::Scan { .. } | Mop::DeleteRange { .. } | Mop::Stamp { .. } | Mop::Count { .. } => {
                None
            }
        }
    }
    #[must_use]
    pub fn covers(&self, key: &Key) -> bool {
        let Mop::Scan { range, limit, reverse, rows } = self else { return false };
        if !range.contains(key) {
            return false;
        }
        let inside: Vec<&Key> = rows.iter().map(|(k, _)| k).filter(|k| range.contains(k)).collect();
        let in_order = inside.windows(2).all(|w| if *reverse { w[0] > w[1] } else { w[0] < w[1] });
        if !in_order {
            return inside.contains(&key);
        }
        match limit {
            Some(l) if rows.len() >= *l as usize => match inside.last() {
                Some(last) if *reverse => key >= *last,
                Some(last) => key <= *last,
                None => false,
            },
            _ => true,
        }
    }
    #[must_use]
    pub fn is_write(&self) -> bool {
        matches!(self, Mop::Write { .. } | Mop::Delete { .. } | Mop::DeleteRange { .. })
            || matches!(self, Mop::Cas { applied: true, .. })
    }
}
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Ok,
    Fail,
    #[default]
    Info,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CommitInfo {
    pub outcome: Outcome,
    #[serde(default)]
    pub published_ns: Option<u64>,
    #[serde(default)]
    pub acked_ns: Option<u64>,
}
impl CommitInfo {
    #[must_use]
    pub fn new(outcome: Outcome) -> CommitInfo {
        CommitInfo { outcome, published_ns: None, acked_ns: None }
    }
    #[must_use]
    pub fn is_two_step(&self) -> bool {
        self.published_ns.is_some()
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Observed {
    pub mops: Vec<Mop>,
    pub commit: CommitInfo,
}
impl Observed {
    #[must_use]
    pub fn new(mops: Vec<Mop>, outcome: Outcome) -> Observed {
        Observed { mops, commit: CommitInfo::new(outcome) }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Completion {
    pub outcome: Outcome,
    #[serde(default)]
    pub value: Bytes,
    #[serde(default)]
    pub error: Option<String>,
}
impl Completion {
    #[must_use]
    pub fn new(outcome: Outcome) -> Completion {
        Completion { outcome, value: Bytes::default(), error: None }
    }
}
