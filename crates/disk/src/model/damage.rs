use super::PAGE;
use super::event::{FsEvent, MetaChange};
use super::plan::CrashPlan;
use super::ranges::Ranges;
use super::state::{ByteRuns, Inode, StableModel};
use std::collections::BTreeMap;
use std::ops::Range;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Changed,
    Unreadable,
    Misread { transient: bool },
    Lost,
    Resized,
    Unopenable,
    Vanished,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Active {
    pub(crate) file: Inode,
    pub(crate) remaining: Ranges,
    pub(crate) rewritten: Ranges,
    pub(crate) kind: Kind,
    pub(crate) path: Option<String>,
    pub(crate) damaged: Vec<(u64, Vec<u8>)>,
}
impl Active {
    fn byte(&self, b: u64) -> Option<u8> {
        self.damaged.iter().find_map(|(start, bytes)| {
            b.checked_sub(*start).and_then(|i| bytes.get(usize::try_from(i).ok()?).copied())
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveDamage {
    pub id: u64,
    pub file: Inode,
    pub path: Option<String>,
    pub remaining: Vec<Range<u64>>,
    pub rewritten: Vec<Range<u64>>,
    pub unreadable: bool,
    pub misread: Option<types::ReadDamage>,
}
pub(crate) enum Before {
    Nothing,
    Truncate(Inode, u64),
    Evict(Inode, Vec<u64>),
    Meta(Inode, u64),
}
impl StableModel {
    #[must_use]
    pub fn active_damage(&self) -> Vec<ActiveDamage> {
        let mut names: BTreeMap<Inode, String> = BTreeMap::new();
        for (path, node) in self.current.paths() {
            names.entry(node).or_insert(path);
        }
        self.damage
            .iter()
            .map(|(id, a)| ActiveDamage {
                id: *id,
                file: a.file,
                path: a.path.clone().or_else(|| names.get(&a.file).cloned()),
                remaining: a.remaining.iter().collect(),
                rewritten: a.rewritten.iter().collect(),
                unreadable: a.kind == Kind::Unreadable,
                misread: match a.kind {
                    Kind::Misread { transient: false } => Some(types::ReadDamage::Sticky),
                    Kind::Misread { transient: true } => Some(types::ReadDamage::Transient),
                    _ => None,
                },
            })
            .collect()
    }
    #[must_use]
    pub fn files_at_rest(&self) -> Vec<(String, u64)> {
        self.current
            .paths()
            .into_iter()
            .filter_map(|(path, node)| {
                let st = self.files.get(&node)?;
                Some((path, st.synced_size.min(st.size)))
            })
            .collect()
    }
    #[must_use]
    pub fn is_at_rest(&self, path: &str, range: Range<u64>) -> bool {
        !range.is_empty() && self.at_rest(path, range).is_ok()
    }
    #[must_use]
    pub fn has_active_damage(&self) -> bool {
        !self.damage.is_empty()
    }
    #[must_use]
    pub fn next_damage_id(&self) -> u64 {
        self.next_damage
    }
    #[must_use]
    pub fn emptied(&self) -> StableModel {
        let mut m = StableModel::new();
        m.next_damage = self.next_damage;
        m
    }
    #[must_use]
    pub fn reads_unreadable(&self, path: &str, range: Range<u64>) -> bool {
        let Ok(Some(file)) = self.file_of(path) else { return false };
        self.damage
            .values()
            .any(|a| a.kind == Kind::Unreadable && a.file == file && a.remaining.overlaps(&range))
    }
    #[must_use]
    pub fn unopenable(&self, path: &str) -> bool {
        let Ok(Some(file)) = self.file_of(path) else { return false };
        self.damage.values().any(|a| a.kind == Kind::Unopenable && a.file == file)
    }
    #[must_use]
    pub fn misreads(&self, path: &str, range: Range<u64>) -> Vec<(u64, bool, u64, Vec<u8>)> {
        let Ok(Some(file)) = self.file_of(path) else { return Vec::new() };
        let mut out = Vec::new();
        for (id, a) in &self.damage {
            let Kind::Misread { transient } = a.kind else { continue };
            if a.file != file {
                continue;
            }
            for (start, seen) in &a.damaged {
                let run = *start..start + seen.len() as u64;
                for r in a.remaining.iter() {
                    let (lo, hi) = (
                        r.start.max(range.start).max(run.start),
                        r.end.min(range.end).min(run.end),
                    );
                    if lo >= hi {
                        continue;
                    }
                    let at = |b: u64| usize::try_from(b - start).unwrap_or(usize::MAX);
                    if let Some(bytes) = seen.get(at(lo)..at(hi)) {
                        out.push((*id, transient, lo, bytes.to_vec()));
                    }
                }
            }
        }
        out
    }
    pub(crate) fn damage_before(&self, ev: &FsEvent) -> Before {
        let file = |path: &str| self.file_of(path).ok().flatten();
        match ev {
            FsEvent::Truncate { path, .. } => match file(path) {
                Some(f) => Before::Truncate(f, self.files[&f].size),
                None => Before::Nothing,
            },
            FsEvent::Meta { path, .. } => match file(path) {
                Some(f) => Before::Meta(f, self.files[&f].size),
                None => Before::Nothing,
            },
            FsEvent::Evict { path } => match file(path) {
                Some(f) => {
                    let failed =
                        self.files[&f].pages.iter().filter(|(_, p)| p.failed).map(|(n, _)| *n);
                    Before::Evict(f, failed.collect())
                }
                None => Before::Nothing,
            },
            _ => Before::Nothing,
        }
    }
    pub(crate) fn damage_after(&mut self, ev: &FsEvent, before: Before) -> Vec<u64> {
        let file = |m: &StableModel, path: &str| m.file_of(path).ok().flatten();
        match (ev, before) {
            (FsEvent::Damage { path, offset, before, after }, _) if !after.is_empty() => {
                if let Some(f) = file(self, path) {
                    let changed = changed(*offset, before, after);
                    self.start(f, changed, vec![(*offset, after.clone())], Kind::Changed);
                }
            }
            (FsEvent::Unreadable { path, offset, len }, _) if *len > 0 => {
                if let Some(f) = file(self, path) {
                    let all = Ranges::of(*offset..offset + len);
                    self.start(f, all, vec![(*offset, Vec::new())], Kind::Unreadable);
                }
            }
            (FsEvent::Misdirect { path, intended, kept, landed, replaced, data }, _) => {
                if let Some(f) = file(self, path) {
                    let mut bytes = changed(*intended, kept, data);
                    bytes.extend(&changed(*landed, replaced, data));
                    let runs = vec![(*intended, kept.clone()), (*landed, data.clone())];
                    self.start(f, bytes, runs, Kind::Changed);
                }
            }
            (FsEvent::Lose { path, offset, before, after }, _) => {
                if let Some(f) = file(self, path) {
                    let bytes = changed(*offset, before, after);
                    self.start(f, bytes, vec![(*offset, before.clone())], Kind::Lost);
                }
            }
            (FsEvent::Meta { path, change }, Before::Meta(f, size)) => {
                let whole = Ranges::of(0..size.max(1));
                let (bytes, kind) = match change {
                    MetaChange::Vanish => (whole, Kind::Vanished),
                    MetaChange::Unopenable => (whole, Kind::Unopenable),
                    MetaChange::Resize { size: to } => {
                        let (lo, hi) = (size.min(*to), size.max(*to));
                        (Ranges::of(lo..hi.max(lo + 1)), Kind::Resized)
                    }
                };
                let vanished = (kind == Kind::Vanished).then(|| path.clone());
                let id = self.next_damage;
                self.start(f, bytes, Vec::new(), kind);
                if let Some(a) = self.damage.get_mut(&id) {
                    a.path = vanished;
                }
            }
            (FsEvent::Misread { path, offset, before, seen, transient }, _) => {
                if let Some(f) = file(self, path) {
                    let kind = Kind::Misread { transient: *transient };
                    self.start(
                        f,
                        changed(*offset, before, seen),
                        vec![(*offset, seen.clone())],
                        kind,
                    );
                }
            }
            (FsEvent::Launch, _) => {
                for a in self.damage.values_mut() {
                    if a.kind == (Kind::Misread { transient: true }) {
                        a.remaining = Ranges::default();
                        a.rewritten = Ranges::default();
                    }
                }
            }
            (FsEvent::Write { path, offset, data, .. }, _) => {
                if let Some(f) = file(self, path) {
                    self.rewrite(f, *offset..*offset + data.len() as u64, Some(data));
                }
            }
            (FsEvent::Truncate { size, .. }, Before::Truncate(f, old)) if *size < old => {
                self.rewrite(f, *size..old, None);
            }
            (FsEvent::Fsync { path, .. } | FsEvent::Fdatasync { path, .. }, _) => {
                if let Some(f) = file(self, path) {
                    self.synced(f);
                }
            }
            (FsEvent::Evict { .. }, Before::Evict(f, failed)) => {
                for a in self.damage.values_mut().filter(|a| a.file == f) {
                    let undone =
                        a.rewritten.split_retain(next_page, |b| failed.contains(&(b / PAGE)));
                    for r in undone.iter() {
                        a.rewritten.take(r);
                    }
                    a.remaining.extend(&undone);
                }
            }
            _ => {}
        }
        let files = &self.files;
        let cleared: Vec<u64> = self
            .damage
            .iter()
            .filter(|(_, a)| match (a.kind, &a.path) {
                (Kind::Vanished, Some(p)) => self.lookup(&self.base, p).ok().flatten().is_some(),
                _ => {
                    !files.contains_key(&a.file)
                        || (a.remaining.is_empty() && a.rewritten.is_empty())
                }
            })
            .map(|(id, _)| *id)
            .collect();
        for id in &cleared {
            self.damage.remove(id);
        }
        cleared
    }
    fn start(&mut self, file: Inode, remaining: Ranges, damaged: Vec<(u64, Vec<u8>)>, kind: Kind) {
        if remaining.is_empty() {
            return;
        }
        let id = self.next_damage;
        self.next_damage += 1;
        let a = Active { file, remaining, rewritten: Ranges::default(), kind, path: None, damaged };
        self.damage.insert(id, a);
    }
    fn rewrite(&mut self, file: Inode, range: Range<u64>, data: Option<&[u8]>) {
        for a in self.damage.values_mut().filter(|a| a.file == file) {
            let taken = a.remaining.take(range.clone());
            let again =
                if data.is_some() { a.rewritten.take(range.clone()) } else { Ranges::default() };
            let changed = |b: u64| match data {
                Some(d) if matches!(a.kind, Kind::Changed | Kind::Lost | Kind::Misread { .. }) => {
                    let new = d[usize::try_from(b - range.start).unwrap_or(0)];
                    a.byte(b) != Some(new)
                }
                _ => true,
            };
            let moved = taken.split_retain(|b| b + 1, changed);
            let kept = taken.split_retain(|b| b + 1, |b| !changed(b));
            let still = again.split_retain(|b| b + 1, changed);
            let back = again.split_retain(|b| b + 1, |b| !changed(b));
            a.rewritten.extend(&moved);
            a.rewritten.extend(&still);
            a.remaining.extend(&kept);
            a.remaining.extend(&back);
        }
    }
    fn synced(&mut self, file: Inode) {
        let Some(st) = self.files.get(&file) else { return };
        let (size, pages) = (st.size, &st.pages);
        for a in self.damage.values_mut().filter(|a| a.file == file) {
            a.rewritten = a
                .rewritten
                .split_retain(next_page, |b| b < size && pages.contains_key(&(b / PAGE)));
        }
    }
    pub(crate) fn damage_after_crash(
        &self,
        plan: &CrashPlan,
        named: &BTreeMap<Inode, String>,
        next: &StableModel,
    ) -> BTreeMap<u64, Active> {
        let mut out = BTreeMap::new();
        for (id, a) in &self.damage {
            if let (Kind::Vanished, Some(p)) = (a.kind, &a.path) {
                if next.lookup(&next.base, p).ok().flatten().is_none() {
                    out.insert(*id, a.clone());
                }
                continue;
            }
            let Some(path) = named.get(&a.file) else { continue };
            let Ok(Some(file)) = next.file_of(path) else { continue };
            let remaining = self.survives(a, plan, next.files[&file].size);
            if !remaining.is_empty() {
                let kind = if a.kind == Kind::Lost { Kind::Changed } else { a.kind };
                out.insert(
                    *id,
                    Active {
                        file,
                        remaining,
                        rewritten: Ranges::default(),
                        kind,
                        path: None,
                        damaged: a.damaged.clone(),
                    },
                );
            }
        }
        out
    }
    fn survives(&self, a: &Active, plan: &CrashPlan, size: u64) -> Ranges {
        let fates = plan.files.iter().find(|f| f.file == a.file);
        let sector = u64::from(plan.sector);
        let below =
            |r: &Ranges| r.split_retain(|b| if b < size { size } else { u64::MAX }, |b| b < size);
        let pages = self.files.get(&a.file).map(|st| &st.pages);
        let lost = a.rewritten.split_retain(
            |b| b + 1,
            |b| {
                let fate = fates.and_then(|f| f.pages.iter().find(|p| p.page == b / PAGE));
                let s = ((b % PAGE) / sector) as usize;
                match fate {
                    Some(p) if p.fate.keeps_sector(s) => false,
                    Some(p) => pages.and_then(|ps| ps.get(&(b / PAGE))).is_none_or(|page| {
                        let c = p.older_of(s) as usize;
                        c >= page.older() || page.older_is_synced(c, (b % PAGE) as usize)
                    }),
                    None => true,
                }
            },
        );
        let mut remaining = below(&a.remaining);
        remaining.extend(&below(&lost));
        remaining
    }
    pub(crate) fn put_back(
        &self,
        plan: &CrashPlan,
        sizes: &BTreeMap<Inode, u64>,
    ) -> Vec<(Inode, ByteRuns)> {
        let mut out = Vec::new();
        for a in self.damage.values().filter(|a| a.kind == Kind::Lost) {
            let Some(&size) = sizes.get(&a.file) else { continue };
            let mut runs = Vec::new();
            for r in self.survives(a, plan, size).iter() {
                let bytes: Option<Vec<u8>> = r.clone().map(|b| a.byte(b)).collect();
                if let Some(bytes) = bytes {
                    runs.push((r.start, bytes));
                }
            }
            if !runs.is_empty() {
                out.push((a.file, runs));
            }
        }
        out
    }
}
fn changed(offset: u64, before: &[u8], after: &[u8]) -> Ranges {
    let mut out = Ranges::default();
    let mut i = 0;
    while i < after.len() {
        if before.get(i) == Some(&after[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < after.len() && before.get(i) != Some(&after[i]) {
            i += 1;
        }
        out.extend(&Ranges::of(offset + start as u64..offset + i as u64));
    }
    out
}
fn next_page(b: u64) -> u64 {
    (b / PAGE + 1) * PAGE
}
