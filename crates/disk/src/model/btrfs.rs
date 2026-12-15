use super::plan::Unsynced;
use super::state::{Change, Inode, Kind, StableModel};
use std::collections::{BTreeMap, BTreeSet};
use types::FsOpKind;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Fork {
    file: Inode,
    event: u64,
    at: u64,
    before: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Log {
    in_log: BTreeSet<Inode>,
    dirty: BTreeSet<Inode>,
    new: BTreeSet<Inode>,
    open: BTreeSet<Inode>,
    recorded: BTreeSet<u64>,
    seeds: BTreeSet<u64>,
    marked: BTreeSet<Inode>,
    removed: BTreeSet<Inode>,
    parents: BTreeMap<Inode, BTreeSet<Inode>>,
    full_commit: bool,
    placed: BTreeMap<Inode, (bool, Names)>,
    placing: BTreeMap<Inode, (Names, Vec<Inode>, u64)>,
}
pub(crate) type Names = Vec<(Inode, String)>;
pub(crate) type Below = Vec<(Inode, Inode, Option<u64>)>;
pub(crate) type Whole = (Inode, Below, Vec<DirFile>);
type EntryLog = BTreeMap<(Inode, String), Vec<(u64, Option<Inode>)>>;
pub(super) type Kept = (u64, BTreeSet<u64>, Vec<(Inode, super::plan::LoggedNames)>);
pub(super) type DirFile = (Inode, Inode, Option<u64>, Names);
#[derive(Debug, Clone, PartialEq, Eq)]
struct Class {
    cut: u64,
    forks: Vec<Fork>,
    log: Log,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct History {
    classes: Vec<Class>,
    unsynced: BTreeSet<Inode>,
    above: BTreeMap<u64, Vec<Inode>>,
    entries: BTreeMap<(Inode, String), u64>,
    entry_log: EntryLog,
    merged: usize,
}
impl Default for History {
    fn default() -> History {
        History {
            classes: vec![Class { cut: 0, forks: Vec::new(), log: Log::default() }],
            unsynced: BTreeSet::new(),
            above: BTreeMap::new(),
            entries: BTreeMap::new(),
            entry_log: BTreeMap::new(),
            merged: 0,
        }
    }
}
impl History {}
pub(super) struct NameEvent<'a> {
    pub(super) seq: u64,
    pub(super) op: FsOpKind,
    pub(super) node: Inode,
    pub(super) changes: &'a [Change],
}
impl super::state::Namespace {
    fn names_of(&self, node: Inode) -> Names {
        self.dirs
            .iter()
            .flat_map(|(d, e)| {
                e.iter().filter(|(_, n)| **n == node).map(|(name, _)| (*d, name.clone()))
            })
            .collect()
    }
    fn parents(&self, node: Inode) -> Vec<Inode> {
        self.dirs.iter().filter(|(_, d)| d.values().any(|n| *n == node)).map(|(p, _)| *p).collect()
    }
    fn up_from(&self, dir: Inode, out: &mut Vec<Inode>) {
        let mut d = dir;
        let mut seen = BTreeSet::new();
        while d != Inode::ROOT && seen.insert(d) {
            out.push(d);
            match self.parents(d).first() {
                Some(p) => d = *p,
                None => break,
            }
        }
    }
    pub(super) fn above_names(&self, names: &Names) -> Vec<Inode> {
        let mut out = Vec::new();
        for (d, _) in names {
            self.up_from(*d, &mut out);
        }
        out.sort_unstable();
        out.dedup();
        out
    }
    fn below(&self, dir: Inode) -> Vec<(Inode, Inode, String)> {
        let mut out: Vec<(Inode, Inode, String)> = Vec::new();
        let mut queue = vec![dir];
        while let Some(d) = queue.pop() {
            for (name, n) in self.dirs.get(&d).into_iter().flat_map(|e| e.iter()) {
                if self.dirs.contains_key(n) && !out.iter().any(|(x, _, _)| x == n) {
                    out.push((*n, d, name.clone()));
                    queue.insert(0, *n);
                }
            }
        }
        out
    }
}
struct SyncEvent {
    node: Inode,
    dir: bool,
    event: u64,
    at: u64,
    above: Vec<Inode>,
    below: Vec<(Inode, Inode, Option<u64>)>,
    files: Vec<DirFile>,
}
impl StableModel {
    fn btrfs_new(&self, log: &Log, cut: u64, d: Inode) -> bool {
        d != Inode::ROOT && (log.new.contains(&d) || self.creation_of(d).is_some_and(|s| s >= cut))
    }
    pub(super) fn btrfs_name(&mut self, ev: &NameEvent<'_>) {
        let NameEvent { seq, op, node, changes } = *ev;
        let dirs: BTreeSet<Inode> = changes.iter().map(|c| c.0).collect();
        let mut above = Vec::new();
        for d in &dirs {
            self.current.up_from(*d, &mut above);
        }
        above.sort_unstable();
        above.dedup();
        let from = match op {
            FsOpKind::Rename | FsOpKind::Unlink | FsOpKind::Rmdir => {
                changes.iter().find(|c| c.2.is_none()).map(|c| c.0)
            }
            _ => None,
        };
        let to = changes.iter().find(|c| c.2.is_some()).map(|c| c.0);
        let parents: BTreeSet<Inode> = self.current.parents(node).into_iter().collect();
        let is_dir = self.kinds.get(&node) == Some(&Kind::Dir);
        let mut after: Names = self.current.names_of(node);
        for (d, name, n) in changes {
            after.retain(|e| !(e.0 == *d && e.1 == *name));
            if *n == Some(node) {
                after.push((*d, name.clone()));
            }
        }
        after.sort();
        let mut after_above = Vec::new();
        for (d, _) in &after {
            self.current.up_from(*d, &mut after_above);
        }
        after_above.sort_unstable();
        after_above.dedup();
        let mut touched: Vec<Inode> = dirs.iter().copied().collect();
        touched.push(node);
        self.btrfs.above.insert(seq, above.clone());
        for (d, name, _) in changes {
            let before = self.current.dirs.get(d).and_then(|e| e.get(name)).copied();
            self.btrfs.entry_log.entry((*d, name.clone())).or_default().push((seq, before));
        }
        for (d, name, n) in changes {
            match n {
                Some(_) => self.btrfs.entries.insert((*d, name.clone()), seq),
                None => self.btrfs.entries.remove(&(*d, name.clone())),
            };
        }
        let mut classes = std::mem::take(&mut self.btrfs.classes);
        for c in &mut classes {
            let cut = c.cut;
            let new_above: Vec<Inode> =
                above.iter().copied().filter(|d| self.btrfs_new(&c.log, cut, *d)).collect();
            let l = &mut c.log;
            l.parents.entry(node).or_insert_with(|| parents.clone());
            for n in &touched {
                l.dirty.insert(*n);
            }
            let node_logged = l.in_log.contains(&node);
            let logs = match op {
                FsOpKind::Rename | FsOpKind::Unlink | FsOpKind::Rmdir => {
                    node_logged || from.is_some_and(|f| l.in_log.contains(&f))
                }
                FsOpKind::Link => node_logged,
                _ => false,
            };
            match op {
                FsOpKind::Rename => {
                    if from != to {
                        l.marked.insert(node);
                        if let Some(f) = from
                            && !l.in_log.contains(&f)
                            && !node_logged
                        {
                            l.marked.insert(f);
                        }
                    }
                    if !is_dir {
                        l.marked.insert(node);
                    }
                }
                FsOpKind::Link | FsOpKind::Unlink => {
                    l.marked.insert(node);
                }
                FsOpKind::Rmdir => {
                    l.removed.insert(node);
                    if l.marked.contains(&node)
                        && let Some(f) = from
                    {
                        l.marked.insert(f);
                    }
                }
                _ => {}
            }
            if logs {
                if is_dir {
                    l.recorded.insert(seq);
                } else {
                    l.placing.insert(node, (after.clone(), after_above.clone(), seq));
                }
                l.in_log.insert(node);
                l.in_log.extend(new_above);
                if matches!(op, FsOpKind::Rename | FsOpKind::Link)
                    && l.marked.contains(&node)
                    && marked_parent(l, node)
                {
                    l.full_commit = true;
                }
            }
        }
        self.btrfs.classes = classes;
    }
    pub(super) fn btrfs_replaced(&mut self, victim: Inode, tdir: Inode) {
        let dir = self.kinds.get(&victim) == Some(&Kind::Dir);
        let names = self.current.names_of(victim);
        let above = self.current.above_names(&names);
        let mut parents: BTreeSet<Inode> = self.current.parents(victim).into_iter().collect();
        parents.insert(tdir);
        let now = self.next_seq;
        for c in self.btrfs.classes.iter_mut().filter(|c| c.cut < now) {
            c.log.dirty.insert(victim);
            c.log.parents.entry(victim).or_insert_with(|| parents.clone());
            if dir {
                c.log.removed.insert(victim);
            } else if c.log.in_log.contains(&victim) {
                c.log.placing.insert(victim, (names.clone(), above.clone(), now));
            }
        }
    }
    pub(super) fn btrfs_truncate(&mut self, file: Inode, meta: bool) {
        let now = self.next_seq;
        for c in self.btrfs.classes.iter_mut().filter(|c| meta || c.cut < now) {
            c.log.dirty.insert(file);
        }
    }
    pub(super) fn btrfs_write(&mut self, file: Inode) {
        let now = self.next_seq;
        for c in &mut self.btrfs.classes {
            if c.cut < now {
                c.log.dirty.insert(file);
            } else {
                c.log.open.insert(file);
            }
        }
        self.btrfs.unsynced.insert(file);
    }
    pub(super) fn btrfs_sync(&mut self, node: Inode, dir: bool, gone_in: Option<Inode>) {
        let mut above = Vec::new();
        match gone_in {
            Some(d) if self.current.names_of(node).len() < 2 => {
                self.current.up_from(d, &mut above);
            }
            _ => {
                for p in self.current.parents(node) {
                    self.current.up_from(p, &mut above);
                }
            }
        }
        above.sort_unstable();
        above.dedup();
        let below: Vec<(Inode, Inode, Option<u64>)> = if dir {
            self.current
                .below(node)
                .into_iter()
                .map(|(d, p, name)| (d, p, self.entry_set(p, &name)))
                .collect()
        } else {
            Vec::new()
        };
        let files = if dir { self.btrfs_tree_files(node) } else { Vec::new() };
        let sync =
            SyncEvent { node, dir, event: self.events, at: self.next_seq, above, below, files };
        let now = self.next_seq;
        let classes = std::mem::take(&mut self.btrfs.classes);
        let mut out = Vec::with_capacity(classes.len());
        for mut c in classes {
            if c.cut >= now {
                if !dir {
                    c.log.open.remove(&node);
                }
                out.push(c);
                continue;
            }
            if !dir && c.log.open.remove(&node) {
                let mut late = c.clone();
                let fork = |before| Fork { file: node, event: sync.event, at: sync.at, before };
                c.forks.push(fork(true));
                late.forks.push(fork(false));
                late.log.dirty.insert(node);
                for k in [c, late] {
                    out.extend(self.btrfs_synced(k, &sync));
                }
                continue;
            }
            out.extend(self.btrfs_synced(c, &sync));
        }
        self.btrfs.classes = out;
        if !dir {
            self.btrfs.unsynced.remove(&node);
        }
    }
    fn btrfs_synced(&self, mut c: Class, sync: &SyncEvent) -> Option<Class> {
        let SyncEvent { node, dir, above, below, files, .. } = sync;
        let (node, dir) = (*node, *dir);
        let cut = c.cut;
        if !c.log.dirty.contains(&node) {
            return Some(c);
        }
        let l = &c.log;
        if l.full_commit {
            return None;
        }
        let mut wholes: Vec<Whole> = Vec::new();
        if dir {
            wholes.push((node, below.clone(), files.clone()));
        } else if l.marked.contains(&node) {
            if marked_parent(l, node) {
                return None;
            }
            for p in l.parents.get(&node).into_iter().flatten() {
                if self.current.dirs.contains_key(p) {
                    wholes.push((*p, self.btrfs_below(*p), self.btrfs_tree_files(*p)));
                }
            }
        }
        for (d, below, _) in &wholes {
            if l.marked.contains(d) {
                return None;
            }
            let mut reached = BTreeSet::from([*d]);
            for (s, p, set) in below {
                if set.is_some_and(|x| x >= cut) && reached.contains(p) {
                    reached.insert(*s);
                    if l.marked.contains(s) {
                        return None;
                    }
                }
            }
        }
        let new_above: Vec<Inode> =
            above.iter().copied().filter(|a| self.btrfs_new(&c.log, cut, *a)).collect();
        let l = &mut c.log;
        l.dirty.remove(&node);
        l.in_log.insert(node);
        let made_since = |o: &&super::state::NameOp| o.seq >= cut;
        if !dir {
            let names = self.current.names_of(node);
            let all = l.marked.contains(&node)
                || l.placing.contains_key(&node)
                || l.placed.get(&node).is_some_and(|p| p.0);
            for (d, n) in &names {
                if let Some(x) = self.btrfs_holder_at(*d, n, cut).filter(|x| *x != node) {
                    l.in_log.insert(x);
                    if !l.placed.get(&x).is_some_and(|p| p.0) {
                        l.placed.insert(x, (false, self.current.names_of(x)));
                    }
                }
            }
            l.placing.remove(&node);
            l.placed.insert(node, (all, names));
        }
        for (top, below, files) in &wholes {
            l.dirty.remove(top);
            l.in_log.insert(*top);
            let mut whole = BTreeSet::from([*top]);
            for (d, p, _) in below {
                if self.btrfs_new(l, cut, *d) && whole.contains(p) {
                    whole.insert(*d);
                }
            }
            let mut as_is: BTreeSet<u64> = BTreeSet::new();
            for (d, f, set, names) in files {
                if !whole.contains(d) {
                    continue;
                }
                let ops = self.names.iter().filter(|o| {
                    o.node == *f && o.changes.iter().any(|ch| ch.0 == *d) && o.seq >= cut
                });
                if self.btrfs_moved_in(*f, *d, *set, cut) {
                    as_is.extend(ops.map(|o| o.seq));
                    l.in_log.insert(*f);
                    if !l.placed.get(f).is_some_and(|p| p.0) {
                        l.placed.insert(*f, (false, names.clone()));
                    }
                } else if *d == *top && dir {
                    l.seeds.extend(ops.map(|o| o.seq));
                }
            }
            for d in whole.iter().copied().filter(|d| !(*d == *top && dir)) {
                l.dirty.remove(&d);
                l.in_log.insert(d);
                let logged = |o: &&super::state::NameOp| {
                    (o.node == d || o.changes.iter().any(|ch| ch.0 == d)) && !as_is.contains(&o.seq)
                };
                l.seeds.extend(self.names.iter().filter(made_since).filter(logged).map(|o| o.seq));
            }
        }
        for (f, (names, above, upto)) in std::mem::take(&mut l.placing) {
            let new: Vec<Inode> =
                above.into_iter().filter(|a| self.btrfs_new(l, cut, *a)).collect();
            for a in new {
                l.in_log.insert(a);
                let made = |o: &&super::state::NameOp| o.seq >= cut && o.seq < upto && o.node == a;
                l.seeds.extend(self.names.iter().filter(made).map(|o| o.seq));
            }
            l.placed.insert(f, (true, names));
        }
        for a in new_above {
            l.in_log.insert(a);
            l.seeds.extend(
                self.names.iter().filter(made_since).filter(|o| o.node == a).map(|o| o.seq),
            );
        }
        let recorded = std::mem::take(&mut l.recorded);
        l.seeds.extend(recorded);
        Some(c)
    }
    pub(super) fn btrfs_holder_at(&self, dir: Inode, name: &str, cut: u64) -> Option<Inode> {
        let key = (dir, name.to_string());
        match self.btrfs.entry_log.get(&key).and_then(|l| l.iter().find(|(s, _)| *s >= cut)) {
            Some((_, before)) => *before,
            None => self.current.dirs.get(&dir).and_then(|e| e.get(name)).copied(),
        }
    }
    fn btrfs_moved_in(&self, file: Inode, dir: Inode, set: Option<u64>, cut: u64) -> bool {
        if !set.is_some_and(|s| s >= cut) {
            return false;
        }
        let mut keys: BTreeSet<(Inode, String)> = self.current.names_of(file).into_iter().collect();
        keys.extend(self.btrfs.entry_log.keys().cloned());
        !keys.into_iter().any(|(d, n)| d == dir && self.btrfs_holder_at(d, &n, cut) == Some(file))
    }
    fn btrfs_below(&self, dir: Inode) -> Below {
        self.current
            .below(dir)
            .into_iter()
            .map(|(d, p, name)| (d, p, self.entry_set(p, &name)))
            .collect()
    }
    pub(super) fn btrfs_dir_files(&self, dir: Inode) -> Vec<(Inode, Option<u64>, Names)> {
        let mut out = Vec::new();
        for (name, n) in self.current.dirs.get(&dir).into_iter().flatten() {
            let Some(set) = self.entry_set(dir, name) else { continue };
            let pending = self.names.iter().any(|o| o.seq == set);
            if self.kinds.get(n) == Some(&Kind::File) && pending {
                out.push((*n, Some(set), self.current.names_of(*n)));
            }
        }
        out
    }
    fn btrfs_tree_files(&self, dir: Inode) -> Vec<DirFile> {
        let mut dirs = vec![dir];
        dirs.extend(self.current.below(dir).into_iter().map(|(d, _, _)| d));
        dirs.into_iter()
            .flat_map(|d| {
                self.btrfs_dir_files(d).into_iter().map(move |(f, set, n)| (d, f, set, n))
            })
            .collect()
    }
    fn entry_set(&self, dir: Inode, name: &str) -> Option<u64> {
        self.btrfs.entries.get(&(dir, name.to_string())).copied()
    }
    pub(super) fn btrfs_advanced(&mut self) {
        let open = self.btrfs.unsynced.clone();
        let log = Log { open, ..Log::default() };
        self.btrfs.classes.push(Class { cut: self.next_seq, forks: Vec::new(), log });
    }
    pub(super) fn btrfs_fold(&mut self, dir: Option<Inode>, seq: u64) {
        self.btrfs.above.remove(&seq);
        for c in &mut self.btrfs.classes {
            c.log.recorded.remove(&seq);
            c.log.seeds.remove(&seq);
            if let Some(d) = dir
                && c.cut <= seq
            {
                c.log.new.insert(d);
            }
        }
    }
    pub(super) fn btrfs_trim(&mut self) {
        if self.btrfs.classes.len() <= 2 * self.btrfs.merged + 16 {
            return;
        }
        self.btrfs_merge();
    }
    pub(super) fn btrfs_merge(&mut self) {
        let live: BTreeSet<Inode> = self
            .current
            .dirs
            .keys()
            .copied()
            .chain(self.current.dirs.values().flat_map(|d| d.values().copied()))
            .chain(self.saved.values().map(|s| s.node))
            .collect();
        let keep = |s: &mut BTreeSet<Inode>| s.retain(|n| live.contains(n));
        for c in &mut self.btrfs.classes {
            let l = &mut c.log;
            keep(&mut l.in_log);
            keep(&mut l.dirty);
            keep(&mut l.new);
            keep(&mut l.open);
            keep(&mut l.marked);
            l.parents.retain(|n, _| live.contains(n));
            l.placed.retain(|n, _| live.contains(n));
            l.placing.retain(|n, _| live.contains(n));
            let named: BTreeSet<Inode> = l.parents.values().flatten().copied().collect();
            l.removed.retain(|d| named.contains(d));
        }
        self.btrfs.unsynced.retain(|n| live.contains(n));
        let cuts: BTreeSet<u64> = self.btrfs.classes.iter().map(|c| c.cut).collect();
        self.btrfs.entry_log.retain(|_, l| {
            let needed: BTreeSet<u64> = cuts
                .iter()
                .filter_map(|c| l.iter().find(|(s, _)| s >= c).map(|(s, _)| *s))
                .collect();
            l.retain(|(s, _)| needed.contains(s));
            !l.is_empty()
        });
        let now = self.next_seq;
        let thresholds = self.btrfs_thresholds();
        let classes = &self.btrfs.classes;
        let stretch: Vec<usize> =
            classes.iter().map(|c| thresholds.range(..c.cut).count()).collect();
        let mut order: Vec<usize> = (0..classes.len()).filter(|i| classes[*i].cut < now).collect();
        order.sort_by(|a, b| {
            (stretch[*a], &classes[*a].log, *a).cmp(&(stretch[*b], &classes[*b].log, *b))
        });
        let mut drop = vec![false; classes.len()];
        for w in order.windows(2) {
            let (a, b) = (w[0], w[1]);
            if stretch[a] == stretch[b] && classes[a].log == classes[b].log {
                drop[b] = true;
            }
        }
        let mut i = 0;
        self.btrfs.classes.retain(|_| {
            i += 1;
            !drop[i - 1]
        });
        self.btrfs.merged = self.btrfs.classes.len();
    }
    fn btrfs_thresholds(&self) -> BTreeSet<u64> {
        let mut t: BTreeSet<u64> = self.names.iter().map(|o| o.seq).collect();
        t.extend(self.sizes.iter().map(|s| s.seq));
        for (id, st) in &self.files {
            for page in st.pages.values() {
                let (seq, event) = page.written;
                let truncated = self.sizes.iter().any(|s| {
                    s.seq == seq && s.event == event && s.file == *id && s.op == FsOpKind::Truncate
                });
                if truncated {
                    t.insert(seq);
                } else if let Some(s) = seq.checked_sub(1) {
                    t.insert(s);
                }
            }
        }
        t
    }
    pub(super) fn btrfs_cuts(&self) -> Vec<u64> {
        let cuts: BTreeSet<u64> = self.btrfs.classes.iter().map(|c| c.cut).collect();
        cuts.into_iter().collect()
    }
    pub(super) fn btrfs_writebacks(&self) -> Vec<(u64, Unsynced)> {
        let forks: BTreeSet<(u64, Inode, u64)> = self
            .btrfs
            .classes
            .iter()
            .flat_map(|c| c.forks.iter().map(|f| (f.at, f.file, f.event)))
            .collect();
        forks
            .into_iter()
            .map(|(at, file, event)| (at, Unsynced::Writeback { file, event }))
            .collect()
    }
    fn btrfs_class(&self, cut: u64, keep: &BTreeSet<Unsynced>) -> &Class {
        let takes = |c: &Class| {
            c.forks.iter().all(|f| {
                f.before == keep.contains(&Unsynced::Writeback { file: f.file, event: f.event })
            })
        };
        let classes = &self.btrfs.classes;
        classes
            .iter()
            .find(|c| c.cut == cut && takes(c))
            .or_else(|| classes.iter().filter(|c| c.cut > cut && takes(c)).min_by_key(|c| c.cut))
            .or_else(|| classes.iter().max_by_key(|c| c.cut))
            .expect("the class born last is always there")
    }
    pub(super) fn btrfs_kept(&self, cut: u64, keep: &BTreeSet<Unsynced>) -> Kept {
        let c = self.btrfs_class(cut, keep);
        let cut = c.cut;
        let pending: BTreeSet<u64> = self.names.iter().map(|o| o.seq).collect();
        let mut seeds: Vec<u64> =
            self.names.iter().filter(|o| o.seq < cut || o.logged).map(|o| o.seq).collect();
        seeds.extend(c.log.seeds.iter().copied());
        let mut kept = BTreeSet::new();
        while let Some(seq) = seeds.pop() {
            if !pending.contains(&seq) || !kept.insert(seq) {
                continue;
            }
            let Some(op) = self.names.iter().find(|o| o.seq == seq) else { continue };
            seeds.extend(op.deps.iter().copied());
            if seq >= cut {
                for d in self.btrfs.above.get(&seq).into_iter().flatten() {
                    if self.btrfs_new(&c.log, cut, *d) {
                        seeds.extend(
                            self.names
                                .iter()
                                .filter(|o| o.node == *d && o.seq < seq)
                                .map(|o| o.seq),
                        );
                    }
                }
            }
        }
        let placed = c.log.placed.iter().map(|(f, n)| (*f, n.clone())).collect();
        (cut, kept, placed)
    }
}
fn marked_parent(l: &Log, node: Inode) -> bool {
    l.parents
        .get(&node)
        .is_some_and(|ps| ps.iter().any(|p| l.removed.contains(p) || l.marked.contains(p)))
}
