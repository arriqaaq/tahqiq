use crate::classes::FileClasses;
use crate::model::{ByteRuns, RecordError, StableModel};
use serde::{Deserialize, Serialize};
use std::io;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::path::Path;
use types::{FaultKey, FileClass, Rot};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum When {
    Down,
    Live { at: FaultKey },
    Write { at: FaultKey, offset: u64, len: u64, how: Rot },
    Read { at: FaultKey, offset: u64, len: u64, read: types::ReadDamage },
}
impl When {
    #[must_use]
    pub fn reading(&self) -> Option<Range<u64>> {
        match self {
            When::Read { offset, len, .. } => Some(*offset..offset + len),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestFile {
    pub path: String,
    pub class: Option<FileClass>,
    pub synced: u64,
}
#[derive(Debug)]
pub struct Rest<'a> {
    model: &'a StableModel,
    classes: &'a FileClasses,
    root: &'a Path,
    incarnation: u64,
    when: When,
}
impl<'a> Rest<'a> {
    #[must_use]
    pub fn new(
        model: &'a StableModel,
        classes: &'a FileClasses,
        root: &'a Path,
        incarnation: u64,
        when: When,
    ) -> Rest<'a> {
        Rest { model, classes, root, incarnation, when }
    }
    #[must_use]
    pub fn damaged(&self) -> bool {
        self.model.has_active_damage()
    }
    #[must_use]
    pub fn when(&self) -> &When {
        &self.when
    }
    #[must_use]
    pub fn incarnation(&self) -> u64 {
        self.incarnation
    }
    #[must_use]
    pub fn files(&self) -> Vec<RestFile> {
        self.model
            .files_at_rest()
            .into_iter()
            .filter(|(_, synced)| *synced > 0)
            .map(|(path, synced)| RestFile { class: self.classes.class_of(&path), path, synced })
            .collect()
    }
    pub fn clean_pages(&self, path: &str, range: Range<u64>) -> Result<Vec<u64>, RecordError> {
        self.model.clean_pages(path, range)
    }
    pub fn previous_synced(&self, path: &str, page: u64) -> Result<Option<ByteRuns>, RecordError> {
        self.model.previous_synced(path, page)
    }
    #[must_use]
    pub fn wholly_at_rest(&self, path: &str) -> bool {
        self.model.is_wholly_at_rest(path)
    }
    #[must_use]
    pub fn size(&self, path: &str) -> Option<u64> {
        self.model.size_of(path)
    }
    #[must_use]
    pub fn at_rest(&self, path: &str, range: Range<u64>) -> bool {
        self.model.is_at_rest(path, range)
    }
    pub fn read(&self, path: &str, range: Range<u64>) -> io::Result<Vec<u8>> {
        let f = std::fs::File::open(self.root.join(path))?;
        let mut buf = vec![0; usize::try_from(range.end - range.start).unwrap_or(0)];
        f.read_exact_at(&mut buf, range.start)?;
        Ok(buf)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Bytes(Vec<u8>),
    Unreadable(u64),
    Landed(u64),
    Dropped(u64),
    Meta(crate::model::MetaChange),
}
impl Change {
    #[must_use]
    pub fn len(&self) -> u64 {
        match self {
            Change::Bytes(b) => b.len() as u64,
            Change::Unreadable(n) | Change::Landed(n) | Change::Dropped(n) => *n,
            Change::Meta(_) => 0,
        }
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub path: String,
    pub offset: u64,
    pub how: Rot,
    pub change: Change,
}
pub trait Damager: Send {
    fn choose(&mut self, rest: &Rest<'_>) -> Option<Choice>;
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Damaged {
    pub id: u64,
    pub incarnation: u64,
    pub when: When,
    pub path: String,
    pub class: Option<FileClass>,
    pub offset: u64,
    pub len: u64,
    pub how: Rot,
    pub before: Vec<u8>,
    pub after: Vec<u8>,
    #[serde(default)]
    pub intended: Option<u64>,
}
#[derive(Debug)]
pub struct SharedDamager<D>(pub std::sync::Arc<std::sync::Mutex<D>>);
impl<D: Damager> Damager for SharedDamager<D> {
    fn choose(&mut self, rest: &Rest<'_>) -> Option<Choice> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).choose(rest)
    }
}
