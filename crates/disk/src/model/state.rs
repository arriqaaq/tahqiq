use super::damage::Active;
use super::event::{ExistingEntry, FsEvent, MetaChange, RecordError, Recorded};
use super::trail::Trail;
use super::{ORPHANS, PAGE, STAGING};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use types::FsOpKind;
const WORDS: usize = (PAGE / 64) as usize;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Inode(pub u64);
impl Inode {
    pub const ROOT: Inode = Inode(0);
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Dir,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Delta {
    mask: [u64; WORDS],
    bytes: Box<[u8]>,
}
impl Delta {
    fn new() -> Delta {
        Delta { mask: [0; WORDS], bytes: vec![0; PAGE as usize].into_boxed_slice() }
    }
    pub(crate) fn get(&self, i: usize) -> Option<u8> {
        (self.mask[i / 64] >> (i % 64) & 1 == 1).then(|| self.bytes[i])
    }
    fn set_if_absent(&mut self, i: usize, v: u8) {
        if self.mask[i / 64] >> (i % 64) & 1 == 0 {
            self.mask[i / 64] |= 1 << (i % 64);
            self.bytes[i] = v;
        }
    }
    fn zero_from(&mut self, lo: usize) {
        for i in lo..PAGE as usize {
            if self.mask[i / 64] >> (i % 64) & 1 == 1 {
                self.bytes[i] = 0;
            }
        }
    }
    pub(crate) fn runs(&self, lo: usize, hi: usize) -> Vec<(usize, Vec<u8>)> {
        let mut out: Vec<(usize, Vec<u8>)> = Vec::new();
        for i in lo..hi {
            if let Some(v) = self.get(i) {
                match out.last_mut() {
                    Some((start, run)) if *start + run.len() == i => run.push(v),
                    _ => out.push((i, vec![v])),
                }
            }
        }
        out
    }
}
pub(crate) type Mask = [u64; WORDS];
fn has(mask: &Mask, i: usize) -> bool {
    mask[i / 64] >> (i % 64) & 1 == 1
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Undo {
    pub(crate) event: u64,
    pub(crate) lo: usize,
    pub(crate) old: Vec<u8>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Base {
    pub(crate) held: Delta,
    pub(crate) changed: Mask,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Page {
    pub(crate) failed: bool,
    pub(crate) synced: Delta,
    pub(crate) written: (u64, u64),
    pub(crate) bases: Vec<Base>,
    pub(crate) undo: Vec<Undo>,
    pub(crate) changed_before: Mask,
}
impl Page {
    pub(crate) fn older(&self) -> usize {
        1 + self.bases.len() + self.undo.len().saturating_sub(1)
    }
    pub(crate) fn older_byte(&self, c: usize, i: usize) -> Option<u8> {
        let m = self.bases.len();
        match c {
            0 => self.synced.get(i),
            c if c <= m => self.bases[c - 1].held.get(i),
            c => self.version_byte(c - m, i),
        }
    }
    fn version_byte(&self, j: usize, i: usize) -> Option<u8> {
        self.undo[j..].iter().find(|u| i >= u.lo && i < u.lo + u.old.len()).map(|u| u.old[i - u.lo])
    }
    pub(crate) fn older_runs(&self, c: usize, lo: usize, hi: usize) -> Vec<(usize, Vec<u8>)> {
        let mut out: Vec<(usize, Vec<u8>)> = Vec::new();
        for i in lo..hi {
            if let Some(v) = self.older_byte(c, i) {
                match out.last_mut() {
                    Some((start, run)) if *start + run.len() == i => run.push(v),
                    _ => out.push((i, vec![v])),
                }
            }
        }
        out
    }
    pub(crate) fn older_is_synced(&self, c: usize, i: usize) -> bool {
        let m = self.bases.len();
        match c {
            0 => true,
            c if c <= m => !has(&self.bases[c - 1].changed, i),
            c => {
                !has(&self.changed_before, i)
                    && !self.undo[..c - m].iter().any(|u| i >= u.lo && i < u.lo + u.old.len())
            }
        }
    }
    pub(crate) fn first_after(&self, event: u64) -> usize {
        match self.undo.iter().rposition(|u| u.event <= event) {
            Some(k) => 1 + self.bases.len() + k,
            None => 0,
        }
    }
    fn base_of(&self, j: usize) -> Base {
        let mut held = Delta::new();
        let mut changed = self.changed_before;
        for u in &self.undo[j..] {
            for (k, v) in u.old.iter().enumerate() {
                held.set_if_absent(u.lo + k, *v);
            }
        }
        for u in &self.undo[..j] {
            for k in u.lo..u.lo + u.old.len() {
                changed[k / 64] |= 1 << (k % 64);
            }
        }
        Base { held, changed }
    }
    pub(crate) fn fail(&mut self) {
        let n = self.undo.len();
        for j in 1..n {
            let b = self.base_of(j);
            self.bases.push(b);
        }
        self.changed_before = self.base_of(n).changed;
        self.undo.clear();
        self.failed = true;
    }
    pub(crate) fn zero_disk_from(&mut self, lo: usize) {
        self.synced.zero_from(lo);
        for b in &mut self.bases {
            b.held.zero_from(lo);
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileState {
    pub(crate) size: u64,
    pub(crate) synced_size: u64,
    pub(crate) pages: BTreeMap<u64, Page>,
    pub(crate) previous: BTreeMap<u64, Delta>,
}
impl FileState {
    fn new(size: u64) -> FileState {
        FileState { size, synced_size: size, pages: BTreeMap::new(), previous: BTreeMap::new() }
    }
    fn touch(
        &mut self,
        written: (u64, u64),
        start: u64,
        old: impl Fn(u64) -> u8,
        len: u64,
        only: impl Fn(&FileState, u64) -> bool,
    ) {
        let end = start + len;
        let mut p = start / PAGE;
        while p * PAGE < end {
            if !only(self, p) {
                p += 1;
                continue;
            }
            let page = self.pages.entry(p).or_insert_with(|| Page {
                failed: false,
                synced: Delta::new(),
                written,
                bases: Vec::new(),
                undo: Vec::new(),
                changed_before: [0; WORDS],
            });
            page.failed = false;
            page.written = written;
            let lo = start.max(p * PAGE);
            let hi = end.min((p + 1) * PAGE);
            let values: Vec<u8> = (lo..hi).map(&old).collect();
            for (k, v) in values.iter().enumerate() {
                let i = (lo - p * PAGE) as usize + k;
                page.synced.set_if_absent(i, *v);
                for b in &mut page.bases {
                    b.held.set_if_absent(i, *v);
                }
            }
            page.undo.push(Undo { event: written.1, lo: (lo - p * PAGE) as usize, old: values });
            p += 1;
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Namespace {
    pub(crate) dirs: BTreeMap<Inode, BTreeMap<String, Inode>>,
}
impl Namespace {
    fn new() -> Namespace {
        Namespace { dirs: BTreeMap::from([(Inode::ROOT, BTreeMap::new())]) }
    }
    pub(crate) fn get(&self, dir: Inode, name: &str) -> Option<Inode> {
        self.dirs.get(&dir).and_then(|d| d.get(name)).copied()
    }
    pub(crate) fn apply(&mut self, changes: &[Change], kinds: &BTreeMap<Inode, Kind>) {
        for (dir, name, node) in changes {
            match node {
                None => {
                    if let Some(d) = self.dirs.get_mut(dir) {
                        d.remove(name);
                    }
                }
                Some(n) => {
                    self.dirs.entry(*dir).or_default().insert(name.clone(), *n);
                    if kinds.get(n) == Some(&Kind::Dir) {
                        self.dirs.entry(*n).or_default();
                    }
                }
            }
        }
    }
    pub(crate) fn paths(&self) -> BTreeMap<String, Inode> {
        let mut out = BTreeMap::new();
        let mut stack = vec![(Inode::ROOT, String::new())];
        while let Some((dir, prefix)) = stack.pop() {
            for (name, node) in self.dirs.get(&dir).into_iter().flatten() {
                let path =
                    if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
                if self.dirs.contains_key(node) {
                    stack.push((*node, path.clone()));
                }
                out.insert(path, *node);
            }
        }
        out
    }
    fn referenced(&self) -> BTreeSet<Inode> {
        self.dirs.values().flat_map(|d| d.values().copied()).collect()
    }
}
pub(crate) type Change = (Inode, String, Option<Inode>);
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NameOp {
    pub(crate) seq: u64,
    pub(crate) op: FsOpKind,
    pub(crate) path: String,
    pub(crate) to: Option<String>,
    pub(crate) changes: Vec<Change>,
    pub(crate) node: Inode,
    pub(crate) home: Inode,
    pub(crate) deps: Vec<u64>,
    pub(crate) dir_synced: bool,
    pub(crate) logged: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SizeOp {
    pub(crate) seq: u64,
    pub(crate) op: FsOpKind,
    pub(crate) path: String,
    pub(crate) file: Inode,
    pub(crate) size: u64,
    pub(crate) event: u64,
    pub(crate) journaled: bool,
    pub(crate) shrinks: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Saved {
    pub(crate) node: Inode,
    pub(crate) released: bool,
}
pub type ByteRuns = Vec<(u64, Vec<u8>)>;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingOp {
    pub seq: u64,
    pub op: FsOpKind,
    pub path: String,
    pub to: Option<String>,
    pub size: Option<u64>,
    pub deps: Vec<u64>,
    pub dir_synced: bool,
    pub committed: bool,
    #[serde(default)]
    pub logged: bool,
}
#[derive(Debug, Clone)]
pub struct StableModel {
    pub(crate) events: u64,
    pub(crate) next_node: u64,
    pub(crate) next_seq: u64,
    pub(crate) kinds: BTreeMap<Inode, Kind>,
    pub(crate) current: Namespace,
    pub(crate) base: Namespace,
    pub(crate) names: Vec<NameOp>,
    pub(crate) sizes: Vec<SizeOp>,
    pub(crate) committed: u64,
    pub(crate) files: BTreeMap<Inode, FileState>,
    pub(crate) saved: BTreeMap<String, Saved>,
    pub(crate) dead: bool,
    history_pages: usize,
    history: BTreeSet<(u64, Inode, u64)>,
    history_at: BTreeMap<(Inode, u64), u64>,
    released_sizes: BTreeMap<Inode, u64>,
    pub(crate) trail: Trail,
    pub(crate) damage: BTreeMap<u64, Active>,
    pub(crate) next_damage: u64,
    pub(crate) dirty: BTreeSet<Inode>,
    pub(crate) data_dirty: BTreeSet<Inode>,
    pub(crate) alloc_on_close: BTreeSet<Inode>,
    pub(crate) btrfs: super::btrfs::History,
}
impl PartialEq for StableModel {
    fn eq(&self, o: &StableModel) -> bool {
        let StableModel {
            events,
            next_node,
            next_seq,
            kinds,
            current,
            base,
            names,
            sizes,
            committed,
            files,
            saved,
            dead,
            history_pages,
            history,
            history_at,
            released_sizes,
            trail: _,
            damage,
            next_damage,
            dirty,
            data_dirty,
            alloc_on_close,
            btrfs,
        } = self;
        *events == o.events
            && *next_node == o.next_node
            && *next_seq == o.next_seq
            && *kinds == o.kinds
            && *current == o.current
            && *base == o.base
            && *names == o.names
            && *sizes == o.sizes
            && *committed == o.committed
            && *files == o.files
            && *saved == o.saved
            && *dead == o.dead
            && *history_pages == o.history_pages
            && *history == o.history
            && *history_at == o.history_at
            && *released_sizes == o.released_sizes
            && *damage == o.damage
            && *next_damage == o.next_damage
            && *dirty == o.dirty
            && *data_dirty == o.data_dirty
            && *alloc_on_close == o.alloc_on_close
            && *btrfs == o.btrfs
    }
}
impl Eq for StableModel {}
impl Default for StableModel {
    fn default() -> Self {
        StableModel::new()
    }
}
pub const DEFAULT_HISTORY_PAGES: usize = 16 * 1024;
impl StableModel {
    #[must_use]
    pub fn new() -> StableModel {
        StableModel {
            events: 0,
            next_node: 1,
            next_seq: 0,
            kinds: BTreeMap::from([(Inode::ROOT, Kind::Dir)]),
            current: Namespace::new(),
            base: Namespace::new(),
            names: Vec::new(),
            sizes: Vec::new(),
            committed: 0,
            files: BTreeMap::new(),
            saved: BTreeMap::new(),
            dead: false,
            history_pages: DEFAULT_HISTORY_PAGES,
            history: BTreeSet::new(),
            history_at: BTreeMap::new(),
            released_sizes: BTreeMap::new(),
            trail: Trail::new(),
            damage: BTreeMap::new(),
            next_damage: 0,
            dirty: BTreeSet::new(),
            data_dirty: BTreeSet::new(),
            alloc_on_close: BTreeSet::new(),
            btrfs: super::btrfs::History::default(),
        }
    }
    #[must_use]
    pub fn with_history(mut self, pages: usize) -> StableModel {
        self.history_pages = pages;
        self.trim_history();
        self
    }
    #[must_use]
    pub fn events(&self) -> u64 {
        self.events
    }
    #[must_use]
    pub fn trail(&self) -> u64 {
        self.trail.value()
    }
    #[must_use]
    pub fn is_dead(&self) -> bool {
        self.dead
    }
    #[must_use]
    pub fn pending(&self) -> Vec<PendingOp> {
        let mut out: Vec<PendingOp> = self
            .names
            .iter()
            .map(|n| PendingOp {
                seq: n.seq,
                op: n.op,
                path: n.path.clone(),
                to: n.to.clone(),
                size: None,
                deps: n.deps.clone(),
                dir_synced: n.dir_synced,
                committed: n.seq < self.committed,
                logged: n.logged,
            })
            .chain(self.sizes.iter().map(|s| PendingOp {
                seq: s.seq,
                op: s.op,
                path: s.path.clone(),
                to: None,
                size: Some(s.size),
                deps: Vec::new(),
                dir_synced: false,
                committed: s.journaled && s.seq < self.committed,
                logged: false,
            }))
            .collect();
        out.sort_by_key(|p| p.seq);
        out
    }
    pub fn clean_pages(&self, path: &str, range: Range<u64>) -> Result<Vec<u64>, RecordError> {
        let file = self.file_of(path)?.ok_or_else(|| RecordError::NotFound(path.into()))?;
        let st = &self.files[&file];
        let end = range.end.min(st.synced_size).min(st.size);
        if range.start >= end {
            return Ok(Vec::new());
        }
        Ok((range.start / PAGE..end.div_ceil(PAGE)).filter(|p| !st.pages.contains_key(p)).collect())
    }
    pub fn failed_contents(&self, path: &str) -> Result<ByteRuns, RecordError> {
        let Some(file) = self.file_of(path)? else { return Ok(Vec::new()) };
        let st = &self.files[&file];
        Ok(st
            .pages
            .iter()
            .filter(|(_, p)| p.failed)
            .flat_map(|(n, p)| {
                let limit = st.size.saturating_sub(n * PAGE).min(PAGE) as usize;
                p.synced
                    .runs(0, limit)
                    .into_iter()
                    .map(move |(start, b)| (n * PAGE + start as u64, b))
            })
            .collect())
    }
    pub fn previous_synced(&self, path: &str, page: u64) -> Result<Option<ByteRuns>, RecordError> {
        let file = self.file_of(path)?.ok_or_else(|| RecordError::NotFound(path.into()))?;
        let st = &self.files[&file];
        if st.pages.contains_key(&page) {
            return Ok(None);
        }
        let Some(delta) = st.previous.get(&page) else { return Ok(None) };
        let limit = st.synced_size.min(st.size).saturating_sub(page * PAGE).min(PAGE) as usize;
        Ok(Some(
            delta
                .runs(0, limit)
                .into_iter()
                .map(|(start, bytes)| (page * PAGE + start as u64, bytes))
                .collect(),
        ))
    }
    pub fn record(&mut self, ev: &FsEvent) -> Result<Recorded, RecordError> {
        if self.dead && !ev.at_rest() && !matches!(ev, FsEvent::Launch | FsEvent::Kill) {
            return Err(RecordError::Dead);
        }
        let before = self.damage_before(ev);
        let touched = self.touched_before(ev);
        let sizes_before = self.sizes.len();
        let changed = self.dispatch(ev)?;
        self.note_touched(ev, touched, sizes_before);
        self.events += 1;
        self.trail = self.trail.then(ev);
        let released = self.fold_and_release();
        self.btrfs_trim();
        let cleared = self.damage_after(ev, before);
        Ok(Recorded { changed, released, cleared })
    }
    fn dispatch(&mut self, ev: &FsEvent) -> Result<bool, RecordError> {
        match ev {
            FsEvent::Existing { path, entry } => self.existing(path, entry),
            FsEvent::Create { path } => self.create(path, Kind::File),
            FsEvent::Mkdir { path } => self.create(path, Kind::Dir),
            FsEvent::Link { from, to } => self.link(from, to),
            FsEvent::Unlink { path, saved } => self.unlink(path, saved),
            FsEvent::Rmdir { path } => self.rmdir(path),
            FsEvent::Rename { from, to, saved } => self.rename(from, to, saved.as_deref()),
            FsEvent::Write { path, offset, data, old } => self.write(path, *offset, data, old),
            FsEvent::Truncate { path, size, cut } => self.truncate(path, *size, cut),
            FsEvent::Fsync { path, dentry } => self.fsync(path, false, dentry.as_ref()),
            FsEvent::Fdatasync { path, dentry } => self.fsync(path, true, dentry.as_ref()),
            FsEvent::Fsyncdir { path } => self.fsyncdir(path),
            FsEvent::WritebackError { path } => self.writeback_error(path),
            FsEvent::Release { path } => self.release(path),
            FsEvent::Evict { path } => self.evict(path),
            FsEvent::Damage { path, offset, before, after } => {
                self.damage(path, *offset, before, after)
            }
            FsEvent::Unreadable { path, offset, len } => self.unreadable(path, *offset, *len),
            FsEvent::Misread { path, offset, seen, .. } => {
                self.unreadable(path, *offset, seen.len() as u64)
            }
            FsEvent::Meta { path, change } => self.meta(path, change),
            FsEvent::Misdirect { path, intended, kept, landed, data, .. } => {
                self.within(path, *intended..intended + kept.len() as u64)?;
                self.within(path, *landed..landed + data.len() as u64)?;
                Ok(false)
            }
            FsEvent::Lose { path, offset, before, .. } => {
                self.within(path, *offset..offset + before.len() as u64)?;
                Ok(!before.is_empty())
            }
            FsEvent::Kill => {
                self.dead = true;
                Ok(false)
            }
            FsEvent::Launch => {
                self.dead = false;
                Ok(false)
            }
        }
    }
    fn components(path: &str) -> Result<Vec<&str>, RecordError> {
        if path.is_empty() {
            return Ok(Vec::new());
        }
        let parts: Vec<&str> = path.split('/').collect();
        if parts.iter().any(|c| c.is_empty() || *c == "." || *c == "..") {
            return Err(RecordError::Invalid(format!("malformed path {path:?}")));
        }
        if parts[0] == ORPHANS || parts[0] == STAGING {
            return Err(RecordError::Invalid(format!("reserved path {path:?}")));
        }
        Ok(parts)
    }
    pub(crate) fn lookup(&self, ns: &Namespace, path: &str) -> Result<Option<Inode>, RecordError> {
        let mut node = Inode::ROOT;
        for c in Self::components(path)? {
            if self.kinds[&node] != Kind::Dir {
                return Err(RecordError::NotADirectory(path.into()));
            }
            match ns.get(node, c) {
                Some(n) => node = n,
                None => return Ok(None),
            }
        }
        Ok(Some(node))
    }
    fn parent(&self, path: &str) -> Result<(Inode, String), RecordError> {
        let parts = Self::components(path)?;
        let Some((name, dirs)) = parts.split_last() else {
            return Err(RecordError::Invalid("the root has no parent".into()));
        };
        let dir_path = dirs.join("/");
        let dir = self
            .lookup(&self.current, &dir_path)?
            .ok_or_else(|| RecordError::NotFound(dir_path.clone()))?;
        if self.kinds[&dir] != Kind::Dir {
            return Err(RecordError::NotADirectory(dir_path));
        }
        Ok((dir, (*name).to_string()))
    }
    #[must_use]
    pub fn used(&self) -> u64 {
        self.files.values().map(|st| st.size).sum()
    }
    #[must_use]
    pub fn size_of(&self, path: &str) -> Option<u64> {
        let file = self.file_of(path).ok()??;
        self.files.get(&file).map(|st| st.size)
    }
    #[must_use]
    pub fn file_id(&self, path: &str) -> Option<Inode> {
        match self.file_of(path) {
            Ok(Some(node)) => Some(node),
            _ => self.orphan_node(path),
        }
    }
    pub(crate) fn file_of(&self, path: &str) -> Result<Option<Inode>, RecordError> {
        if let Some(name) = path.strip_prefix(ORPHANS).and_then(|r| r.strip_prefix('/')) {
            let saved =
                self.saved.get(name).ok_or_else(|| RecordError::NotFound(path.to_string()))?;
            return Ok((!saved.released).then_some(saved.node));
        }
        let node =
            self.lookup(&self.current, path)?.ok_or_else(|| RecordError::NotFound(path.into()))?;
        if self.kinds[&node] != Kind::File {
            return Err(RecordError::IsADirectory(path.into()));
        }
        Ok(Some(node))
    }
    fn orphan_node(&self, path: &str) -> Option<Inode> {
        let name = path.strip_prefix(ORPHANS).and_then(|r| r.strip_prefix('/'))?;
        self.saved.get(name).map(|s| s.node)
    }
    fn new_node(&mut self, kind: Kind) -> Inode {
        let n = Inode(self.next_node);
        self.next_node += 1;
        self.kinds.insert(n, kind);
        if kind == Kind::File {
            self.files.insert(n, FileState::new(0));
        }
        n
    }
    fn save(&mut self, name: &str, node: Inode) -> Result<(), RecordError> {
        if name.is_empty() || name.contains('/') || self.saved.contains_key(name) {
            return Err(RecordError::Invalid(format!("saved name {name:?} is malformed or used")));
        }
        self.saved.insert(name.to_string(), Saved { node, released: false });
        Ok(())
    }
    fn existing(&mut self, path: &str, entry: &ExistingEntry) -> Result<bool, RecordError> {
        let (dir, name) = self.parent(path)?;
        let dir_path = path.rsplit_once('/').map_or("", |(d, _)| d);
        if self.lookup(&self.base, dir_path)? != Some(dir) {
            return Err(RecordError::Invalid(format!("the parent of {path:?} is not durable")));
        }
        if self.current.get(dir, &name).is_some() || self.base.get(dir, &name).is_some() {
            return Err(RecordError::Exists(path.into()));
        }
        let node = match entry {
            ExistingEntry::Dir => self.new_node(Kind::Dir),
            ExistingEntry::File { size } => {
                let n = self.new_node(Kind::File);
                self.files.insert(n, FileState::new(*size));
                n
            }
            ExistingEntry::Link { of } => {
                let n = self
                    .lookup(&self.current, of)?
                    .ok_or_else(|| RecordError::NotFound(of.clone()))?;
                if self.kinds[&n] != Kind::File {
                    return Err(RecordError::IsADirectory(of.clone()));
                }
                if self.lookup(&self.base, of)? != Some(n) {
                    return Err(RecordError::Invalid(format!("{of:?} is not durable")));
                }
                n
            }
        };
        let change = [(dir, name, Some(node))];
        self.base.apply(&change, &self.kinds);
        self.current.apply(&change, &self.kinds);
        Ok(true)
    }
    fn create(&mut self, path: &str, kind: Kind) -> Result<bool, RecordError> {
        let (dir, name) = self.parent(path)?;
        if self.current.get(dir, &name).is_some() {
            return Err(RecordError::Exists(path.into()));
        }
        let node = self.new_node(kind);
        let op = if kind == Kind::Dir { FsOpKind::Mkdir } else { FsOpKind::Create };
        self.push_name(op, path, None, vec![(dir, name, Some(node))], node, dir, Vec::new());
        Ok(true)
    }
    fn link(&mut self, from: &str, to: &str) -> Result<bool, RecordError> {
        let node =
            self.lookup(&self.current, from)?.ok_or_else(|| RecordError::NotFound(from.into()))?;
        if self.kinds[&node] != Kind::File {
            return Err(RecordError::IsADirectory(from.into()));
        }
        let (dir, name) = self.parent(to)?;
        if self.current.get(dir, &name).is_some() {
            return Err(RecordError::Exists(to.into()));
        }
        let extra = self.creation_of(node).into_iter().collect();
        self.push_name(
            FsOpKind::Link,
            from,
            Some(to),
            vec![(dir, name, Some(node))],
            node,
            dir,
            extra,
        );
        Ok(true)
    }
    fn unlink(&mut self, path: &str, saved: &str) -> Result<bool, RecordError> {
        let (dir, name) = self.parent(path)?;
        let node =
            self.current.get(dir, &name).ok_or_else(|| RecordError::NotFound(path.into()))?;
        if self.kinds[&node] != Kind::File {
            return Err(RecordError::IsADirectory(path.into()));
        }
        self.save(saved, node)?;
        self.push_name(
            FsOpKind::Unlink,
            path,
            None,
            vec![(dir, name, None)],
            node,
            dir,
            Vec::new(),
        );
        Ok(true)
    }
    fn rmdir(&mut self, path: &str) -> Result<bool, RecordError> {
        let (dir, name) = self.parent(path)?;
        let node =
            self.current.get(dir, &name).ok_or_else(|| RecordError::NotFound(path.into()))?;
        if self.kinds[&node] != Kind::Dir {
            return Err(RecordError::NotADirectory(path.into()));
        }
        if self.current.dirs.get(&node).is_some_and(|d| !d.is_empty()) {
            return Err(RecordError::NotEmpty(path.into()));
        }
        let extra = self.ops_inside(node);
        self.push_name(FsOpKind::Rmdir, path, None, vec![(dir, name, None)], node, dir, extra);
        Ok(true)
    }
    fn rename(&mut self, from: &str, to: &str, saved: Option<&str>) -> Result<bool, RecordError> {
        let (fdir, fname) = self.parent(from)?;
        let node =
            self.current.get(fdir, &fname).ok_or_else(|| RecordError::NotFound(from.into()))?;
        let (tdir, tname) = self.parent(to)?;
        let victim = self.current.get(tdir, &tname);
        if victim == Some(node) {
            return Ok(false);
        }
        let is_dir = self.kinds[&node] == Kind::Dir;
        if is_dir && to.starts_with(&format!("{from}/")) {
            return Err(RecordError::Invalid(format!("cannot move {from:?} into itself")));
        }
        let mut extra = Vec::new();
        match victim {
            Some(v) if self.kinds[&v] == Kind::Dir => {
                if !is_dir {
                    return Err(RecordError::IsADirectory(to.into()));
                }
                if self.current.dirs.get(&v).is_some_and(|d| !d.is_empty()) {
                    return Err(RecordError::NotEmpty(to.into()));
                }
                if saved.is_some() {
                    return Err(RecordError::Invalid("a replaced directory is not saved".into()));
                }
                extra.extend(self.ops_inside(v));
            }
            Some(v) => {
                if is_dir {
                    return Err(RecordError::NotADirectory(to.into()));
                }
                let name = saved.ok_or_else(|| {
                    RecordError::Invalid(format!("the file replaced at {to:?} was not saved"))
                })?;
                self.save(name, v)?;
            }
            None => {
                if saved.is_some() {
                    return Err(RecordError::Invalid(format!("nothing to save at {to:?}")));
                }
            }
        }
        if is_dir {
            extra.extend(
                self.names
                    .iter()
                    .filter(|o| o.op == FsOpKind::Rename && self.kinds[&o.node] == Kind::Dir)
                    .map(|o| o.seq),
            );
        }
        if !is_dir && victim.is_some() {
            self.allocate_delayed(node, from);
        }
        let changes = vec![(fdir, fname, None), (tdir, tname, Some(node))];
        self.push_name(FsOpKind::Rename, from, Some(to), changes, node, tdir, extra);
        if let Some(v) = victim {
            self.btrfs_replaced(v, tdir);
        }
        Ok(true)
    }
    pub(super) fn creation_of(&self, node: Inode) -> Option<u64> {
        self.names
            .iter()
            .rev()
            .find(|o| o.node == node && matches!(o.op, FsOpKind::Create | FsOpKind::Mkdir))
            .map(|o| o.seq)
    }
    fn ops_inside(&self, dir: Inode) -> Vec<u64> {
        self.names.iter().filter(|o| o.changes.iter().any(|c| c.0 == dir)).map(|o| o.seq).collect()
    }
    #[allow(clippy::too_many_arguments)]
    fn push_name(
        &mut self,
        op: FsOpKind,
        path: &str,
        to: Option<&str>,
        changes: Vec<Change>,
        node: Inode,
        home: Inode,
        mut deps: Vec<u64>,
    ) {
        for (dir, name, new) in &changes {
            if let Some(prev) = self
                .names
                .iter()
                .rev()
                .find(|o| o.changes.iter().any(|c| c.0 == *dir && c.1 == *name))
            {
                deps.push(prev.seq);
            }
            if new.is_some() {
                deps.extend(self.creation_of(*dir));
            }
        }
        deps.sort_unstable();
        deps.dedup();
        let seq = self.next_seq;
        self.btrfs_name(&super::btrfs::NameEvent { seq, op, node, changes: &changes });
        self.next_seq += 1;
        self.btrfs_advanced();
        self.current.apply(&changes, &self.kinds);
        self.names.push(NameOp {
            seq,
            op,
            path: path.to_string(),
            to: to.map(str::to_string),
            changes,
            node,
            home,
            deps,
            dir_synced: false,
            logged: false,
        });
    }
    fn push_size(&mut self, op: FsOpKind, path: &str, file: Inode, size: u64, shrinks: bool) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.btrfs_advanced();
        let journaled = op != FsOpKind::Write;
        let (path, event) = (path.to_string(), self.events);
        self.sizes.push(SizeOp { seq, op, path, file, size, event, journaled, shrinks });
    }
    fn push_write_sizes(&mut self, path: &str, file: Inode, before: u64, end: u64) {
        for size in writeback_sizes(before, end, PAGE) {
            self.push_size(FsOpKind::Write, path, file, size, false);
        }
    }
    fn allocate_delayed(&mut self, file: Inode, path: &str) {
        let pending = self.size_to_write_back(file);
        let size =
            self.files.get(&file).map(|f| f.size).or(self.released_sizes.get(&file).copied());
        if let (true, Some(size)) = (pending, size) {
            let (seq, event) = (self.next_seq, self.events);
            self.next_seq += 1;
            self.btrfs_advanced();
            let (op, path) = (FsOpKind::Write, path.to_string());
            let s = SizeOp { seq, op, path, file, size, event, journaled: true, shrinks: false };
            self.sizes.push(s);
        }
    }
    fn release(&mut self, path: &str) -> Result<bool, RecordError> {
        let Some(file) = self.file_id(path) else { return Ok(false) };
        if !self.alloc_on_close.remove(&file) {
            return Ok(false);
        }
        self.allocate_delayed(file, path);
        Ok(true)
    }
    fn write(
        &mut self,
        path: &str,
        offset: u64,
        data: &[u8],
        old: &[u8],
    ) -> Result<bool, RecordError> {
        let len = data.len() as u64;
        let written = (self.next_seq, self.events);
        let file = self.file_of(path)?;
        if data.is_empty() {
            return Ok(false);
        }
        let Some(file) = file else {
            if let Some(node) = self.orphan_node(path) {
                self.btrfs_write(node);
            }
            return self.released_resize(FsOpKind::Write, path, |s| s.max(offset + len));
        };
        let st = self.files.get_mut(&file).ok_or_else(|| RecordError::NotFound(path.into()))?;
        let before = st.size;
        let expect = len.min(before.saturating_sub(offset));
        if old.len() as u64 != expect {
            return Err(RecordError::Invalid(format!(
                "write at {offset} of {len} bytes to a file of {before} needs {expect} old bytes, \
                 got {}",
                old.len()
            )));
        }
        let synced = |b: u64| if b < before { old[(b - offset) as usize] } else { 0 };
        st.touch(written, offset, synced, len, |_, _| true);
        let end = offset + len;
        if end > before {
            st.size = end;
        }
        self.btrfs_write(file);
        if end > before {
            self.push_write_sizes(path, file, before, end);
        }
        Ok(true)
    }
    fn released_resize(
        &mut self,
        op: FsOpKind,
        path: &str,
        size: impl FnOnce(u64) -> u64,
    ) -> Result<bool, RecordError> {
        let node = self.orphan_node(path).ok_or_else(|| RecordError::NotFound(path.into()))?;
        let Some(&before) = self.released_sizes.get(&node) else { return Ok(false) };
        let after = size(before);
        if after == before {
            return Ok(false);
        }
        self.released_sizes.insert(node, after);
        if op == FsOpKind::Write {
            self.push_write_sizes(path, node, before, after);
            return Ok(true);
        }
        if after == 0 {
            self.alloc_on_close.insert(node);
        }
        self.push_size(op, path, node, after, after < before);
        Ok(true)
    }
    fn truncate(&mut self, path: &str, size: u64, cut: &[u8]) -> Result<bool, RecordError> {
        let written = (self.next_seq, self.events);
        let Some(file) = self.file_of(path)? else {
            if let Some(node) = self.orphan_node(path) {
                let meta = self.released_sizes.get(&node).is_some_and(|b| *b != size);
                self.btrfs_truncate(node, meta);
            }
            return self.released_resize(FsOpKind::Truncate, path, |_| size);
        };
        let st = self.files.get_mut(&file).ok_or_else(|| RecordError::NotFound(path.into()))?;
        let before = st.size;
        if cut.len() as u64 != before.saturating_sub(size) {
            return Err(RecordError::Invalid(format!(
                "truncate from {before} to {size} needs {} cut bytes, got {}",
                before.saturating_sub(size),
                cut.len()
            )));
        }
        if size == before {
            self.btrfs_truncate(file, false);
            return Ok(false);
        }
        if size < before {
            let synced_size = st.synced_size;
            let only = |st: &FileState, p: u64| st.pages.contains_key(&p) || p * PAGE < synced_size;
            st.touch(written, size, |b| cut[(b - size) as usize], before - size, only);
        }
        st.size = size;
        if size == 0 {
            self.alloc_on_close.insert(file);
        }
        self.btrfs_truncate(file, true);
        self.push_size(FsOpKind::Truncate, path, file, size, size < before);
        Ok(true)
    }
    fn fsync(
        &mut self,
        path: &str,
        datasync: bool,
        dentry: Option<&super::Dentry>,
    ) -> Result<bool, RecordError> {
        if !path.starts_with(ORPHANS)
            && let Some(node) = self.lookup(&self.current, path)?
            && self.kinds[&node] == Kind::Dir
        {
            return self.fsyncdir(path);
        }
        let (file, released) = match self.file_of(path)? {
            Some(f) => (f, false),
            None => {
                (self.orphan_node(path).ok_or_else(|| RecordError::NotFound(path.into()))?, true)
            }
        };
        let mut changed = self.commits(file, datasync) && self.commit();
        let gone_in = match dentry.filter(|d| d.gone) {
            Some(d) => {
                let up = d.path.rsplit_once('/').map_or("", |(u, _)| u);
                let dir = self.lookup(&self.current, up).ok().flatten();
                Some(dir.filter(|n| self.kinds.get(n) == Some(&Kind::Dir)).unwrap_or(Inode::ROOT))
            }
            None => None,
        };
        self.btrfs_sync(file, false, gone_in);
        let n = self.sizes.len();
        self.sizes.retain(|s| s.file != file);
        changed |= self.sizes.len() != n;
        if released {
            return Ok(changed);
        }
        let stamp = self.events;
        let st = self.files.get_mut(&file).ok_or_else(|| RecordError::NotFound(path.into()))?;
        let old_synced_size = st.synced_size;
        if st.synced_size != st.size {
            st.synced_size = st.size;
            changed = true;
        }
        for (p, page) in st.pages.iter_mut().filter(|(_, p)| p.failed) {
            let from = st.synced_size.saturating_sub(p * PAGE).min(PAGE) as usize;
            page.zero_disk_from(from);
        }
        let synced: Vec<u64> =
            st.pages.iter().filter(|(_, p)| !p.failed).map(|(i, _)| *i).collect();
        changed |= !synced.is_empty();
        let (mut versioned, mut unversioned) = (Vec::new(), Vec::new());
        for p in synced {
            if let Some(page) = st.pages.remove(&p) {
                if p * PAGE < old_synced_size {
                    st.previous.insert(p, page.synced);
                    versioned.push(p);
                } else if st.previous.remove(&p).is_some() {
                    unversioned.push(p);
                }
            }
        }
        for p in unversioned {
            if let Some(old) = self.history_at.remove(&(file, p)) {
                self.history.remove(&(old, file, p));
            }
        }
        if self.history_pages > 0 {
            for p in versioned {
                if let Some(old) = self.history_at.insert((file, p), stamp) {
                    self.history.remove(&(old, file, p));
                }
                self.history.insert((stamp, file, p));
            }
        } else if let Some(st) = self.files.get_mut(&file) {
            st.previous.clear();
        }
        self.trim_history();
        Ok(changed)
    }
    fn trim_history(&mut self) {
        while self.history.len() > self.history_pages {
            let Some((_, file, p)) = self.history.pop_first() else { break };
            self.history_at.remove(&(file, p));
            if let Some(st) = self.files.get_mut(&file) {
                st.previous.remove(&p);
            }
        }
    }
    fn fsyncdir(&mut self, path: &str) -> Result<bool, RecordError> {
        let dir =
            self.lookup(&self.current, path)?.ok_or_else(|| RecordError::NotFound(path.into()))?;
        if self.kinds[&dir] != Kind::Dir {
            return Err(RecordError::NotADirectory(path.into()));
        }
        let mut changed = self.commits(dir, false) && self.commit();
        let moved_in = |f: Inode| {
            self.names.iter().any(|o| {
                o.node == f
                    && o.op == FsOpKind::Rename
                    && o.changes.iter().any(|c| c.2 == Some(f) && c.0 == dir)
                    && o.changes.iter().any(|c| c.2.is_none() && c.0 != dir)
            })
        };
        let as_is: BTreeSet<Inode> = self
            .btrfs_dir_files(dir)
            .into_iter()
            .map(|(f, _, _)| f)
            .filter(|f| moved_in(*f))
            .collect();
        changed |= self.log(|o| {
            (o.node == dir || o.changes.iter().any(|c| c.0 == dir))
                && !(as_is.contains(&o.node) && o.changes.iter().any(|c| c.0 == dir))
        });
        self.btrfs_sync(dir, true, None);
        let mut work: Vec<u64> =
            self.names.iter().filter(|o| o.home == dir && !o.dir_synced).map(|o| o.seq).collect();
        while let Some(seq) = work.pop() {
            let Ok(i) = self.names.binary_search_by_key(&seq, |o| o.seq) else { continue };
            if self.names[i].dir_synced {
                continue;
            }
            self.names[i].dir_synced = true;
            changed = true;
            work.extend(self.names[i].deps.iter().copied());
        }
        Ok(changed)
    }
    fn log(&mut self, which: impl Fn(&NameOp) -> bool) -> bool {
        let mut work: Vec<u64> =
            self.names.iter().filter(|o| !o.logged && which(o)).map(|o| o.seq).collect();
        let mut changed = false;
        while let Some(seq) = work.pop() {
            let Ok(i) = self.names.binary_search_by_key(&seq, |o| o.seq) else { continue };
            if self.names[i].logged {
                continue;
            }
            self.names[i].logged = true;
            changed = true;
            work.extend(self.names[i].deps.iter().copied());
        }
        changed
    }
    fn writeback_error(&mut self, path: &str) -> Result<bool, RecordError> {
        let Some(file) = self.file_of(path)? else { return Ok(false) };
        let st = self.files.get_mut(&file).ok_or_else(|| RecordError::NotFound(path.into()))?;
        let mut changed = false;
        for page in st.pages.values_mut().filter(|p| !p.failed) {
            page.fail();
            changed = true;
        }
        Ok(changed)
    }
    fn evict(&mut self, path: &str) -> Result<bool, RecordError> {
        let Some(file) = self.file_of(path)? else { return Ok(false) };
        let st = self.files.get_mut(&file).ok_or_else(|| RecordError::NotFound(path.into()))?;
        let before = st.pages.len();
        st.pages.retain(|_, p| !p.failed);
        Ok(st.pages.len() != before)
    }
    fn damage(
        &mut self,
        path: &str,
        offset: u64,
        before: &[u8],
        after: &[u8],
    ) -> Result<bool, RecordError> {
        if before.len() != after.len() {
            return Err(RecordError::Invalid("damage before and after differ in length".into()));
        }
        if before.is_empty() {
            return Ok(false);
        }
        let end = offset + before.len() as u64;
        let file = self.at_rest(path, offset..end)?;
        let st = self.files.get_mut(&file).ok_or_else(|| RecordError::NotFound(path.into()))?;
        for b in offset..end {
            if let Some(prev) = st.previous.get_mut(&(b / PAGE)) {
                prev.set_if_absent((b % PAGE) as usize, before[(b - offset) as usize]);
            }
        }
        Ok(true)
    }
    fn unreadable(&mut self, path: &str, offset: u64, len: u64) -> Result<bool, RecordError> {
        if len > 0 {
            self.at_rest(path, offset..offset + len)?;
        }
        Ok(false)
    }
    pub(crate) fn wholly_at_rest(&self, path: &str) -> Result<Inode, RecordError> {
        let file = self.file_of(path)?.ok_or_else(|| RecordError::NotFound(path.into()))?;
        let st = &self.files[&file];
        let pending = self
            .names
            .iter()
            .any(|o| o.node == file || o.changes.iter().any(|(_, _, n)| *n == Some(file)))
            || self.sizes.iter().any(|s| s.file == file)
            || self.saved.values().any(|s| !s.released && s.node == file);
        if pending || !st.pages.is_empty() || st.synced_size != st.size {
            return Err(RecordError::Invalid(format!(
                "{path:?} is not wholly at rest: its metadata may not be damaged"
            )));
        }
        Ok(file)
    }
    #[must_use]
    pub fn is_wholly_at_rest(&self, path: &str) -> bool {
        self.wholly_at_rest(path).is_ok()
    }
    #[must_use]
    pub fn names_of(&self, path: &str) -> Vec<String> {
        let Ok(Some(file)) = self.file_of(path) else { return Vec::new() };
        self.current.paths().into_iter().filter(|(_, n)| *n == file).map(|(p, _)| p).collect()
    }
    fn meta(&mut self, path: &str, change: &MetaChange) -> Result<bool, RecordError> {
        let file = self.wholly_at_rest(path)?;
        match change {
            MetaChange::Vanish => {
                for ns in [&mut self.current, &mut self.base] {
                    for entries in ns.dirs.values_mut() {
                        entries.retain(|_, n| *n != file);
                    }
                }
                self.files.remove(&file);
                self.history.retain(|(_, f, _)| *f != file);
                self.history_at.retain(|(f, _), _| *f != file);
                self.dirty.remove(&file);
                self.data_dirty.remove(&file);
                Ok(true)
            }
            MetaChange::Unopenable => Ok(false),
            MetaChange::Resize { size } => {
                let st =
                    self.files.get_mut(&file).ok_or_else(|| RecordError::NotFound(path.into()))?;
                st.size = *size;
                st.synced_size = *size;
                st.previous.retain(|p, _| p * PAGE < *size);
                Ok(true)
            }
        }
    }
    fn within(&self, path: &str, range: Range<u64>) -> Result<Inode, RecordError> {
        let file = self.file_of(path)?.ok_or_else(|| RecordError::NotFound(path.into()))?;
        if range.end > self.files[&file].size {
            return Err(RecordError::Invalid(format!(
                "{}..{} of {path:?} lies past its end",
                range.start, range.end
            )));
        }
        Ok(file)
    }
    pub(crate) fn at_rest(&self, path: &str, range: Range<u64>) -> Result<Inode, RecordError> {
        let clean = self.clean_pages(path, range.clone())?;
        let file = self.file_of(path)?.ok_or_else(|| RecordError::NotFound(path.into()))?;
        let st = &self.files[&file];
        let pages = range.start / PAGE..range.end.div_ceil(PAGE);
        if range.end > st.synced_size.min(st.size) || clean.len() as u64 != pages.end - pages.start
        {
            return Err(RecordError::Invalid(format!(
                "damage at {}..{} of {path:?} touches bytes not synced or pages with unsynced \
                 changes",
                range.start, range.end
            )));
        }
        Ok(file)
    }
    fn fold_and_release(&mut self) -> Vec<String> {
        let n = self.names.iter().take_while(|o| o.dir_synced && o.logged).count();
        if n == 0 {
            return Vec::new();
        }
        let folded: Vec<NameOp> = self.names.drain(..n).collect();
        for op in folded {
            self.base.apply(&op.changes, &self.kinds);
            self.btrfs_fold((op.op == FsOpKind::Mkdir).then_some(op.node), op.seq);
        }
        let mut live = self.base.referenced();
        live.extend(self.names.iter().flat_map(|o| o.changes.iter().filter_map(|c| c.2)));
        let mut released = Vec::new();
        for (name, saved) in &mut self.saved {
            if !saved.released && !live.contains(&saved.node) {
                saved.released = true;
                released.push(name.clone());
            }
        }
        let gone: Vec<Inode> = self.files.keys().filter(|f| !live.contains(f)).copied().collect();
        for f in gone {
            if let Some(st) = self.files.remove(&f) {
                self.released_sizes.insert(f, st.size);
            }
            let keys: Vec<(u64, Inode, u64)> =
                self.history.iter().filter(|h| h.1 == f).copied().collect();
            for k in keys {
                self.history.remove(&k);
                self.history_at.remove(&(k.1, k.2));
            }
        }
        released
    }
}
pub(crate) fn writeback_sizes(before: u64, end: u64, page: u64) -> Vec<u64> {
    if end <= before {
        return Vec::new();
    }
    (before / page..=(end - 1) / page).map(|p| ((p + 1) * page).min(end)).collect()
}
