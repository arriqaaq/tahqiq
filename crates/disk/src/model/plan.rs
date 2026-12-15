use super::PAGE;
use super::event::{ExistingEntry, FsEvent};
use super::state::{Inode, Kind, Page, SizeOp, StableModel};
use random::Choices;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use types::{FsOpKind, FsProfile};
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CrashPlan {
    pub profile: FsProfile,
    pub sector: u32,
    pub at: u64,
    #[serde(default)]
    pub trail: u64,
    pub shape: CrashShape,
    pub undone: Vec<u64>,
    pub files: Vec<FilePlan>,
    #[serde(default)]
    pub placed: Vec<(Inode, LoggedNames)>,
}
pub type LoggedNames = (bool, Vec<(Inode, String)>);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CrashShape {
    Prefix,
    PrefixWithHole,
    NearDurable,
    NearPresent,
    Independent { percent: u8 },
}
impl CrashShape {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            CrashShape::Prefix => "prefix",
            CrashShape::PrefixWithHole => "prefix-with-hole",
            CrashShape::NearDurable => "near-durable",
            CrashShape::NearPresent => "near-present",
            CrashShape::Independent { .. } => "independent",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ShapeKind {
    Prefix,
    PrefixWithHole,
    NearDurable,
    NearPresent,
    Independent,
}
impl ShapeKind {
    pub const ALL: [ShapeKind; 5] = [
        ShapeKind::Prefix,
        ShapeKind::PrefixWithHole,
        ShapeKind::NearDurable,
        ShapeKind::NearPresent,
        ShapeKind::Independent,
    ];
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            ShapeKind::Prefix => "prefix",
            ShapeKind::PrefixWithHole => "prefix-with-hole",
            ShapeKind::NearDurable => "near-durable",
            ShapeKind::NearPresent => "near-present",
            ShapeKind::Independent => "independent",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Shapes(u8);
impl Default for Shapes {
    fn default() -> Shapes {
        Shapes::ALL
    }
}
impl Shapes {
    pub const ALL: Shapes = Shapes(0b1_1111);
    pub fn from_names<S: AsRef<str>>(names: &[S]) -> Result<Shapes, String> {
        let mut bits = 0u8;
        for n in names {
            let n = n.as_ref();
            let i = ShapeKind::ALL.iter().position(|k| k.name() == n).ok_or_else(|| {
                let all: Vec<&str> = ShapeKind::ALL.iter().map(|k| k.name()).collect();
                format!("no crash shape {n:?}: one of {all:?}")
            })?;
            bits |= 1 << i;
        }
        if bits == 0 {
            return Err("no crash shape named: name at least one, or leave shapes out".into());
        }
        Ok(Shapes(bits))
    }
    #[must_use]
    pub fn kinds(self) -> Vec<ShapeKind> {
        ShapeKind::ALL
            .iter()
            .enumerate()
            .filter(|(i, _)| self.0 & (1 << i) != 0)
            .map(|(_, k)| *k)
            .collect()
    }
    #[must_use]
    pub fn names(self) -> Vec<&'static str> {
        self.kinds().into_iter().map(ShapeKind::name).collect()
    }
}
impl Serialize for Shapes {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.names().serialize(s)
    }
}
impl<'de> Deserialize<'de> for Shapes {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Shapes, D::Error> {
        let names = Vec::<String>::deserialize(d)?;
        Shapes::from_names(&names).map_err(serde::de::Error::custom)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashRecord {
    pub plan: CrashPlan,
    #[serde(default)]
    pub choices: Option<CrashChoices>,
    #[serde(default)]
    pub planning: Option<super::Planning>,
    pub report: CrashReport,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Unsynced {
    Page { file: Inode, page: u64 },
    Meta { seq: u64 },
    Size { seq: u64 },
    Writeback { file: Inode, event: u64 },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashChoices {
    pub shape: CrashShape,
    pub keep: BTreeSet<Unsynced>,
    pub tears: BTreeMap<(Inode, u64), Vec<bool>>,
    #[serde(default)]
    pub older: BTreeMap<(Inode, u64), Vec<u32>>,
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FilePlan {
    pub file: Inode,
    pub size: u64,
    pub pages: Vec<PagePlan>,
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PagePlan {
    pub page: u64,
    pub fate: PageFate,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub older: Vec<u32>,
}
impl PagePlan {
    #[must_use]
    pub fn older_of(&self, i: usize) -> u32 {
        self.older.get(i).copied().unwrap_or(0)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PageFate {
    Kept,
    Lost,
    Failed,
    Torn { kept: Vec<bool> },
}
impl PageFate {
    #[must_use]
    pub fn keeps_sector(&self, i: usize) -> bool {
        match self {
            PageFate::Kept => true,
            PageFate::Lost | PageFate::Failed => false,
            PageFate::Torn { kept } => kept.get(i).copied().unwrap_or(false),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    pub entries: BTreeMap<String, ImageEntry>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageEntry {
    Dir { dir: Inode },
    File { file: Inode, size: u64 },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashReport {
    pub profile: FsProfile,
    pub sector: u32,
    pub shape: CrashShape,
    pub undone: Vec<UndoneOp>,
    pub files: Vec<FileReport>,
    pub pages_kept: u64,
    pub pages_lost: u64,
    pub pages_torn: u64,
    pub pages_failed: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoneOp {
    pub seq: u64,
    pub op: FsOpKind,
    pub path: String,
    pub to: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileReport {
    pub file: Inode,
    pub before: Vec<String>,
    pub after: Vec<String>,
    pub size: u64,
    pub synced_size: u64,
    pub image_size: u64,
    pub kept: Vec<u64>,
    pub lost: Vec<u64>,
    pub torn: Vec<u64>,
    pub failed: Vec<u64>,
    #[serde(default)]
    pub between: Vec<u64>,
}
impl StableModel {
    #[must_use]
    pub fn plan_crash(&self, fs: FsProfile, sector: u32, rng: &mut Choices) -> CrashPlan {
        let choices = self.draw_crash(fs, sector, rng);
        self.plan_with(fs, sector, &choices)
    }
    #[must_use]
    pub fn draw_crash(&self, fs: FsProfile, sector: u32, rng: &mut Choices) -> CrashChoices {
        self.draw_crash_among(fs, sector, Shapes::ALL, rng)
    }
    #[must_use]
    pub fn draw_crash_among(
        &self,
        fs: FsProfile,
        sector: u32,
        shapes: Shapes,
        rng: &mut Choices,
    ) -> CrashChoices {
        let kinds = shapes.kinds();
        assert!(!kinds.is_empty(), "a crash needs a shape to draw");
        let shape = match kinds[rng.choose(kinds.len() as u64) as usize] {
            ShapeKind::Prefix => CrashShape::Prefix,
            ShapeKind::PrefixWithHole => CrashShape::PrefixWithHole,
            ShapeKind::NearDurable => CrashShape::NearDurable,
            ShapeKind::NearPresent => CrashShape::NearPresent,
            ShapeKind::Independent => {
                CrashShape::Independent { percent: [10, 50, 90][rng.choose(3) as usize] }
            }
        };
        self.draw_crash_shaped(fs, sector, shape, rng)
    }
    #[must_use]
    pub fn draw_crash_shaped(
        &self,
        fs: FsProfile,
        sector: u32,
        shape: CrashShape,
        rng: &mut Choices,
    ) -> CrashChoices {
        let sectors = sectors_of(sector);
        let changes = self.unsynced(fs);
        let (keep, boundary) = self.candidate(fs, shape, &changes, rng);
        let mut tears = BTreeMap::new();
        for c in self.pages_in_order() {
            let at_edge = match shape {
                CrashShape::Independent { .. } => !keep.contains(&c),
                _ => boundary.contains(&c),
            };
            if at_edge
                && rng.chance(0.5)
                && let Unsynced::Page { file, page } = c
            {
                tears.insert((file, page), (0..sectors).map(|_| rng.chance(0.5)).collect());
            }
        }
        let mut older = BTreeMap::new();
        for (id, st) in &self.files {
            for (p, page) in &st.pages {
                let n = page.older();
                if n > 1 && rng.chance(0.5) {
                    let v = (0..sectors).map(|_| rng.choose(n as u64) as u32).collect();
                    older.insert((*id, *p), v);
                }
            }
        }
        CrashChoices { shape, keep, tears, older }
    }
    #[must_use]
    pub fn plan_with(&self, fs: FsProfile, sector: u32, choices: &CrashChoices) -> CrashPlan {
        let sectors = sectors_of(sector);
        let keep = &choices.keep;
        let changes = self.unsynced(fs);
        let mut placed = Vec::new();
        let (undone, cut) = match fs {
            FsProfile::Durable => (Vec::new(), u64::MAX),
            FsProfile::Ext4Ordered => {
                let cut = changes
                    .iter()
                    .filter(|c| !keep.contains(c))
                    .find_map(|c| match c {
                        Unsynced::Meta { seq } => Some(*seq),
                        Unsynced::Page { .. }
                        | Unsynced::Size { .. }
                        | Unsynced::Writeback { .. } => None,
                    })
                    .unwrap_or(self.next_seq);
                (self.names.iter().filter(|o| o.seq >= cut).map(|o| o.seq).collect(), cut)
            }
            FsProfile::Btrfs => {
                let cut = changes
                    .iter()
                    .find(|c| !keep.contains(c) && matches!(c, Unsynced::Meta { .. }))
                    .map_or(self.next_seq, |c| match c {
                        Unsynced::Meta { seq } => *seq,
                        Unsynced::Page { .. }
                        | Unsynced::Size { .. }
                        | Unsynced::Writeback { .. } => self.next_seq,
                    });
                let (cut, kept, logged_as_is) = self.btrfs_kept(cut, keep);
                placed = logged_as_is;
                let undone = self.names.iter().filter(|o| !kept.contains(&o.seq));
                (undone.map(|o| o.seq).collect(), cut)
            }
            FsProfile::Strict => {
                let pending: BTreeSet<u64> = self.names.iter().map(|o| o.seq).collect();
                let mut kept = BTreeSet::new();
                let mut undone = Vec::new();
                for op in &self.names {
                    let can = op.deps.iter().all(|d| kept.contains(d) || !pending.contains(d));
                    if op.dir_synced || (can && keep.contains(&Unsynced::Meta { seq: op.seq })) {
                        kept.insert(op.seq);
                    } else {
                        undone.push(op.seq);
                    }
                }
                (undone, u64::MAX)
            }
        };
        let resized: BTreeSet<Inode> = self.sizes.iter().map(|s| s.file).collect();
        let mut files = Vec::new();
        for (id, st) in &self.files {
            let shrinks: Vec<(u64, u64)> = match fs {
                FsProfile::Ext4Ordered => self
                    .sizes
                    .iter()
                    .filter(|s| s.file == *id && s.shrinks && s.seq < cut)
                    .map(|s| (s.size / PAGE, s.event))
                    .collect(),
                FsProfile::Strict | FsProfile::Durable | FsProfile::Btrfs => Vec::new(),
            };
            let plans: Vec<PagePlan> = st
                .pages
                .iter()
                .map(|(p, page)| {
                    if fs == FsProfile::Btrfs {
                        return self.btrfs_page(*id, *p, page, choices, cut, sectors);
                    }
                    let mut kept: Vec<bool> = if page.failed {
                        vec![false; sectors]
                    } else if let Some(kept) = choices.tears.get(&(*id, *p)) {
                        assert_eq!(kept.len(), sectors, "a tear needs one flag per sector");
                        kept.clone()
                    } else {
                        vec![keep.contains(&Unsynced::Page { file: *id, page: *p }); sectors]
                    };
                    let n = page.older();
                    let first = shrinks
                        .iter()
                        .filter(|(from, _)| *p >= *from)
                        .map(|(_, event)| page.first_after(*event))
                        .max()
                        .unwrap_or(0);
                    let drawn = choices.older.get(&(*id, *p));
                    let mut older: Vec<u32> = (0..sectors)
                        .map(|i| {
                            let c = drawn.and_then(|d| d.get(i)).map_or(0, |c| *c as usize);
                            if c >= first {
                                c
                            } else if first < n {
                                first
                            } else {
                                kept[i] = true;
                                0
                            }
                        })
                        .map(|c| c as u32)
                        .collect();
                    for (i, k) in kept.iter().enumerate() {
                        if *k {
                            older[i] = 0;
                        }
                    }
                    if older.iter().all(|c| *c == 0) {
                        older.clear();
                    }
                    let fate = if page.failed {
                        PageFate::Failed
                    } else if kept.iter().all(|k| *k) {
                        PageFate::Kept
                    } else if kept.iter().all(|k| !*k) {
                        PageFate::Lost
                    } else {
                        PageFate::Torn { kept }
                    };
                    PagePlan { page: *p, fate, older }
                })
                .collect();
            if plans.is_empty() && st.size == st.synced_size && !resized.contains(id) {
                continue;
            }
            let size = match fs {
                FsProfile::Durable => st.size,
                FsProfile::Btrfs => {
                    let fate = |p: u64| plans.iter().find(|pp| pp.page == p).map(|pp| &pp.fate);
                    let mut size = st.synced_size;
                    let mut stopped = false;
                    for s in self.sizes.iter().filter(|s| s.file == *id) {
                        if s.op == FsOpKind::Truncate {
                            if s.seq < cut {
                                size = s.size;
                                stopped = false;
                            }
                        } else if !s.journaled
                            && !stopped
                            && s.size
                                .checked_sub(1)
                                .is_some_and(|b| st.pages.contains_key(&(b / PAGE)))
                        {
                            let page = s.size.checked_sub(1).map(|b| b / PAGE);
                            let written = match page.and_then(fate) {
                                Some(PageFate::Kept) => s.seq <= cut,
                                Some(PageFate::Failed) => {
                                    s.seq < cut && keep.contains(&Unsynced::Size { seq: s.seq })
                                }
                                _ => false,
                            };
                            if written {
                                size = s.size;
                            } else {
                                stopped = true;
                            }
                        }
                    }
                    size
                }
                FsProfile::Strict => match self.sizes.iter().rev().find(|s| s.file == *id) {
                    Some(last) if !keep.contains(&Unsynced::Meta { seq: last.seq }) => {
                        st.synced_size
                    }
                    _ => st.size,
                },
                FsProfile::Ext4Ordered => {
                    let mut size = st.synced_size;
                    for s in self.sizes.iter().filter(|s| s.file == *id && s.seq < cut) {
                        let applies = s.journaled || keep.contains(&Unsynced::Size { seq: s.seq });
                        if applies {
                            size = s.size;
                        }
                    }
                    size
                }
            };
            files.push(FilePlan { file: *id, size, pages: plans });
        }
        CrashPlan {
            profile: fs,
            sector,
            at: self.events,
            trail: self.trail.value(),
            shape: choices.shape,
            undone,
            files,
            placed,
        }
    }
    #[must_use]
    pub fn older_versions(&self, file: Inode, page: u64) -> usize {
        self.files
            .get(&file)
            .and_then(|st| st.pages.get(&page))
            .map_or(0, super::state::Page::older)
    }
    #[must_use]
    pub fn older_version(&self, file: Inode, page: u64, c: usize) -> Vec<(usize, Vec<u8>)> {
        match self.files.get(&file).and_then(|st| st.pages.get(&page)) {
            Some(p) if c < p.older() => p.older_runs(c, 0, PAGE as usize),
            _ => Vec::new(),
        }
    }
    #[must_use]
    pub fn drawable(&self, fs: FsProfile, sector: u32, choices: &CrashChoices) -> bool {
        let changes = self.unsynced(fs);
        let keep = &choices.keep;
        let torn: BTreeSet<Unsynced> =
            choices.tears.keys().map(|&(file, page)| Unsynced::Page { file, page }).collect();
        let older_ok = choices.older.iter().all(|((file, p), v)| {
            let page = self.files.get(file).and_then(|st| st.pages.get(p));
            page.is_some_and(|page| {
                v.len() == sectors_of(sector) && v.iter().all(|c| (*c as usize) < page.older())
            })
        });
        let well_formed = keep.iter().all(|c| changes.contains(c))
            && torn.iter().all(|c| changes.contains(c))
            && choices.tears.values().all(|t| t.len() == sectors_of(sector))
            && older_ok;
        if !well_formed {
            return false;
        }
        let prefix_of = |i: usize| changes[..i].iter().copied().collect::<BTreeSet<_>>();
        match choices.shape {
            CrashShape::Prefix => (0..=changes.len())
                .any(|i| *keep == prefix_of(i) && torn.iter().all(|c| changes.get(i) == Some(c))),
            CrashShape::PrefixWithHole => {
                if changes.is_empty() {
                    return keep.is_empty() && torn.is_empty();
                }
                (1..=changes.len()).any(|i| {
                    (0..i).any(|j| {
                        let mut k = prefix_of(i);
                        k.remove(&changes[j]);
                        *keep == k && torn.iter().all(|c| *c == changes[j])
                    })
                })
            }
            CrashShape::NearDurable => {
                torn.is_subset(keep)
                    && keep.len() <= 2
                    && self.built_one_by_one(fs, keep, &changes, true)
            }
            CrashShape::NearPresent => {
                let omitted: BTreeSet<Unsynced> =
                    changes.iter().filter(|c| !keep.contains(c)).copied().collect();
                torn.is_subset(&omitted)
                    && omitted.len() <= 2
                    && self.built_one_by_one(fs, &omitted, &changes, false)
            }
            CrashShape::Independent { percent } => {
                let metas: Vec<Unsynced> = changes
                    .iter()
                    .filter(|c| matches!(c, Unsynced::Meta { .. }))
                    .copied()
                    .collect();
                let metas_ok = !matches!(fs, FsProfile::Ext4Ordered | FsProfile::Btrfs)
                    || (0..=metas.len()).any(|i| {
                        metas.iter().enumerate().all(|(j, m)| keep.contains(m) == (j < i))
                    });
                [10, 50, 90].contains(&percent) && metas_ok && torn.is_disjoint(keep)
            }
        }
    }
    fn built_one_by_one(
        &self,
        fs: FsProfile,
        set: &BTreeSet<Unsynced>,
        changes: &[Unsynced],
        adding: bool,
    ) -> bool {
        let all: BTreeSet<Unsynced> = changes.iter().copied().collect();
        let start = if adding { BTreeSet::new() } else { all.clone() };
        let allowed = |keep: &BTreeSet<Unsynced>, c: Unsynced| {
            if adding {
                !keep.contains(&c) && self.keeps_alone(fs, c, keep, changes)
            } else {
                keep.contains(&c) && self.loses_alone(fs, c, keep, changes)
            }
        };
        let step = |keep: &BTreeSet<Unsynced>, c: Unsynced| {
            let mut k = keep.clone();
            if adding {
                k.insert(c);
            } else {
                k.remove(&c);
            }
            k
        };
        let none_left = |keep: &BTreeSet<Unsynced>| changes.iter().all(|c| !allowed(keep, *c));
        let items: Vec<Unsynced> = set.iter().copied().collect();
        match items.as_slice() {
            [] => none_left(&start),
            [a] => allowed(&start, *a),
            [a, b] => [(*a, *b), (*b, *a)]
                .into_iter()
                .any(|(x, y)| allowed(&start, x) && allowed(&step(&start, x), y)),
            _ => false,
        }
    }
    fn btrfs_page(
        &self,
        file: Inode,
        p: u64,
        page: &Page,
        choices: &CrashChoices,
        cut: u64,
        sectors: usize,
    ) -> PagePlan {
        let (seq, event) = page.written;
        let truncated = || {
            self.sizes.iter().any(|s| {
                s.seq == seq && s.event == event && s.file == file && s.op == FsOpKind::Truncate
            })
        };
        let before = seq < cut || (seq == cut && !truncated());
        let kept = choices.keep.contains(&Unsynced::Page { file, page: p });
        if !page.failed && kept && before {
            return PagePlan { page: p, fate: PageFate::Kept, older: Vec::new() };
        }
        let fate = if page.failed { PageFate::Failed } else { PageFate::Lost };
        let c = choices.older.get(&(file, p)).and_then(|d| d.first()).copied().unwrap_or(0);
        let c = if c as usize <= page.bases.len() { c } else { 0 };
        let older = if c == 0 { Vec::new() } else { vec![c; sectors] };
        PagePlan { page: p, fate, older }
    }
    fn pages_in_order(&self) -> Vec<Unsynced> {
        self.files
            .iter()
            .flat_map(|(id, st)| {
                st.pages
                    .iter()
                    .filter(|(_, p)| !p.failed)
                    .map(|(p, _)| Unsynced::Page { file: *id, page: *p })
            })
            .collect()
    }
    #[must_use]
    pub fn unsynced(&self, fs: FsProfile) -> Vec<Unsynced> {
        let mut out: Vec<((u64, u8, u64), Unsynced)> = Vec::new();
        for (id, st) in &self.files {
            for (p, page) in &st.pages {
                if !page.failed {
                    out.push((
                        (page.written.0, 0, page.written.1),
                        Unsynced::Page { file: *id, page: *p },
                    ));
                }
            }
        }
        if fs == FsProfile::Ext4Ordered {
            for s in self.sizes.iter().filter(|s| !s.journaled) {
                out.push(((s.seq, 1, 0), Unsynced::Size { seq: s.seq }));
            }
        }
        if fs == FsProfile::Btrfs {
            let failed = |s: &SizeOp| {
                let page = s.size.checked_sub(1).map(|b| b / PAGE);
                let st = self.files.get(&s.file);
                page.and_then(|p| st.and_then(|st| st.pages.get(&p))).is_some_and(|p| p.failed)
            };
            for s in self.sizes.iter().filter(|s| s.op != FsOpKind::Truncate && failed(s)) {
                out.push(((s.seq, 1, 0), Unsynced::Size { seq: s.seq }));
            }
        }
        if fs == FsProfile::Btrfs {
            for (at, w) in self.btrfs_writebacks() {
                let Unsynced::Writeback { event, .. } = w else { continue };
                out.push(((at, 2, event), w));
            }
        }
        let meta: Vec<u64> = match fs {
            FsProfile::Durable => Vec::new(),
            FsProfile::Ext4Ordered => self
                .names
                .iter()
                .map(|o| o.seq)
                .chain(self.sizes.iter().filter(|s| s.journaled).map(|s| s.seq))
                .filter(|&s| s >= self.committed)
                .collect(),
            FsProfile::Btrfs => self.btrfs_cuts(),
            FsProfile::Strict => self
                .names
                .iter()
                .filter(|o| !o.dir_synced)
                .map(|o| o.seq)
                .chain(self.sizes.iter().map(|s| s.seq))
                .collect(),
        };
        out.extend(meta.into_iter().map(|seq| ((seq, 1, 0), Unsynced::Meta { seq })));
        out.sort_unstable();
        out.into_iter().map(|(_, c)| c).collect()
    }
    fn candidate(
        &self,
        fs: FsProfile,
        shape: CrashShape,
        changes: &[Unsynced],
        rng: &mut Choices,
    ) -> (BTreeSet<Unsynced>, BTreeSet<Unsynced>) {
        let n = changes.len();
        let mut keep = BTreeSet::new();
        let mut boundary = BTreeSet::new();
        match shape {
            CrashShape::Prefix => {
                let i = rng.choose(n as u64 + 1) as usize;
                keep.extend(changes[..i].iter().copied());
                boundary.extend(changes.get(i).copied());
            }
            CrashShape::PrefixWithHole => {
                if n > 0 {
                    let i = 1 + rng.choose(n as u64) as usize;
                    let j = rng.choose(i as u64) as usize;
                    keep.extend(changes[..i].iter().copied());
                    keep.remove(&changes[j]);
                    boundary.insert(changes[j]);
                }
            }
            CrashShape::NearDurable => {
                for _ in 0..=rng.choose(2) {
                    let can: Vec<Unsynced> = changes
                        .iter()
                        .copied()
                        .filter(|c| !keep.contains(c) && self.keeps_alone(fs, *c, &keep, changes))
                        .collect();
                    if can.is_empty() {
                        break;
                    }
                    let c = can[rng.choose(can.len() as u64) as usize];
                    keep.insert(c);
                    boundary.insert(c);
                }
            }
            CrashShape::NearPresent => {
                keep.extend(changes.iter().copied());
                for _ in 0..=rng.choose(2) {
                    let can: Vec<Unsynced> = changes
                        .iter()
                        .copied()
                        .filter(|c| keep.contains(c) && self.loses_alone(fs, *c, &keep, changes))
                        .collect();
                    if can.is_empty() {
                        break;
                    }
                    let c = can[rng.choose(can.len() as u64) as usize];
                    keep.remove(&c);
                    boundary.insert(c);
                }
            }
            CrashShape::Independent { percent } => {
                let p = f64::from(percent) / 100.0;
                let metas = changes.iter().filter(|c| matches!(c, Unsynced::Meta { .. })).count();
                let prefix = matches!(fs, FsProfile::Ext4Ordered | FsProfile::Btrfs)
                    .then(|| rng.choose(metas as u64 + 1));
                let mut m = 0;
                for c in changes {
                    let k = match (c, prefix) {
                        (Unsynced::Meta { .. }, Some(cut)) => {
                            m += 1;
                            m <= cut
                        }
                        _ => rng.chance(p),
                    };
                    if k {
                        keep.insert(*c);
                    }
                }
            }
        }
        (keep, boundary)
    }
    fn keeps_alone(
        &self,
        fs: FsProfile,
        c: Unsynced,
        keep: &BTreeSet<Unsynced>,
        changes: &[Unsynced],
    ) -> bool {
        let Unsynced::Meta { seq } = c else { return true };
        match fs {
            FsProfile::Durable => true,
            FsProfile::Ext4Ordered | FsProfile::Btrfs => {
                changes.iter().find(|x| matches!(x, Unsynced::Meta { .. }) && !keep.contains(x))
                    == Some(&c)
            }
            FsProfile::Strict => self.names.iter().find(|o| o.seq == seq).is_none_or(|op| {
                op.deps.iter().all(|d| {
                    let dep = Unsynced::Meta { seq: *d };
                    keep.contains(&dep) || !changes.contains(&dep)
                })
            }),
        }
    }
    fn loses_alone(
        &self,
        fs: FsProfile,
        c: Unsynced,
        keep: &BTreeSet<Unsynced>,
        changes: &[Unsynced],
    ) -> bool {
        let Unsynced::Meta { seq } = c else { return true };
        match fs {
            FsProfile::Durable => true,
            FsProfile::Ext4Ordered | FsProfile::Btrfs => {
                changes
                    .iter()
                    .rev()
                    .find(|x| matches!(x, Unsynced::Meta { .. }) && keep.contains(x))
                    == Some(&c)
            }
            FsProfile::Strict => !self.names.iter().any(|o| {
                o.seq != seq
                    && keep.contains(&Unsynced::Meta { seq: o.seq })
                    && o.deps.contains(&seq)
            }),
        }
    }
    #[must_use]
    pub fn fits(&self, plan: &CrashPlan) -> bool {
        plan.at == self.events && plan.trail == self.trail.value()
    }
    pub(crate) fn misfit(&self, plan: &CrashPlan) -> String {
        format!(
            "plan made after {} events with trail {:#x}, model has {} with trail {:#x}",
            plan.at,
            plan.trail,
            self.events,
            self.trail.value()
        )
    }
    #[must_use]
    pub fn image(&self, plan: &CrashPlan) -> Image {
        assert!(self.fits(plan), "{}", self.misfit(plan));
        let undone: BTreeSet<u64> = plan.undone.iter().copied().collect();
        let mut ns = self.base.clone();
        for op in self.names.iter().filter(|o| !undone.contains(&o.seq)) {
            ns.apply(&op.changes, &self.kinds);
        }
        for (file, (all, names)) in &plan.placed {
            if *all {
                for entries in ns.dirs.values_mut() {
                    entries.retain(|_, n| n != file);
                }
            }
            for (d, name) in names {
                if let Some(entries) = ns.dirs.get_mut(d) {
                    entries.insert(name.clone(), *file);
                }
            }
        }
        let sizes: BTreeMap<Inode, u64> = plan.files.iter().map(|f| (f.file, f.size)).collect();
        let entries = ns
            .paths()
            .into_iter()
            .map(|(path, node)| {
                let entry = match self.kinds[&node] {
                    Kind::Dir => ImageEntry::Dir { dir: node },
                    Kind::File => ImageEntry::File {
                        file: node,
                        size: sizes
                            .get(&node)
                            .copied()
                            .unwrap_or_else(|| self.files.get(&node).map_or(0, |f| f.size)),
                    },
                };
                (path, entry)
            })
            .collect();
        Image { entries }
    }
    #[must_use]
    pub fn report(&self, plan: &CrashPlan) -> CrashReport {
        let image = self.image(plan);
        let names_of = |paths: &BTreeMap<String, Inode>, f: Inode| -> Vec<String> {
            paths.iter().filter(|(_, n)| **n == f).map(|(p, _)| p.clone()).collect()
        };
        let current = self.current.paths();
        let mut after: BTreeMap<Inode, Vec<String>> = BTreeMap::new();
        for (path, entry) in &image.entries {
            if let ImageEntry::File { file, .. } = entry {
                after.entry(*file).or_default().push(path.clone());
            }
        }
        let undone: BTreeSet<u64> = plan.undone.iter().copied().collect();
        let mut report = CrashReport {
            profile: plan.profile,
            sector: plan.sector,
            shape: plan.shape,
            undone: self
                .names
                .iter()
                .filter(|o| undone.contains(&o.seq))
                .map(|o| UndoneOp { seq: o.seq, op: o.op, path: o.path.clone(), to: o.to.clone() })
                .collect(),
            files: Vec::new(),
            pages_kept: 0,
            pages_lost: 0,
            pages_torn: 0,
            pages_failed: 0,
        };
        for fp in &plan.files {
            let st = &self.files[&fp.file];
            let mut fr = FileReport {
                file: fp.file,
                before: names_of(&current, fp.file),
                after: after.remove(&fp.file).unwrap_or_default(),
                size: st.size,
                synced_size: st.synced_size,
                image_size: fp.size,
                kept: Vec::new(),
                lost: Vec::new(),
                torn: Vec::new(),
                failed: Vec::new(),
                between: Vec::new(),
            };
            for pp in &fp.pages {
                let (list, count) = match pp.fate {
                    PageFate::Kept => (&mut fr.kept, &mut report.pages_kept),
                    PageFate::Lost => (&mut fr.lost, &mut report.pages_lost),
                    PageFate::Torn { .. } => (&mut fr.torn, &mut report.pages_torn),
                    PageFate::Failed => (&mut fr.failed, &mut report.pages_failed),
                };
                list.push(pp.page);
                *count += 1;
                if !pp.older.is_empty() {
                    fr.between.push(pp.page);
                }
            }
            report.files.push(fr);
        }
        report
    }
    #[must_use]
    pub fn after(&self, plan: &CrashPlan) -> StableModel {
        let image = self.image(plan);
        let mut next = StableModel::new();
        next.trail = self.trail.then(plan);
        let mut first: BTreeMap<Inode, String> = BTreeMap::new();
        for (path, entry) in &image.entries {
            let entry = match entry {
                ImageEntry::Dir { .. } => ExistingEntry::Dir,
                ImageEntry::File { file, size } => match first.get(file) {
                    Some(of) => ExistingEntry::Link { of: of.clone() },
                    None => {
                        first.insert(*file, path.clone());
                        ExistingEntry::File { size: *size }
                    }
                },
            };
            next.record(&FsEvent::Existing { path: path.clone(), entry })
                .expect("an image's entries are a valid tree, parents first");
        }
        next.damage = self.damage_after_crash(plan, &first, &next);
        next.next_damage = self.next_damage;
        next
    }
}
pub(super) fn sectors_of(sector: u32) -> usize {
    assert!(
        sector.is_power_of_two() && u64::from(sector) <= PAGE,
        "sector {sector} must be a power of two no larger than a page"
    );
    (PAGE / u64::from(sector)) as usize
}
