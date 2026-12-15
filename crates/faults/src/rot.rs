use disk::model::MetaChange;
use disk::policy::{Action, FsOp, OpCtx, Policy};
use disk::rot::{Change, Choice, Damager, Rest};
use random::{Choices, Stream};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use types::{Contract, NodePhase, Rot};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Zone {
    pub class: Option<String>,
    pub extent: Extent,
    pub chunk: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Extent {
    Whole,
    Range(u64, u64),
    Tail(u64),
}
impl Extent {
    #[must_use]
    pub fn of(self, synced: u64) -> std::ops::Range<u64> {
        match self {
            Extent::Whole => 0..synced,
            Extent::Range(lo, hi) => lo.min(synced)..hi.min(synced),
            Extent::Tail(n) => synced.saturating_sub(n)..synced,
        }
    }
}
impl Zone {
    #[must_use]
    pub fn everywhere(chunk: u64) -> Zone {
        Zone { class: None, extent: Extent::Whole, chunk }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RotConfig {
    pub kinds: Vec<Rot>,
    pub zones: Vec<Zone>,
    pub budget: u32,
    #[serde(default)]
    pub max_zones: Option<u32>,
    pub down: f64,
    pub live: f64,
    #[serde(default)]
    pub read: f64,
    #[serde(default)]
    pub transient: f64,
    #[serde(default)]
    pub write: f64,
    pub sector: u32,
}
#[derive(Debug, Clone)]
pub struct Spread {
    pub at: u32,
    pub of: u32,
    pub helical: bool,
    pub per_item: u32,
    pub ledger: Arc<Mutex<Ledger>>,
}
#[derive(Debug, Default)]
pub struct Ledger {
    items: BTreeMap<(String, u64), BTreeSet<u32>>,
    nodes: BTreeSet<u32>,
    pub cap: Option<u32>,
}
impl Ledger {
    #[must_use]
    pub fn new(cap: Option<u32>) -> Ledger {
        Ledger { cap, ..Ledger::default() }
    }
    #[must_use]
    pub fn on(&self, path: &str, chunk: u64) -> BTreeSet<u32> {
        self.items.get(&(path.to_string(), chunk)).cloned().unwrap_or_default()
    }
}
#[derive(Debug)]
pub struct RotPackage {
    cfg: RotConfig,
    kinds: Vec<Rot>,
    root: Stream,
    choices: Choices,
    downs: u64,
    done: u32,
    hit: std::collections::BTreeSet<usize>,
    spread: Option<Spread>,
}
struct Chunk {
    path: String,
    start: u64,
    len: u64,
    item: u64,
}
impl RotPackage {
    #[must_use]
    pub fn new(cfg: RotConfig, contract: &Contract, root: Stream) -> RotPackage {
        let kinds = cfg.kinds.iter().copied().filter(|k| contract.detects(k.damage())).collect();
        RotPackage {
            cfg,
            kinds,
            choices: Choices::live(root.fork("idle")),
            root,
            downs: 0,
            done: 0,
            hit: std::collections::BTreeSet::new(),
            spread: None,
        }
    }
    #[must_use]
    pub fn spread(mut self, spread: Spread) -> RotPackage {
        self.spread = Some(spread);
        self
    }
    fn takes(&self, path: &str, item: u64, j: u64) -> bool {
        let Some(s) = &self.spread else { return true };
        if s.helical && j % u64::from(s.of.max(1)) != u64::from(s.at) {
            return false;
        }
        let ledger = s.ledger.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let full = ledger.cap.is_some_and(|c| ledger.nodes.len() >= c as usize);
        if full && !ledger.nodes.contains(&s.at) {
            return false;
        }
        let on = ledger.on(path, item);
        on.contains(&s.at) || on.len() < s.per_item as usize
    }
    fn took(&self, path: &str, item: u64) {
        let Some(s) = &self.spread else { return };
        let mut ledger = s.ledger.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        ledger.items.entry((path.to_string(), item)).or_default().insert(s.at);
        ledger.nodes.insert(s.at);
    }
    #[must_use]
    pub fn kinds(&self) -> &[Rot] {
        &self.kinds
    }
    #[must_use]
    pub fn done(&self) -> u32 {
        self.done
    }
    fn budget_left(&self) -> bool {
        !self.kinds.is_empty() && self.done < self.cfg.budget
    }
    pub fn down(&mut self) -> bool {
        self.choices = Choices::live(self.root.fork("down").fork(&self.downs.to_string()));
        self.downs += 1;
        self.budget_left() && self.choices.chance(self.cfg.down)
    }
    fn chunks(&self, rest: &Rest<'_>, zone: &Zone) -> Vec<Vec<Chunk>> {
        let chunk = zone.chunk.max(1);
        let reading = rest.when().reading();
        let read_path = match rest.when() {
            disk::rot::When::Read { at, .. } => Some(at.path.clone()),
            _ => None,
        };
        rest.files()
            .into_iter()
            .filter(|f| {
                zone.class.as_ref().is_none_or(|c| f.class.as_ref().is_some_and(|fc| fc.0 == *c))
            })
            .filter(|f| read_path.as_ref().is_none_or(|p| *p == f.path))
            .map(|f| {
                let std::ops::Range { start: lo, end: hi } = zone.extent.of(f.synced);
                let mut out = Vec::new();
                let mut start = lo;
                while start < hi {
                    let (mut s, mut e) = (start, start + chunk.min(hi - start));
                    if let Some(r) = &reading {
                        (s, e) = (s.max(r.start), e.min(r.end));
                    }
                    let j = (start - lo) / chunk;
                    if s < e && rest.at_rest(&f.path, s..e) && self.takes(&f.path, start, j) {
                        out.push(Chunk { path: f.path.clone(), start: s, len: e - s, item: start });
                    }
                    start += chunk;
                }
                out
            })
            .filter(|c| !c.is_empty())
            .collect()
    }
    fn sector_of(&self, c: &Chunk, at: u64) -> std::ops::Range<u64> {
        let s = u64::from(self.cfg.sector.max(1));
        let start = (at / s * s).max(c.start);
        start..(at / s * s + s).min(c.start + c.len)
    }
    fn change(&mut self, rest: &Rest<'_>, c: &Chunk, how: Rot) -> Option<(u64, Change)> {
        let at = c.start + self.choices.choose(c.len);
        let read = |r: std::ops::Range<u64>| rest.read(&c.path, r).ok();
        match how {
            Rot::Bit => {
                let b = read(at..at + 1)?[0];
                Some((at, Change::Bytes(vec![b ^ (1 << self.choices.choose(8))])))
            }
            Rot::Byte => {
                let b = read(at..at + 1)?[0];
                let other = b.wrapping_add(1 + u8::try_from(self.choices.choose(255)).unwrap_or(0));
                Some((at, Change::Bytes(vec![other])))
            }
            Rot::Junk => {
                let r = self.sector_of(c, at);
                let before = read(r.clone())?;
                let mut junk: Vec<u8> = before
                    .iter()
                    .map(|_| u8::try_from(self.choices.choose(256)).unwrap_or(0))
                    .collect();
                if junk == before {
                    junk[0] ^= 0xff;
                }
                Some((r.start, Change::Bytes(junk)))
            }
            Rot::Zero => {
                let r = self.sector_of(c, at);
                let before = read(r.clone())?;
                (before.iter().any(|b| *b != 0))
                    .then(|| (r.start, Change::Bytes(vec![0; before.len()])))
            }
            Rot::Revert => {
                let page = at / disk::model::PAGE;
                let (start, end) = (c.start, c.start + c.len);
                let runs: Vec<(u64, Vec<u8>)> = rest
                    .previous_synced(&c.path, page)
                    .ok()??
                    .into_iter()
                    .filter_map(|(o, b)| {
                        let (lo, hi) = (o.max(start), (o + b.len() as u64).min(end));
                        let at = |x: u64| usize::try_from(x - o).ok();
                        (lo < hi).then(|| Some((lo, b[at(lo)?..at(hi)?].to_vec()))).flatten()
                    })
                    .collect();
                let lo = runs.iter().map(|(o, _)| *o).min()?;
                let hi = runs.iter().map(|(o, b)| o + b.len() as u64).max()?;
                if !rest.at_rest(&c.path, lo..hi) {
                    return None;
                }
                let mut bytes = read(lo..hi)?;
                let before = bytes.clone();
                for (o, b) in &runs {
                    let i = usize::try_from(o - lo).ok()?;
                    bytes[i..i + b.len()].copy_from_slice(b);
                }
                (bytes != before).then_some((lo, Change::Bytes(bytes)))
            }
            Rot::Unreadable => {
                let r = self.sector_of(c, at);
                Some((r.start, Change::Unreadable(r.end - r.start)))
            }
            Rot::Misdirect | Rot::Lose => None,
            Rot::Vanish | Rot::Unopenable | Rot::Short | Rot::Long => {
                if !rest.wholly_at_rest(&c.path) {
                    return None;
                }
                let size = rest.size(&c.path)?;
                let change = match how {
                    Rot::Vanish => MetaChange::Vanish,
                    Rot::Unopenable => MetaChange::Unopenable,
                    Rot::Short => MetaChange::Resize { size: c.start.min(size.saturating_sub(1)) },
                    _ => MetaChange::Resize { size: size + 1 + self.choices.choose(c.len.max(1)) },
                };
                Some((0, Change::Meta(change)))
            }
        }
    }
}
impl RotPackage {
    fn on_write(&mut self, rest: &Rest<'_>) -> Option<Choice> {
        let disk::rot::When::Write { at, offset, len, how } = rest.when().clone() else {
            return None;
        };
        let zone = self.cfg.zones.iter().position(|z| {
            z.class.as_ref().is_none_or(|c| at.class.as_ref().is_some_and(|k| k.0 == *c))
        })?;
        let change = match how {
            Rot::Lose => Change::Dropped(len),
            Rot::Misdirect => {
                let size = rest.size(&at.path)?;
                if offset + len > size {
                    return None;
                }
                let chunk = self.cfg.zones[zone].chunk.max(1);
                let mut places = Vec::new();
                let mut k = 1;
                while k * chunk <= size {
                    let d = k * chunk;
                    if d >= len {
                        if offset >= d {
                            places.push(offset - d);
                        }
                        if offset + d + len <= size {
                            places.push(offset + d);
                        }
                    }
                    k += 1;
                }
                if places.is_empty() {
                    return None;
                }
                places.sort_unstable();
                let to = places[usize::try_from(self.choices.choose(places.len() as u64)).ok()?];
                self.done += 1;
                self.hit.insert(zone);
                return Some(Choice {
                    path: at.path,
                    offset: to,
                    how,
                    change: Change::Landed(len),
                });
            }
            _ => return None,
        };
        self.done += 1;
        self.hit.insert(zone);
        Some(Choice { path: at.path, offset, how, change })
    }
}
impl Damager for RotPackage {
    fn choose(&mut self, rest: &Rest<'_>) -> Option<Choice> {
        self.choices = Choices::live(self.root.fork("damage").fork(&self.done.to_string()));
        if matches!(rest.when(), disk::rot::When::Write { .. }) {
            return self.on_write(rest);
        }
        if !self.budget_left() || rest.damaged() {
            return None;
        }
        let full = self.cfg.max_zones.is_some_and(|m| self.hit.len() >= m as usize);
        let zones: Vec<(usize, Vec<Vec<Chunk>>)> = self
            .cfg
            .zones
            .iter()
            .enumerate()
            .filter(|(i, _)| !full || self.hit.contains(i))
            .map(|(i, z)| (i, self.chunks(rest, z)))
            .filter(|(_, files)| !files.is_empty())
            .collect();
        if zones.is_empty() {
            return None;
        }
        let mut zone_order = (0..zones.len()).collect::<Vec<_>>();
        while !zone_order.is_empty() {
            let (zone, files) = &zones[self.draw(&mut zone_order)];
            let mut file_order = (0..files.len()).collect::<Vec<_>>();
            while !file_order.is_empty() {
                let chunks = &files[self.draw(&mut file_order)];
                let mut chunk_order = (0..chunks.len()).collect::<Vec<_>>();
                while !chunk_order.is_empty() {
                    let c = &chunks[self.draw(&mut chunk_order)];
                    let mut kinds: Vec<Rot> =
                        self.kinds.iter().copied().filter(|k| !k.on_write()).collect();
                    if rest.when().reading().is_some() {
                        kinds.retain(|k| *k != Rot::Unreadable && !k.on_meta());
                    }
                    while !kinds.is_empty() {
                        let how = kinds.remove(self.choices.choose(kinds.len() as u64) as usize);
                        if let Some((offset, change)) = self.change(rest, c, how) {
                            self.done += 1;
                            self.hit.insert(*zone);
                            self.took(&c.path, c.item);
                            return Some(Choice { path: c.path.clone(), offset, how, change });
                        }
                    }
                }
            }
        }
        None
    }
}
impl RotPackage {
    fn draw(&mut self, left: &mut Vec<usize>) -> usize {
        left.swap_remove(self.choices.choose(left.len() as u64) as usize)
    }
}
impl Policy for RotPackage {
    fn decide(&mut self, op: &FsOp, ctx: &OpCtx) -> Action {
        self.choices = crate::keyed::at_op(&self.root.fork("op"), ctx);
        let zoned = self.cfg.zones.iter().any(|z| {
            z.class.as_ref().is_none_or(|c| ctx.key.class.as_ref().is_some_and(|k| k.0 == *c))
        });
        if op.kind == types::FsOpKind::Read
            && zoned
            && matches!(ctx.phase, NodePhase::Recovering | NodePhase::Serving)
            && self.cfg.read > 0.0
            && self.budget_left()
            && !ctx.damaged
            && self.choices.chance(self.cfg.read)
        {
            let transient = self.choices.chance(self.cfg.transient);
            return Action::Corrupt(if transient {
                types::ReadDamage::Transient
            } else {
                types::ReadDamage::Sticky
            });
        }
        let writes: Vec<Rot> = self.kinds.iter().copied().filter(|k| k.on_write()).collect();
        if op.kind == types::FsOpKind::Write
            && zoned
            && !writes.is_empty()
            && matches!(ctx.phase, NodePhase::Recovering | NodePhase::Serving)
            && self.cfg.write > 0.0
            && self.budget_left()
            && !ctx.damaged
            && self.choices.chance(self.cfg.write)
        {
            let how =
                writes[usize::try_from(self.choices.choose(writes.len() as u64)).unwrap_or(0)];
            return if how == Rot::Misdirect { Action::Misdirect } else { Action::Lose };
        }
        if ctx.phase == NodePhase::Serving
            && self.cfg.live > 0.0
            && self.budget_left()
            && !ctx.damaged
            && self.choices.chance(self.cfg.live)
        {
            Action::DamageAfter
        } else {
            Action::Pass
        }
    }
}
