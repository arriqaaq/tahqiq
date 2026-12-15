use crate::image::Image;
use crate::op::{Ino, Op, parent};
use crate::run::{
    Change, Data, Kind, PageHistory, Run, SyncShape, Tree, change_position, ino_index, name,
};
use std::collections::{BTreeMap, BTreeSet};
use types::FsProfile;
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Shape {
    size: u64,
    shrinks: Vec<(u64, usize)>,
    commit: Option<usize>,
    written: Vec<u64>,
    unwritten: Vec<u64>,
}
impl Shape {
    fn sized(size: u64) -> Shape {
        Shape {
            size,
            shrinks: Vec::new(),
            commit: None,
            written: Vec::new(),
            unwritten: Vec::new(),
        }
    }
    fn floor(&self, p: u64) -> Option<usize> {
        self.shrinks.iter().filter(|(from, _)| p >= *from).map(|(_, at)| *at).max()
    }
}
use crate::{Error, Geometry};
type Placed = BTreeMap<Ino, (bool, Vec<(Ino, String)>, usize)>;
pub const DEFAULT_LIMIT: usize = 1 << 16;
const MAX_OPEN_CHANGES: usize = 20;
#[derive(Debug, Clone)]
pub struct Model {
    run: Run,
}
impl Model {
    pub fn new(ops: &[Op], geometry: Geometry) -> Result<Model, Error> {
        let mut run = Run::new(geometry);
        for (index, op) in ops.iter().enumerate() {
            run.step(op).map_err(|reason| Error::InvalidOp { index, op: op.clone(), reason })?;
        }
        Ok(Model { run })
    }
    #[must_use]
    pub fn geometry(&self) -> Geometry {
        self.run.geometry
    }
    #[must_use]
    pub fn kept_image(&self) -> Image {
        let (dirs, files) = self.run.tree.shape();
        let mut img = Image { dirs, files: BTreeMap::new() };
        for (ino, names) in files {
            let d = self.data(ino);
            let page = self.run.geometry.page();
            let bytes = (0..d.cache.len() as u64)
                .map(|i| {
                    let dirty = d.pages.get(&(i / page)).is_some_and(PageHistory::dirty);
                    if dirty { d.cache_byte(i) } else { d.disk_byte(i) }
                })
                .collect();
            img.files.insert(names, bytes);
        }
        img
    }
    #[must_use]
    pub fn live_image(&self) -> Image {
        let (dirs, files) = self.run.tree.shape();
        let files = files.into_iter().map(|(ino, names)| (names, self.data(ino).cache.clone()));
        Image { dirs, files: files.collect() }
    }
    pub fn allowed_images(
        &self,
        profile: FsProfile,
        limit: usize,
    ) -> Result<BTreeSet<Image>, Error> {
        let mut out = BTreeSet::new();
        let mut cache: BTreeMap<(Ino, Shape), BTreeSet<Vec<u8>>> = BTreeMap::new();
        let mut contents = |ino: Ino, shape: &Shape| -> Result<BTreeSet<Vec<u8>>, Error> {
            if let Some(c) = cache.get(&(ino, shape.clone())) {
                return Ok(c.clone());
            }
            let c = enumerate_contents(self.data(ino), self.run.geometry, shape, limit)?;
            cache.insert((ino, shape.clone()), c.clone());
            Ok(c)
        };
        match profile {
            FsProfile::Durable => {
                let sizes = self.durable_sizes(&self.run.tree);
                add_images(&mut out, &self.run.tree, &sizes, &mut contents, limit)?;
            }
            FsProfile::Ext4Ordered => {
                for (cut, tree) in self.ext4_cuts() {
                    let sizes = self.ext4_sizes(&tree, cut);
                    add_images(&mut out, &tree, &sizes, &mut contents, limit)?;
                }
            }
            FsProfile::Btrfs => {
                for (cut, tree) in self.btrfs_cuts() {
                    let sizes = self.btrfs_sizes(&tree, cut);
                    add_images(&mut out, &tree, &sizes, &mut contents, limit)?;
                }
            }
            FsProfile::Strict => {
                for tree in self.strict_trees(limit)? {
                    let (_, files) = tree.shape();
                    let sizes: BTreeMap<Ino, Vec<Shape>> = files
                        .keys()
                        .map(|ino| {
                            let sizes = self.strict_sizes(self.data(*ino));
                            (*ino, sizes.into_iter().map(Shape::sized).collect())
                        })
                        .collect();
                    add_images(&mut out, &tree, &sizes, &mut contents, limit)?;
                }
            }
        }
        Ok(out)
    }
    #[must_use]
    pub fn is_allowed(&self, profile: FsProfile, image: &Image) -> bool {
        match profile {
            FsProfile::Durable => {
                let sizes = self.durable_sizes(&self.run.tree);
                self.matches(&self.run.tree, image, |ino, bytes| {
                    sizes[&ino].iter().any(|s| self.check_contents(ino, s, bytes))
                })
            }
            FsProfile::Ext4Ordered => self.ext4_cuts().into_iter().any(|(cut, tree)| {
                let sizes = self.ext4_sizes(&tree, cut);
                self.matches(&tree, image, |ino, bytes| {
                    sizes[&ino].iter().any(|s| self.check_contents(ino, s, bytes))
                })
            }),
            FsProfile::Btrfs => self.btrfs_cuts().into_iter().any(|(cut, tree)| {
                let sizes = self.btrfs_sizes(&tree, cut);
                self.matches(&tree, image, |ino, bytes| {
                    sizes[&ino].iter().any(|s| self.check_contents(ino, s, bytes))
                })
            }),
            FsProfile::Strict => StrictSearch::new(self, image).run(),
        }
    }
    fn data(&self, ino: Ino) -> &Data {
        &self.run.inodes[ino_index(ino)].data
    }
    fn durable_sizes(&self, tree: &Tree) -> BTreeMap<Ino, Vec<Shape>> {
        let (_, files) = tree.shape();
        files
            .keys()
            .map(|ino| {
                let size = self.data(*ino).cache.len() as u64;
                (*ino, vec![Shape::sized(size)])
            })
            .collect()
    }
    fn ext4_least_cut(&self) -> usize {
        if planted!(Ext4IgnoresCommits) {
            return 0;
        }
        self.run.commits.iter().map(|j| 2 * j + 2).max().unwrap_or(0)
    }
    fn ext4_cuts(&self) -> Vec<(usize, Tree)> {
        let mut tree = Tree::default();
        let mut changes = self.run.changes.iter().peekable();
        let mut out = Vec::new();
        let least = self.ext4_least_cut();
        for cut in 0..=2 * self.run.len {
            while let Some((_, ch)) = changes.next_if(|(i, _)| change_position(*i) < cut) {
                let applied = ch.apply(&mut tree);
                debug_assert!(applied, "a prefix replays as it ran");
            }
            if cut >= least {
                out.push((cut, tree.clone()));
            }
        }
        out
    }
    fn ext4_sizes(&self, tree: &Tree, cut: usize) -> BTreeMap<Ino, Vec<Shape>> {
        let page = self.run.geometry.page();
        let (_, files) = tree.shape();
        files
            .keys()
            .map(|ino| {
                let d = self.data(*ino);
                let mut size = d.synced_size;
                let mut writes = Vec::new();
                let mut shrinks = Vec::new();
                for c in d.sizes.iter().filter(|c| c.at > d.last_sync && c.position() < cut) {
                    if c.shrinks {
                        shrinks.push((c.size / page, c.at));
                    }
                    if !c.by_write || planted!(Ext4WriteSizesJournaled) {
                        size = c.size;
                        writes.clear();
                    } else {
                        writes.push(c.size);
                    }
                }
                let sizes = std::iter::once(size).chain(writes);
                let shape = |size| Shape {
                    size,
                    shrinks: shrinks.clone(),
                    commit: None,
                    written: Vec::new(),
                    unwritten: Vec::new(),
                };
                (*ino, sizes.map(shape).collect())
            })
            .collect()
    }
    fn btrfs_logged(
        &self,
        cut: usize,
        late: &BTreeSet<usize>,
    ) -> Option<(BTreeSet<usize>, Placed)> {
        let changes = &self.run.changes;
        let created = |d: Ino| {
            changes.iter().find_map(|(i, ch)| match ch {
                Change::Add { node, .. } if node.ino == d => Some(*i),
                _ => None,
            })
        };
        let new = |d: Ino| d != Ino::ROOT && created(d).is_some_and(|i| i >= cut);
        let logs = |ino: Ino, dir: bool, s: usize| -> Vec<usize> {
            (0..changes.len())
                .filter(|k| {
                    let (i, ch) = &changes[*k];
                    *i >= cut && *i < s && (ch.ino() == ino || (dir && ch.dirs().contains(&ino)))
                })
                .collect()
        };
        let naming = |d: Ino, s: usize| -> Vec<usize> {
            (0..changes.len())
                .filter(|k| changes[*k].0 >= cut && changes[*k].0 < s && changes[*k].1.ino() == d)
                .collect()
        };
        let change_at: BTreeMap<usize, usize> =
            changes.iter().enumerate().map(|(k, (i, _))| (*i, k)).collect();
        let data_at: BTreeMap<usize, Ino> =
            self.run.data_changes.iter().map(|(i, f, _)| (*i, *f)).collect();
        let sync_at: BTreeMap<usize, &SyncShape> =
            self.run.syncs.iter().map(|s| (s.at, s)).collect();
        let mut pending: BTreeSet<Ino> = BTreeSet::new();
        for i in 0..cut {
            if let Some((_, f, true)) = self.run.data_changes.iter().find(|(j, _, _)| *j == i) {
                pending.insert(*f);
            }
            if let Some(s) = sync_at.get(&i).filter(|s| !s.dir) {
                pending.remove(&s.ino);
            }
        }
        let mut in_log: BTreeSet<Ino> = BTreeSet::new();
        let mut full: BTreeMap<Ino, usize> = BTreeMap::new();
        let mut changed: BTreeMap<Ino, usize> = BTreeMap::new();
        let mut recorded: Vec<usize> = Vec::new();
        let mut seeds: Vec<usize> = self.btrfs_synced();
        let forcing = !planted!(BtrfsNeverForcesACommit);
        let at_commit = self.btrfs_namespace_at(cut);
        let mut marked: BTreeSet<Ino> = BTreeSet::new();
        let mut removed: BTreeSet<Ino> = BTreeSet::new();
        let mut full_commit = false;
        let mut placed: Placed = BTreeMap::new();
        let mut placing: BTreeMap<Ino, (Vec<(Ino, String)>, usize)> = BTreeMap::new();
        let as_is = !planted!(BtrfsLogsFilesByChange);
        let parent_forces = |ino: Ino, marked: &BTreeSet<Ino>, removed: &BTreeSet<Ino>| {
            at_commit
                .iter()
                .filter(|(_, n)| n.ino == ino)
                .filter_map(|(path, _)| {
                    let up = parent(path);
                    if up.is_empty() { Some(Ino::ROOT) } else { at_commit.get(up).map(|n| n.ino) }
                })
                .any(|p| removed.contains(&p) || marked.contains(&p))
        };
        for i in cut..self.run.len {
            if let Some(&k) = change_at.get(&i) {
                let ch = &changes[k].1;
                let mut touched = ch.dirs();
                touched.push(ch.ino());
                if let Change::Rename { replaced: Some(r), .. } = ch {
                    touched.push(r.ino);
                }
                for n in touched {
                    changed.insert(n, i);
                }
                let node_in_log = in_log.contains(&ch.ino());
                match ch {
                    Change::Rename { from_parent, to_parent, node, replaced, .. } => {
                        if from_parent != to_parent {
                            marked.insert(node.ino);
                            if !in_log.contains(from_parent) && !node_in_log {
                                marked.insert(*from_parent);
                            }
                        }
                        if node.kind == Kind::File {
                            marked.insert(node.ino);
                        }
                        if let Some(r) = replaced.filter(|r| r.kind == Kind::Dir) {
                            removed.insert(r.ino);
                        }
                    }
                    Change::Link { ino, .. } => {
                        marked.insert(*ino);
                    }
                    Change::Remove { node, parent: from, .. } => {
                        if node.kind == Kind::File {
                            marked.insert(node.ino);
                        } else {
                            removed.insert(node.ino);
                            if marked.contains(&node.ino) {
                                marked.insert(*from);
                            }
                        }
                    }
                    Change::Add { .. } => {}
                }
                if let Change::Rename { replaced: Some(r), .. } = ch
                    && r.kind == Kind::File
                    && in_log.contains(&r.ino)
                    && as_is
                {
                    placing.insert(r.ino, (self.btrfs_names(r.ino, i + 1), i + 1));
                }
                let logged = match ch {
                    Change::Rename { node, from_parent, .. } => {
                        in_log.contains(&node.ino) || in_log.contains(from_parent)
                    }
                    Change::Remove { node, parent, .. } => {
                        in_log.contains(&node.ino) || in_log.contains(parent)
                    }
                    Change::Link { ino, .. } => in_log.contains(ino),
                    Change::Add { .. } => false,
                };
                if logged && !planted!(BtrfsKeepsNoLaterRename) {
                    let file = !matches!(
                        ch, Change::Remove { node, .. } | Change::Rename { node, .. } if
                        node.kind == Kind::Dir
                    );
                    if file && as_is {
                        placing.insert(ch.ino(), (self.btrfs_names(ch.ino(), i + 1), i + 1));
                    } else {
                        recorded.push(k);
                    }
                    in_log.insert(ch.ino());
                    in_log.extend(self.run.above[k].iter().copied().filter(|d| new(*d)));
                    if matches!(ch, Change::Rename { .. } | Change::Link { .. })
                        && marked.contains(&ch.ino())
                        && parent_forces(ch.ino(), &marked, &removed)
                    {
                        full_commit = true;
                    }
                }
            }
            if let Some(f) = data_at.get(&i) {
                changed.insert(*f, i);
            }
            let Some(sync) = sync_at.get(&i) else { continue };
            let n = sync.ino;
            let late_here = !sync.dir
                && pending.remove(&n)
                && late.contains(&i)
                && !planted!(BtrfsWritesCountAtTheWrite);
            let writes = late_here
                || changed.get(&n).is_some_and(|c| full.get(&n).is_none_or(|f| c > f))
                || planted!(BtrfsEverySyncWritesTheLog);
            if !writes {
                continue;
            }
            if forcing {
                if full_commit {
                    return None;
                }
                if sync.dir {
                    if marked.contains(&n) {
                        return None;
                    }
                    let mut reached = BTreeSet::from([n]);
                    for (d, p) in &sync.below {
                        let entered = changes.iter().rev().filter(|(j, _)| *j < i).find_map(
                            |(j, c)| match c {
                                Change::Add { parent, node, .. }
                                | Change::Rename { to_parent: parent, node, .. }
                                    if node.ino == *d && parent == p =>
                                {
                                    Some(*j)
                                }
                                _ => None,
                            },
                        );
                        if entered.is_some_and(|j| j >= cut) && reached.contains(p) {
                            reached.insert(*d);
                            if marked.contains(d) {
                                return None;
                            }
                        }
                    }
                } else if marked.contains(&n) && parent_forces(n, &marked, &removed) {
                    return None;
                }
            }
            full.insert(n, i);
            in_log.insert(n);
            if !sync.dir && as_is {
                let names = self.btrfs_names(n, i);
                let all = marked.contains(&n)
                    || placing.contains_key(&n)
                    || placed.get(&n).is_some_and(|p| p.0);
                for (d, nm) in &names {
                    let at = self.btrfs_entry_path(&at_commit, *d, nm);
                    let x = at.and_then(|p| at_commit.get(&p).copied()).filter(|x| x.ino != n);
                    if let Some(x) = x {
                        in_log.insert(x.ino);
                        if x.kind == Kind::File && !placed.get(&x.ino).is_some_and(|p| p.0) {
                            placed.insert(x.ino, (false, self.btrfs_names(x.ino, i), i));
                        }
                    }
                }
                placing.remove(&n);
                placed.insert(n, (all, names, i));
            }
            for (f, (names, upto)) in std::mem::take(&mut placing) {
                for a in self.btrfs_above(&names, upto).into_iter().filter(|a| new(*a)) {
                    in_log.insert(a);
                    seeds.extend(naming(a, upto));
                }
                placed.insert(f, (true, names, upto));
            }
            for a in sync.above.iter().copied().filter(|a| new(*a)) {
                in_log.insert(a);
                seeds.extend(naming(a, i));
            }
            let mut tops: Vec<Ino> = Vec::new();
            if sync.dir {
                tops.push(n);
            } else if as_is && marked.contains(&n) {
                let now = self.btrfs_namespace_at(i);
                for (path, node) in &at_commit {
                    if node.ino != n {
                        continue;
                    }
                    let up = parent(path);
                    let p = if up.is_empty() {
                        Some(Ino::ROOT)
                    } else {
                        at_commit.get(up).map(|x| x.ino)
                    };
                    if let Some(p) = p
                        && (p == Ino::ROOT
                            || now.values().any(|x| x.ino == p && x.kind == Kind::Dir))
                        && !tops.contains(&p)
                    {
                        tops.push(p);
                    }
                }
                tops.sort();
            }
            for top in tops {
                let below = if top == n && sync.dir {
                    sync.below.clone()
                } else {
                    self.btrfs_below(top, i)
                };
                if forcing && !(top == n && sync.dir) && marked.contains(&top) {
                    return None;
                }
                let mut whole: BTreeSet<Ino> = BTreeSet::from([top]);
                for (d, p) in &below {
                    if new(*d) && whole.contains(p) && !planted!(BtrfsLogsNoSubdirectoryInFull) {
                        whole.insert(*d);
                    }
                }
                if forcing && !(top == n && sync.dir) {
                    let mut reached = BTreeSet::from([top]);
                    for (d, p) in &below {
                        let entered = changes.iter().rev().filter(|(j, _)| *j < i).find_map(
                            |(j, c)| match c {
                                Change::Add { parent, node, .. }
                                | Change::Rename { to_parent: parent, node, .. }
                                    if node.ino == *d && parent == p =>
                                {
                                    Some(*j)
                                }
                                _ => None,
                            },
                        );
                        if entered.is_some_and(|j| j >= cut) && reached.contains(p) {
                            reached.insert(*d);
                            if marked.contains(d) {
                                return None;
                            }
                        }
                    }
                }
                for w in &whole {
                    full.insert(*w, i);
                    in_log.insert(*w);
                    let mut as_is_k: BTreeSet<usize> = BTreeSet::new();
                    for (k, f) in self.btrfs_dir_files(*w, i) {
                        let edits = self.btrfs_edits(*w, f, i);
                        if as_is && changes[k].0 >= cut && self.btrfs_entered(f, *w, &at_commit) {
                            as_is_k.extend(edits);
                            in_log.insert(f);
                            if !placed.get(&f).is_some_and(|p| p.0) {
                                placed.insert(f, (false, self.btrfs_names(f, i), i));
                            }
                        } else if *w == n && sync.dir {
                            seeds.extend(edits.into_iter().filter(|k| changes[*k].0 >= cut));
                        }
                    }
                    if !(*w == n && sync.dir) {
                        seeds
                            .extend(logs(*w, true, i).into_iter().filter(|k| !as_is_k.contains(k)));
                    }
                }
            }
            seeds.append(&mut recorded);
        }
        Some((self.btrfs_close(cut, seeds), placed))
    }
    fn btrfs_dir_files(&self, dir: Ino, at: usize) -> Vec<(usize, Ino)> {
        let changes = &self.run.changes;
        let entries = self.btrfs_namespace_at(at);
        let mut out = Vec::new();
        for (path, node) in &entries {
            if node.kind != Kind::File {
                continue;
            }
            let up = parent(path);
            let d = if up.is_empty() { Some(Ino::ROOT) } else { entries.get(up).map(|x| x.ino) };
            if d != Some(dir) {
                continue;
            }
            let set = (0..changes.len()).rev().find(|k| {
                let (j, ch) = &changes[*k];
                *j < at
                    && ch.ino() == node.ino
                    && !matches!(ch, Change::Remove { .. })
                    && ch.entries().last().is_some_and(|(e, nm)| *e == dir && *nm == name(path))
            });
            if let Some(k) = set {
                out.push((k, node.ino));
            }
        }
        out
    }
    fn btrfs_edits(&self, dir: Ino, f: Ino, at: usize) -> Vec<usize> {
        let changes = &self.run.changes;
        (0..changes.len())
            .filter(|k| {
                let (j, ch) = &changes[*k];
                *j < at && ch.ino() == f && ch.dirs().contains(&dir)
            })
            .collect()
    }
    fn btrfs_entered(
        &self,
        f: Ino,
        dir: Ino,
        at_commit: &BTreeMap<String, crate::run::Node>,
    ) -> bool {
        !at_commit.iter().filter(|(_, x)| x.ino == f).any(|(path, _)| {
            let up = parent(path);
            let d = if up.is_empty() { Some(Ino::ROOT) } else { at_commit.get(up).map(|x| x.ino) };
            d == Some(dir)
        })
    }
    fn btrfs_entry_path(
        &self,
        entries: &BTreeMap<String, crate::run::Node>,
        d: Ino,
        nm: &str,
    ) -> Option<String> {
        if d == Ino::ROOT {
            return Some(nm.to_string());
        }
        let dp = entries.iter().find(|(_, x)| x.ino == d && x.kind == Kind::Dir)?.0;
        Some(format!("{dp}/{nm}"))
    }
    fn btrfs_below(&self, dir: Ino, at: usize) -> Vec<(Ino, Ino)> {
        let entries = self.btrfs_namespace_at(at);
        let here = if dir == Ino::ROOT {
            Some(String::new())
        } else {
            entries
                .iter()
                .find(|(_, x)| x.ino == dir && x.kind == Kind::Dir)
                .map(|(p, _)| p.clone())
        };
        let Some(here) = here else { return Vec::new() };
        let mut out = Vec::new();
        for (path, node) in &entries {
            let within = here.is_empty() || path.starts_with(&format!("{here}/"));
            if node.kind == Kind::Dir && *path != here && within {
                let up = parent(path);
                let p = if up.is_empty() {
                    Ino::ROOT
                } else {
                    entries.get(up).map_or(Ino::ROOT, |x| x.ino)
                };
                out.push((node.ino, p));
            }
        }
        out
    }
    fn btrfs_names(&self, ino: Ino, at: usize) -> Vec<(Ino, String)> {
        let entries = self.btrfs_namespace_at(at);
        let mut out: Vec<(Ino, String)> = entries
            .iter()
            .filter(|(_, n)| n.ino == ino && n.kind == Kind::File)
            .filter_map(|(path, _)| {
                let up = parent(path);
                let d =
                    if up.is_empty() { Some(Ino::ROOT) } else { entries.get(up).map(|n| n.ino) };
                d.map(|d| (d, name(path).to_string()))
            })
            .collect();
        out.sort();
        out
    }
    fn btrfs_above(&self, names: &[(Ino, String)], at: usize) -> BTreeSet<Ino> {
        let entries = self.btrfs_namespace_at(at);
        let path_of = |d: Ino| {
            entries.iter().find(|(_, n)| n.ino == d && n.kind == Kind::Dir).map(|(p, _)| p.clone())
        };
        let mut out = BTreeSet::new();
        for (d, _) in names {
            let mut at = if *d == Ino::ROOT { None } else { path_of(*d) };
            while let Some(p) = at {
                if let Some(n) = entries.get(&p) {
                    out.insert(n.ino);
                }
                let up = parent(&p);
                at = (!up.is_empty()).then(|| up.to_string());
            }
        }
        out
    }
    fn btrfs_namespace_at(&self, cut: usize) -> BTreeMap<String, crate::run::Node> {
        let mut tree = Tree::default();
        for (i, ch) in &self.run.changes {
            if *i < cut {
                ch.apply(&mut tree);
            }
        }
        tree.entries
    }
    fn btrfs_synced(&self) -> Vec<usize> {
        let as_is = !planted!(BtrfsLogsFilesByChange);
        let changes = &self.run.changes;
        let moved_in = |dir: Ino, f: Ino, at: usize| {
            changes.iter().any(|(j, ch)| {
                *j < at
                    && matches!(
                        ch, Change::Rename { from_parent, to_parent, node, .. } if
                        node.ino == f && * to_parent == dir && * from_parent != dir
                    )
            })
        };
        let as_is_edits = |s: &SyncShape, k: usize| {
            as_is
                && self.btrfs_dir_files(s.ino, s.at).iter().any(|(_, f)| {
                    moved_in(s.ino, *f, s.at) && self.btrfs_edits(s.ino, *f, s.at).contains(&k)
                })
        };
        let logs = |s: &SyncShape, k: usize, (i, ch): &(usize, Change)| {
            *i < s.at
                && ((ch.ino() == s.ino && (s.dir || !as_is))
                    || (s.dir && ch.dirs().contains(&s.ino) && !as_is_edits(s, k)))
        };
        let changes = &self.run.changes;
        (0..changes.len())
            .filter(|k| self.run.syncs.iter().any(|s| logs(s, *k, &changes[*k])))
            .collect()
    }
    fn btrfs_close(&self, cut: usize, seeds: Vec<usize>) -> BTreeSet<usize> {
        let changes = &self.run.changes;
        let committed = |d: Ino| {
            d == Ino::ROOT
                || changes.iter().any(|(i, ch)| {
                    *i < cut && matches!(ch, Change::Add { node, .. } if node.ino == d)
                })
        };
        let mut work = seeds;
        let mut logged = BTreeSet::new();
        while let Some(k) = work.pop() {
            if !logged.insert(k) || planted!(BtrfsLogsAlone) {
                continue;
            }
            let above: BTreeSet<Ino> =
                self.run.above[k].iter().copied().filter(|d| !committed(*d)).collect();
            work.extend((0..k).filter(|j| decides(&changes[*j].1, &changes[k].1, &above)));
        }
        logged
    }
    fn btrfs_open_writebacks(&self, cut: usize) -> Vec<usize> {
        let mut pending: BTreeSet<Ino> = BTreeSet::new();
        let mut out = Vec::new();
        for i in 0..self.run.len {
            if let Some((_, f, true)) = self.run.data_changes.iter().find(|(j, _, _)| *j == i)
                && i < cut
            {
                pending.insert(*f);
            }
            if let Some(s) = self.run.syncs.iter().find(|s| s.at == i && !s.dir)
                && pending.remove(&s.ino)
                && i >= cut
            {
                out.push(i);
            }
        }
        out
    }
    fn btrfs_cuts(&self) -> Vec<(usize, Tree)> {
        let mut out = Vec::new();
        for cut in 0..=self.run.len {
            let open = self.btrfs_open_writebacks(cut);
            let mut trees = BTreeSet::new();
            debug_assert!(open.len() < 20, "{} files with writes open at a commit", open.len());
            for mask in 0..1u64 << open.len() {
                let late: BTreeSet<usize> = open
                    .iter()
                    .enumerate()
                    .filter(|(b, _)| mask >> b & 1 == 1)
                    .map(|(_, i)| *i)
                    .collect();
                let Some((logged, placed)) = self.btrfs_logged(cut, &late) else { continue };
                let mut tree = Tree::default();
                for (k, (i, ch)) in self.run.changes.iter().enumerate() {
                    if *i < cut || logged.contains(&k) {
                        let applied = ch.apply(&mut tree);
                        debug_assert!(applied || planted!(BtrfsLogsAlone), "{ch:?} replays");
                    }
                }
                for (f, (all, names, at)) in &placed {
                    let file = crate::run::Node { kind: Kind::File, ino: *f };
                    if *all {
                        tree.entries.retain(|_, n| *n != file);
                    }
                    for (d, n) in names {
                        let Some(path) = tree.entry_path(*d, n) else { continue };
                        let then = self.btrfs_namespace_at(*at);
                        if let Some(x) = tree
                            .entries
                            .get(&path)
                            .copied()
                            .filter(|x| *x != file && !placed.contains_key(&x.ino))
                        {
                            let now: Vec<String> = then
                                .iter()
                                .filter(|(_, m)| **m == x)
                                .map(|(p, _)| p.clone())
                                .collect();
                            for p in now {
                                let up = parent(&p);
                                let pino = if up.is_empty() {
                                    Some(Ino::ROOT)
                                } else {
                                    then.get(up).map(|m| m.ino)
                                };
                                let Some(to) = pino.and_then(|i| tree.entry_path(i, name(&p)))
                                else {
                                    continue;
                                };
                                if to == path || tree.entries.contains_key(&to) {
                                    continue;
                                }
                                if x.kind == Kind::Dir {
                                    tree.move_subtree(&path, &to);
                                } else {
                                    tree.entries.insert(to, x);
                                }
                            }
                            if x.kind == Kind::Dir {
                                let below = format!("{path}/");
                                tree.entries.retain(|k, _| !k.starts_with(&below));
                            }
                        }
                        tree.entries.insert(path, file);
                    }
                }
                trees.insert(tree);
            }
            out.extend(trees.into_iter().map(|t| (cut, t)));
        }
        out
    }
    fn btrfs_sizes(&self, tree: &Tree, cut: usize) -> BTreeMap<Ino, Vec<Shape>> {
        let (_, files) = tree.shape();
        files
            .keys()
            .map(|ino| {
                let d = self.data(*ino);
                let mut size = d.synced_size;
                let mut writes = Vec::new();
                let since = d.sizes.iter().filter(|c| c.at > d.last_sync && c.at < cut);
                for c in since.filter(|c| !c.allocated) {
                    if c.by_write {
                        writes.push(c.size);
                    } else {
                        size = c.size;
                        writes.clear();
                    }
                }
                let page = self.run.geometry.page();
                let writes: Vec<(u64, u64)> = writes
                    .into_iter()
                    .filter_map(|w| Some((w, w.checked_sub(1)? / page)))
                    .filter(|(_, p)| d.pages.contains_key(p))
                    .collect();
                let alone = |j: usize| {
                    !writes[j..].iter().any(|(_, p)| writes[..j].iter().any(|w| w.1 == *p))
                };
                let shapes = (0..=writes.len()).filter(|j| alone(*j)).map(|j| {
                    let size = if j == 0 { size } else { writes[j - 1].0 };
                    let written = writes[..j].iter().map(|(_, p)| *p).collect();
                    let unwritten = writes[j..].iter().map(|(_, p)| *p).collect();
                    Shape { size, shrinks: Vec::new(), commit: Some(cut), written, unwritten }
                });
                (*ino, shapes.collect())
            })
            .collect()
    }
    fn strict_forced(&self, k: usize) -> bool {
        if planted!(IgnoreDirSyncs) {
            return false;
        }
        let (i, ch) = &self.run.changes[k];
        let dirs = ch.dirs();
        self.run.dir_syncs.iter().any(|(j, dir)| j > i && dirs.contains(dir))
    }
    fn strict_sizes(&self, d: &Data) -> BTreeSet<u64> {
        let since = d.sizes.iter().filter(|c| c.at > d.last_sync).map(|c| c.size);
        std::iter::once(d.synced_size).chain(since).collect()
    }
    fn strict_trees(&self, limit: usize) -> Result<BTreeSet<Tree>, Error> {
        let n = self.run.changes.len();
        let open: Vec<usize> = (0..n).filter(|k| !self.strict_forced(*k)).collect();
        if open.len() > MAX_OPEN_CHANGES || (1usize << open.len()) > limit.max(1) {
            return Err(Error::TooMany { limit });
        }
        let mut trees = BTreeSet::new();
        for mask in 0..(1u64 << open.len()) {
            let lost: BTreeSet<usize> = open
                .iter()
                .enumerate()
                .filter(|(b, _)| mask >> b & 1 == 1)
                .map(|(_, k)| *k)
                .collect();
            let mut tree = Tree::default();
            let valid = (0..n)
                .filter(|k| !lost.contains(k))
                .all(|k| self.run.changes[k].1.apply(&mut tree));
            if valid {
                trees.insert(tree);
            }
        }
        Ok(trees)
    }
    fn check_contents(&self, ino: Ino, shape: &Shape, bytes: &[u8]) -> bool {
        let d = self.data(ino);
        let g = self.run.geometry;
        if bytes.len() as u64 != shape.size {
            return false;
        }
        let mut start = 0;
        while start < shape.size {
            let end = (start + unit(g, shape)).min(shape.size);
            let here = &bytes[index(start)..index(end)];
            let options = sector_options(d, g, shape, start, end);
            let exposed = planted!(Ext4ExposesOnlyWritten)
                && d.is_changed(start / g.page())
                && end > d.synced_size;
            let cache: Vec<u8> = (start..end).map(|i| d.cache_byte(i)).collect();
            if !options.contains(here) || (exposed && here != cache.as_slice()) {
                return false;
            }
            start = end;
        }
        true
    }
    fn matches(&self, tree: &Tree, image: &Image, ok: impl Fn(Ino, &[u8]) -> bool) -> bool {
        let (dirs, files) = tree.shape();
        if dirs != image.dirs || files.len() != image.files.len() {
            return false;
        }
        files.iter().all(|(ino, names)| image.files.get(names).is_some_and(|b| ok(*ino, b)))
    }
}
fn unit(g: Geometry, shape: &Shape) -> u64 {
    if shape.commit.is_some() && !planted!(BtrfsTearsPages) { g.page() } else { g.sector() }
}
fn sector_options(d: &Data, g: Geometry, shape: &Shape, start: u64, end: u64) -> BTreeSet<Vec<u8>> {
    let p = start / g.page();
    let (lo, hi) = (index(start - p * g.page()), index(end - p * g.page()));
    match (d.pages.get(&p), shape.commit) {
        (None, _) => BTreeSet::from([(start..end).map(|i| d.disk_byte(i)).collect()]),
        (Some(h), Some(cut)) => {
            let cache = h.since.last().filter(|v| v.at < cut);
            if shape.written.contains(&p) && !h.since.is_empty() {
                return cache.map(|v| v.bytes[lo..hi].to_vec()).into_iter().collect();
            }
            if shape.unwritten.contains(&p) {
                return h.disk.iter().map(|v| v.bytes[lo..hi].to_vec()).collect();
            }
            h.disk.iter().chain(cache).map(|v| v.bytes[lo..hi].to_vec()).collect()
        }
        (Some(h), None) => h.versions(shape.floor(p)).map(|v| v[lo..hi].to_vec()).collect(),
    }
}
fn decides(j: &Change, k: &Change, above: &BTreeSet<Ino>) -> bool {
    let theirs = j.entries();
    k.entries().iter().any(|e| theirs.contains(e))
        || above.contains(&j.ino())
        || k.emptied().is_some_and(|d| j.dirs().contains(&d))
        || matches!(k, Change::Link { ino, .. } if j.ino() == * ino)
}
fn enumerate_contents(
    d: &Data,
    g: Geometry,
    shape: &Shape,
    limit: usize,
) -> Result<BTreeSet<Vec<u8>>, Error> {
    let mut out: Vec<Vec<u8>> = vec![Vec::new()];
    let mut start = 0;
    while start < shape.size {
        let end = (start + unit(g, shape)).min(shape.size);
        let mut options: Vec<Vec<u8>> =
            sector_options(d, g, shape, start, end).into_iter().collect();
        if planted!(EnumerationKeepsEveryPage) && d.is_changed(start / g.page()) {
            options = vec![(start..end).map(|i| d.cache_byte(i)).collect()];
        }
        if out.len() * options.len() > limit {
            return Err(Error::TooMany { limit });
        }
        out = out
            .iter()
            .flat_map(|prefix| options.iter().map(move |o| [prefix.as_slice(), o].concat()))
            .collect();
        start = end;
    }
    Ok(out.into_iter().collect())
}
fn index(i: u64) -> usize {
    usize::try_from(i).unwrap_or(usize::MAX)
}
fn add_images(
    out: &mut BTreeSet<Image>,
    tree: &Tree,
    sizes: &BTreeMap<Ino, Vec<Shape>>,
    contents: &mut impl FnMut(Ino, &Shape) -> Result<BTreeSet<Vec<u8>>, Error>,
    limit: usize,
) -> Result<(), Error> {
    let (dirs, files) = tree.shape();
    let mut partial = vec![Image { dirs, files: BTreeMap::new() }];
    for (ino, names) in files {
        let mut options = BTreeSet::new();
        for shape in &sizes[&ino] {
            options.extend(contents(ino, shape)?);
        }
        if partial.len() * options.len() > limit {
            return Err(Error::TooMany { limit });
        }
        let mut next = Vec::with_capacity(partial.len() * options.len());
        for img in &partial {
            for bytes in &options {
                let mut img = img.clone();
                img.files.insert(names.clone(), bytes.clone());
                next.push(img);
            }
        }
        partial = next;
    }
    out.extend(partial);
    if out.len() > limit {
        return Err(Error::TooMany { limit });
    }
    Ok(())
}
struct StrictSearch<'a> {
    model: &'a Model,
    image: &'a Image,
    want: BTreeMap<String, bool>,
    last_edit: BTreeMap<&'a str, usize>,
    dead: BTreeSet<(usize, Tree)>,
}
impl<'a> StrictSearch<'a> {
    fn new(model: &'a Model, image: &'a Image) -> StrictSearch<'a> {
        let mut last_edit = BTreeMap::new();
        for (k, (_, ch)) in model.run.changes.iter().enumerate() {
            for (_, n) in ch.entries() {
                last_edit.insert(n, k);
            }
        }
        StrictSearch { model, image, want: image.paths(), last_edit, dead: BTreeSet::new() }
    }
    fn run(mut self) -> bool {
        self.search(0, Tree::default())
    }
    fn search(&mut self, k: usize, tree: Tree) -> bool {
        if !self.can_still_match(k, &tree) {
            return false;
        }
        let changes = &self.model.run.changes;
        if k == changes.len() {
            return self.model.matches(&tree, self.image, |ino, bytes| {
                let d = self.model.data(ino);
                let size = bytes.len() as u64;
                self.model.strict_sizes(d).contains(&size)
                    && self.model.check_contents(ino, &Shape::sized(size), bytes)
            });
        }
        if self.dead.contains(&(k, tree.clone())) {
            return false;
        }
        let mut kept = tree.clone();
        let found = (changes[k].1.apply(&mut kept) && self.search(k + 1, kept))
            || (!self.model.strict_forced(k) && self.search(k + 1, tree.clone()));
        if !found {
            self.dead.insert((k, tree));
        }
        found
    }
    fn can_still_match(&self, k: usize, tree: &Tree) -> bool {
        let editable = |path: &str| {
            let mut p = path;
            while !p.is_empty() {
                if self.last_edit.get(name(p)).is_some_and(|last| *last >= k) {
                    return true;
                }
                if planted!(SearchIgnoresAncestors) {
                    return false;
                }
                p = parent(p);
            }
            false
        };
        let kind = |path: &str| tree.get(path).map(|n| n.kind == Kind::Dir);
        let differs = |path: &str| kind(path) != self.want.get(path).copied();
        let mut paths =
            tree.entries.keys().map(String::as_str).chain(self.want.keys().map(String::as_str));
        paths.all(|p| !differs(p) || editable(p))
    }
}
