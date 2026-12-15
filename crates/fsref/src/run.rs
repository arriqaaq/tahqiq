use crate::Geometry;
use crate::op::{File, Ino, Op, check_path, is_within, parent};
use std::collections::{BTreeMap, BTreeSet};
pub(crate) const MAX_SIZE: u64 = 1 << 24;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    Dir,
    File,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Node {
    pub(crate) kind: Kind,
    pub(crate) ino: Ino,
}
const ROOT: Node = Node { kind: Kind::Dir, ino: Ino::ROOT };
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Tree {
    pub(crate) entries: BTreeMap<String, Node>,
}
impl Tree {
    pub(crate) fn get(&self, path: &str) -> Option<Node> {
        if path.is_empty() { Some(ROOT) } else { self.entries.get(path).copied() }
    }
    fn has_children(&self, path: &str) -> bool {
        self.entries.keys().any(|k| k != path && is_within(k, path))
    }
    pub(crate) fn entry_path(&self, dir: Ino, name: &str) -> Option<String> {
        let at = if dir == Ino::ROOT {
            String::new()
        } else {
            let d = Node { kind: Kind::Dir, ino: dir };
            self.entries.iter().find(|(_, n)| **n == d)?.0.clone()
        };
        Some(if at.is_empty() { name.to_string() } else { format!("{at}/{name}") })
    }
    pub(crate) fn move_subtree(&mut self, from: &str, to: &str) {
        let moved: Vec<(String, Node)> = self
            .entries
            .iter()
            .filter(|(k, _)| is_within(k, from))
            .map(|(k, n)| (k.clone(), *n))
            .collect();
        for (k, n) in moved {
            self.entries.remove(&k);
            self.entries.insert(format!("{to}{}", &k[from.len()..]), n);
        }
    }
    pub(crate) fn shape(&self) -> (BTreeSet<String>, BTreeMap<Ino, BTreeSet<String>>) {
        let mut dirs = BTreeSet::new();
        let mut files: BTreeMap<Ino, BTreeSet<String>> = BTreeMap::new();
        for (path, node) in &self.entries {
            match node.kind {
                Kind::Dir => {
                    dirs.insert(path.clone());
                }
                Kind::File => {
                    files.entry(node.ino).or_default().insert(path.clone());
                }
            }
        }
        (dirs, files)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    Add {
        path: String,
        parent: Ino,
        node: Node,
    },
    Remove {
        path: String,
        parent: Ino,
        node: Node,
    },
    Link {
        from: String,
        from_parent: Ino,
        to: String,
        to_parent: Ino,
        ino: Ino,
    },
    Rename {
        from: String,
        from_parent: Ino,
        to: String,
        to_parent: Ino,
        node: Node,
        replaced: Option<Node>,
    },
}
impl Change {
    pub(crate) fn dirs(&self) -> Vec<Ino> {
        match self {
            Change::Add { parent, .. } | Change::Remove { parent, .. } => vec![*parent],
            Change::Link { to_parent, .. } => vec![*to_parent],
            Change::Rename { from_parent, to_parent, .. } => {
                vec![*from_parent, *to_parent]
            }
        }
    }
    pub(crate) fn ino(&self) -> Ino {
        match self {
            Change::Add { node, .. }
            | Change::Remove { node, .. }
            | Change::Rename { node, .. } => node.ino,
            Change::Link { ino, .. } => *ino,
        }
    }
    pub(crate) fn entries(&self) -> Vec<(Ino, &str)> {
        match self {
            Change::Add { path, parent, .. } | Change::Remove { path, parent, .. } => {
                vec![(*parent, name(path))]
            }
            Change::Link { to, to_parent, .. } => vec![(*to_parent, name(to))],
            Change::Rename { from, from_parent, to, to_parent, .. } => {
                vec![(*from_parent, name(from)), (*to_parent, name(to))]
            }
        }
    }
    pub(crate) fn emptied(&self) -> Option<Ino> {
        match self {
            Change::Remove { node, .. } if node.kind == Kind::Dir => Some(node.ino),
            Change::Rename { replaced: Some(r), .. } if r.kind == Kind::Dir => Some(r.ino),
            _ => None,
        }
    }
    pub(crate) fn paths(&self) -> Vec<&str> {
        match self {
            Change::Add { path, .. } | Change::Remove { path, .. } => vec![path],
            Change::Link { to, .. } => vec![to],
            Change::Rename { from, to, .. } => vec![from, to],
        }
    }
    pub(crate) fn apply(&self, tree: &mut Tree) -> bool {
        match self {
            Change::Add { path, parent, node } => {
                let Some(path) = tree.entry_path(*parent, name(path)) else { return false };
                if tree.get(&path).is_some() {
                    return false;
                }
                tree.entries.insert(path, *node);
            }
            Change::Remove { path, parent, node } => {
                let Some(path) = tree.entry_path(*parent, name(path)) else { return false };
                if tree.get(&path) != Some(*node)
                    || (node.kind == Kind::Dir && tree.has_children(&path))
                {
                    return false;
                }
                tree.entries.remove(&path);
            }
            Change::Link { to, to_parent, ino, .. } => {
                let file = Node { kind: Kind::File, ino: *ino };
                let Some(to) = tree.entry_path(*to_parent, name(to)) else { return false };
                if !tree.entries.values().any(|n| *n == file) || tree.get(&to).is_some() {
                    return false;
                }
                tree.entries.insert(to, file);
            }
            Change::Rename { from, from_parent, to, to_parent, node, replaced } => {
                if planted!(RenameWithoutCreate) && tree.get(from).is_none() {
                    tree.entries.insert(to.clone(), *node);
                    return true;
                }
                let (Some(from), Some(to)) = (
                    tree.entry_path(*from_parent, name(from)),
                    tree.entry_path(*to_parent, name(to)),
                ) else {
                    return false;
                };
                if tree.get(&from) != Some(*node) || is_within(&to, &from) {
                    return false;
                }
                let (from, to) = (from.as_str(), to.as_str());
                match tree.get(to) {
                    None => {}
                    Some(there) if Some(there) == *replaced => {
                        if there.kind == Kind::Dir && tree.has_children(to) {
                            return false;
                        }
                        tree.entries.remove(to);
                    }
                    Some(_) => return false,
                }
                tree.move_subtree(from, to);
            }
        }
        true
    }
}
pub(crate) fn name(p: &str) -> &str {
    p.rsplit_once('/').map_or(p, |(_, n)| n)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SizeChange {
    pub(crate) at: usize,
    pub(crate) size: u64,
    pub(crate) by_write: bool,
    pub(crate) shrinks: bool,
    pub(crate) allocated: bool,
}
impl SizeChange {
    pub(crate) fn position(&self) -> usize {
        if self.allocated { 2 * self.at } else { change_position(self.at) }
    }
}
pub(crate) fn change_position(at: usize) -> usize {
    2 * at + 1
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Version {
    pub(crate) at: usize,
    pub(crate) bytes: Vec<u8>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PageHistory {
    pub(crate) disk: Vec<Version>,
    pub(crate) since: Vec<Version>,
}
impl PageHistory {
    pub(crate) fn dirty(&self) -> bool {
        !self.since.is_empty()
    }
    pub(crate) fn versions(&self, floor: Option<usize>) -> impl Iterator<Item = &[u8]> {
        let from = floor
            .and_then(|t| self.since.iter().rposition(|v| v.at <= t))
            .filter(|_| !planted!(Ext4ShrinkKeepsStaleBytes));
        let disk = if from.is_some() { &self.disk[..0] } else { &self.disk[..] };
        let since = &self.since[from.unwrap_or(0)..];
        let all: Vec<&[u8]> = if planted!(TwoVersionsPerPage) {
            let last = self.since.last().or(self.disk.last());
            self.disk.iter().take(1).chain(last).map(|v| v.bytes.as_slice()).collect()
        } else {
            disk.iter().chain(since).map(|v| v.bytes.as_slice()).collect()
        };
        all.into_iter()
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Data {
    pub(crate) cache: Vec<u8>,
    pub(crate) disk: Vec<u8>,
    pub(crate) pages: BTreeMap<u64, PageHistory>,
    pub(crate) synced_size: u64,
    pub(crate) last_sync: usize,
    pub(crate) sizes: Vec<SizeChange>,
    pub(crate) grew: bool,
    pub(crate) alloc_on_close: bool,
}
impl Data {
    pub(crate) fn cache_byte(&self, i: u64) -> u8 {
        byte(&self.cache, i)
    }
    pub(crate) fn disk_byte(&self, i: u64) -> u8 {
        byte(&self.disk, i)
    }
    fn cache_page(&self, p: u64, page: u64) -> Vec<u8> {
        (p * page..(p + 1) * page).map(|i| self.cache_byte(i)).collect()
    }
    fn changed(&mut self, from: u64, to: u64, page: u64, at: usize) {
        if from >= to {
            return;
        }
        for p in from / page..=(to - 1) / page {
            let bytes = self.cache_page(p, page);
            let disk = (p * page..(p + 1) * page).map(|i| self.disk_byte(i)).collect();
            let last_sync = self.last_sync;
            let h = self.pages.entry(p).or_insert_with(|| PageHistory {
                disk: vec![Version { at: last_sync, bytes: disk }],
                since: Vec::new(),
            });
            h.since.push(Version { at, bytes });
        }
    }
    pub(crate) fn is_changed(&self, p: u64) -> bool {
        self.pages.contains_key(&p)
    }
}
fn byte(v: &[u8], i: u64) -> u8 {
    usize::try_from(i).ok().and_then(|i| v.get(i)).copied().unwrap_or(0)
}
#[derive(Debug, Clone)]
pub(crate) struct Inode {
    pub(crate) kind: Kind,
    pub(crate) data: Data,
}
#[derive(Debug, Clone)]
pub(crate) struct Run {
    pub(crate) geometry: Geometry,
    pub(crate) tree: Tree,
    pub(crate) inodes: Vec<Inode>,
    pub(crate) changes: Vec<(usize, Change)>,
    pub(crate) commits: Vec<usize>,
    pub(crate) dirty: BTreeSet<Ino>,
    pub(crate) data_dirty: BTreeSet<Ino>,
    pub(crate) dir_syncs: Vec<(usize, Ino)>,
    pub(crate) file_syncs: Vec<(usize, Ino)>,
    pub(crate) data_changes: Vec<(usize, Ino, bool)>,
    pub(crate) syncs: Vec<SyncShape>,
    pub(crate) above: Vec<BTreeSet<Ino>>,
    pub(crate) len: usize,
}
#[derive(Debug, Clone)]
pub(crate) struct SyncShape {
    pub(crate) at: usize,
    pub(crate) ino: Ino,
    pub(crate) dir: bool,
    pub(crate) above: BTreeSet<Ino>,
    pub(crate) below: Vec<(Ino, Ino)>,
}
impl Run {
    pub(crate) fn new(geometry: Geometry) -> Run {
        Run {
            geometry,
            tree: Tree::default(),
            inodes: vec![Inode { kind: Kind::Dir, data: Data::default() }],
            changes: Vec::new(),
            commits: Vec::new(),
            dirty: BTreeSet::new(),
            data_dirty: BTreeSet::new(),
            dir_syncs: Vec::new(),
            file_syncs: Vec::new(),
            data_changes: Vec::new(),
            syncs: Vec::new(),
            above: Vec::new(),
            len: 0,
        }
    }
    fn resolve(&self, f: &File, want: Kind) -> Result<Ino, String> {
        let node = match f {
            File::Path(p) => self.tree.get(p).ok_or_else(|| format!("{p:?} does not exist"))?,
            File::Ino(ino) => {
                let i = usize::try_from(ino.0).ok().filter(|i| *i < self.inodes.len());
                let i = i.ok_or_else(|| format!("inode {} was never allocated", ino.0))?;
                Node { kind: self.inodes[i].kind, ino: *ino }
            }
        };
        if node.kind != want {
            let what = if want == Kind::Dir { "a directory" } else { "a regular file" };
            return Err(format!("{f:?} is not {what}"));
        }
        Ok(node.ino)
    }
    fn data_mut(&mut self, ino: Ino) -> &mut Data {
        &mut self.inodes[ino_index(ino)].data
    }
    fn free_name(&self, path: &str) -> Result<Ino, String> {
        check_path(path)?;
        if self.tree.get(path).is_some() {
            return Err(format!("{path:?} exists"));
        }
        match self.tree.get(parent(path)) {
            Some(Node { kind: Kind::Dir, ino }) => Ok(ino),
            _ => Err(format!("the parent of {path:?} is not a directory")),
        }
    }
    fn name(&self, path: &str) -> Result<(Node, Ino), String> {
        check_path(path)?;
        let node = self.tree.get(path).ok_or_else(|| format!("{path:?} does not exist"))?;
        let parent = self.tree.get(parent(path)).map_or(Ino::ROOT, |n| n.ino);
        Ok((node, parent))
    }
    fn record(&mut self, change: Change) {
        let mut above = BTreeSet::new();
        for p in change.paths() {
            let mut d = parent(p);
            while !d.is_empty() {
                above.extend(self.tree.get(d).map(|n| n.ino));
                d = parent(d);
            }
        }
        self.above.push(above);
        let applied = change.apply(&mut self.tree);
        debug_assert!(applied, "a validated change applies");
        match &change {
            Change::Add { parent, node, .. } => {
                self.dirty.extend([*parent, node.ino]);
                self.data_dirty.insert(node.ino);
            }
            Change::Remove { parent, node, .. } => self.dirty.extend([*parent, node.ino]),
            Change::Link { to_parent, ino, .. } => self.dirty.extend([*to_parent, *ino]),
            Change::Rename { from_parent, to_parent, node, replaced, .. } => {
                self.dirty.extend([*from_parent, *to_parent, node.ino]);
                self.dirty.extend(replaced.map(|r| r.ino));
            }
        }
        self.changes.push((self.len, change));
    }
    fn record_sync(&mut self, ino: Ino, dir: bool, dentry: Option<&crate::op::Dentry>) {
        let mut above = BTreeSet::new();
        let mut below = Vec::new();
        let names: Vec<&String> =
            self.tree.entries.iter().filter(|(_, n)| n.ino == ino).map(|(p, _)| p).collect();
        let starts: Vec<&str> = match dentry.filter(|d| d.gone) {
            Some(d) if names.len() < 2 => {
                let up = parent(&d.path);
                let dir_there = self.tree.get(up).is_some_and(|n| n.kind == Kind::Dir);
                if dir_there { vec![up] } else { Vec::new() }
            }
            _ => names.iter().map(|p| parent(p)).collect(),
        };
        for start in starts {
            let mut d = start;
            while !d.is_empty() {
                above.extend(self.tree.get(d).map(|n| n.ino));
                d = parent(d);
            }
        }
        if dir {
            let here: Option<String> = if ino == Ino::ROOT {
                Some(String::new())
            } else {
                self.tree.entries.iter().find(|(_, n)| n.ino == ino).map(|(p, _)| p.clone())
            };
            if let Some(here) = here {
                for (path, node) in &self.tree.entries {
                    if node.kind == Kind::Dir && *path != here && is_within(path, &here) {
                        let p = self.tree.get(parent(path)).map_or(Ino::ROOT, |n| n.ino);
                        below.push((node.ino, p));
                    }
                }
            }
        }
        self.syncs.push(SyncShape { at: self.len, ino, dir, above, below });
    }
    fn sync_commits(&mut self, ino: Ino, datasync: bool) {
        let changed = if datasync { &self.data_dirty } else { &self.dirty };
        let grew = self.inodes[ino_index(ino)].data.grew;
        if changed.contains(&ino) || grew || planted!(Ext4EverySyncCommits) {
            self.commits.push(self.len);
            self.dirty.clear();
            self.data_dirty.clear();
        }
    }
    fn allocate(&mut self, kind: Kind) -> Ino {
        let ino = Ino(self.inodes.len() as u64);
        let data = Data { last_sync: self.len, ..Data::default() };
        self.inodes.push(Inode { kind, data });
        ino
    }
    fn allocate_delayed(&mut self, ino: Ino) {
        let at = self.len;
        let d = self.data_mut(ino);
        if d.grew && !planted!(Ext4IgnoresAutoDaAlloc) {
            let size = d.cache.len() as u64;
            let change = SizeChange { at, size, by_write: false, shrinks: false, allocated: true };
            d.sizes.push(change);
            d.grew = planted!(Ext4AllocationLeavesWriteback);
            self.dirty.insert(ino);
            self.data_dirty.insert(ino);
        }
    }
    fn sync_data(&mut self, ino: Ino) {
        let page = self.geometry.page();
        let at = self.len;
        let d = self.data_mut(ino);
        let dirty: Vec<u64> = d.pages.iter().filter(|(_, h)| h.dirty()).map(|(p, _)| *p).collect();
        for p in dirty {
            d.pages.remove(&p);
            if planted!(SyncSkipsDisk) {
                continue;
            }
            for i in p * page..(p + 1) * page {
                let b = d.cache_byte(i);
                let i = usize::try_from(i).unwrap_or(usize::MAX);
                if d.disk.len() <= i {
                    d.disk.resize(i + 1, 0);
                }
                d.disk[i] = b;
            }
        }
        d.synced_size = d.cache.len() as u64;
        d.disk.truncate(index(d.synced_size));
        let synced = d.synced_size;
        for (p, h) in &mut d.pages {
            for v in &mut h.disk {
                let from = synced.saturating_sub(p * page).min(page);
                v.bytes[index(from)..].fill(0);
            }
        }
        d.last_sync = at;
        d.grew = false;
    }
    pub(crate) fn step(&mut self, op: &Op) -> Result<(), String> {
        let page = self.geometry.page();
        match op {
            Op::Create { path } | Op::Mkdir { path } => {
                let parent = self.free_name(path)?;
                let kind = if matches!(op, Op::Create { .. }) { Kind::File } else { Kind::Dir };
                let ino = self.allocate(kind);
                self.record(Change::Add { path: path.clone(), parent, node: Node { kind, ino } });
            }
            Op::Unlink { path } | Op::Rmdir { path } => {
                let (node, parent) = self.name(path)?;
                let want = if matches!(op, Op::Unlink { .. }) { Kind::File } else { Kind::Dir };
                if node.kind != want {
                    return Err(format!("{path:?} is the wrong kind for {op:?}"));
                }
                if want == Kind::Dir && self.tree.has_children(path) {
                    return Err(format!("{path:?} is not empty"));
                }
                self.record(Change::Remove { path: path.clone(), parent, node });
            }
            Op::Link { from, to } => {
                let (node, from_parent) = self.name(from)?;
                if node.kind != Kind::File {
                    return Err(format!("{from:?} is a directory"));
                }
                let to_parent = self.free_name(to)?;
                self.record(Change::Link {
                    from: from.clone(),
                    from_parent,
                    to: to.clone(),
                    to_parent,
                    ino: node.ino,
                });
            }
            Op::Rename { from, to } => {
                let (node, from_parent) = self.name(from)?;
                check_path(to)?;
                if is_within(to, from) && to != from {
                    return Err(format!("cannot move {from:?} below itself"));
                }
                let replaced = self.tree.get(to);
                if from == to || replaced.map(|r| r.ino) == Some(node.ino) {
                    self.len += 1;
                    return Ok(());
                }
                let Some(Node { kind: Kind::Dir, ino: to_parent }) = self.tree.get(parent(to))
                else {
                    return Err(format!("the parent of {to:?} is not a directory"));
                };
                if let Some(r) = replaced {
                    if r.kind != node.kind {
                        return Err(format!("cannot rename {from:?} over {to:?} of another kind"));
                    }
                    if r.kind == Kind::Dir && self.tree.has_children(to) {
                        return Err(format!("{to:?} is not empty"));
                    }
                }
                if node.kind == Kind::File && replaced.is_some() {
                    self.allocate_delayed(node.ino);
                }
                self.record(Change::Rename {
                    from: from.clone(),
                    from_parent,
                    to: to.clone(),
                    to_parent,
                    node,
                    replaced,
                });
            }
            Op::Write { file, offset, data } => {
                let ino = self.resolve(file, Kind::File)?;
                let end = offset
                    .checked_add(data.len() as u64)
                    .filter(|e| *e <= MAX_SIZE)
                    .ok_or_else(|| format!("a write past {MAX_SIZE} bytes"))?;
                if !data.is_empty() {
                    let at = self.len;
                    self.dirty.insert(ino);
                    self.data_changes.push((at, ino, true));
                    let d = self.data_mut(ino);
                    let old = d.cache.len() as u64;
                    if end > old {
                        d.cache.resize(index(end), 0);
                        let last = (end - 1) / page;
                        let first = if planted!(Ext4WriteSizesWhole) { last } else { old / page };
                        for p in first..=last {
                            let size = ((p + 1) * page).min(end);
                            let (by_write, shrinks, allocated) = (true, false, false);
                            d.sizes.push(SizeChange { at, size, by_write, shrinks, allocated });
                        }
                        d.grew = true;
                    }
                    d.cache[index(*offset)..index(end)].copy_from_slice(data);
                    d.changed(*offset, end, page, at);
                }
            }
            Op::Truncate { file, size } => {
                let ino = self.resolve(file, Kind::File)?;
                if *size > MAX_SIZE {
                    return Err(format!("a size past {MAX_SIZE} bytes"));
                }
                let at = self.len;
                self.dirty.insert(ino);
                self.data_changes.push((at, ino, false));
                let d = self.data_mut(ino);
                let old = d.cache.len() as u64;
                if *size != old {
                    let shrinks = *size < old;
                    d.cache.resize(index(*size), 0);
                    let change =
                        SizeChange { at, size: *size, by_write: false, shrinks, allocated: false };
                    d.sizes.push(change);
                    d.alloc_on_close |= *size == 0;
                    if shrinks {
                        d.changed(*size, old, page, at);
                    }
                    self.data_dirty.insert(ino);
                }
            }
            Op::Fsync { file, dentry } => {
                let ino = self.resolve(file, Kind::File)?;
                self.sync_commits(ino, false);
                self.sync_data(ino);
                self.file_syncs.push((self.len, ino));
                self.record_sync(ino, false, dentry.as_ref());
            }
            Op::Fdatasync { file, dentry } => {
                let ino = self.resolve(file, Kind::File)?;
                self.sync_commits(ino, true);
                self.sync_data(ino);
                self.file_syncs.push((self.len, ino));
                self.record_sync(ino, false, dentry.as_ref());
            }
            Op::Fsyncdir { dir } => {
                let ino = self.resolve(dir, Kind::Dir)?;
                self.sync_commits(ino, false);
                self.dir_syncs.push((self.len, ino));
                self.record_sync(ino, true, None);
            }
            Op::Close { file } => {
                let ino = self.resolve(file, Kind::File)?;
                if std::mem::take(&mut self.data_mut(ino).alloc_on_close) {
                    self.allocate_delayed(ino);
                }
            }
            Op::WritebackFail { file, page } => {
                let ino = self.resolve(file, Kind::File)?;
                let d = self.data_mut(ino);
                if !planted!(KeepFailedPages)
                    && let Some(h) = d.pages.get_mut(page)
                    && let Some(failed) = h.since.pop()
                {
                    if planted!(FailedVersionReachesDisk) {
                        h.since.push(failed);
                    }
                    if !planted!(FailureForgetsVersions) {
                        h.disk.append(&mut h.since);
                    }
                    h.since.clear();
                }
            }
        }
        self.len += 1;
        Ok(())
    }
}
pub(crate) fn ino_index(ino: Ino) -> usize {
    usize::try_from(ino.0).unwrap_or(usize::MAX)
}
fn index(i: u64) -> usize {
    usize::try_from(i).unwrap_or(usize::MAX)
}
