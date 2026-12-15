use crate::damage::Active;
use crate::survival::windows::{self, RawWindow};
use history::{Entry, Event, Key, KeyRange, Mop, Outcome};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use types::{Contract, Survival, TxnId};
pub const DIVERGENCE: &str = "divergence";
pub const MAX_WORLDS: usize = 256;
type Vid = (TxnId, u32);
type May = BTreeSet<Option<Vid>>;
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
struct World {
    keys: BTreeMap<Key, May>,
    pending: BTreeSet<u64>,
    landed: BTreeSet<u64>,
}
fn absent() -> May {
    BTreeSet::from([None])
}
impl World {
    fn may(&self, k: &Key) -> May {
        self.keys.get(k).cloned().unwrap_or_else(absent)
    }
    fn set(&mut self, k: &Key, v: Option<Vid>) {
        match v {
            None => {
                self.keys.remove(k);
            }
            Some(v) => {
                self.keys.insert(k.clone(), BTreeSet::from([Some(v)]));
            }
        }
    }
    fn pin(&mut self, k: &Key, v: Option<Vid>) -> bool {
        if !self.may(k).contains(&v) {
            return false;
        }
        self.set(k, v);
        true
    }
    fn in_range<'a>(&'a self, range: &'a KeyRange) -> impl Iterator<Item = &'a Key> + 'a {
        self.keys.keys().filter(move |k| range.contains(k))
    }
}
fn vid(v: &history::VersionRef) -> Vid {
    (v.writer, v.seq)
}
fn show_key(k: &Key) -> String {
    String::from_utf8_lossy(&k.0).into_owned()
}
fn show_v(v: Option<Vid>) -> String {
    v.map_or_else(|| "absent".into(), |(w, s)| format!("{}.{s}", w.0))
}
fn show_may(m: &May) -> String {
    let parts: Vec<String> = m.iter().map(|v| show_v(*v)).collect();
    if parts.len() == 1 { parts[0].clone() } else { format!("one of {}", parts.join(", ")) }
}
struct Miss {
    mop: usize,
    detail: String,
}
fn replay(w: &World, mops: &[Mop]) -> Result<World, Miss> {
    let mut w = w.clone();
    for (i, m) in mops.iter().enumerate() {
        let miss = |detail: String| Miss { mop: i, detail };
        match m {
            Mop::Read { key, version, .. } => {
                let got = version.as_ref().map(vid);
                let had = w.may(key);
                if !w.pin(key, got) {
                    return Err(miss(format!(
                        "read {} as {}; the model holds {}",
                        show_key(key),
                        show_v(got),
                        show_may(&had)
                    )));
                }
            }
            Mop::Write { key, version } => w.set(key, Some(vid(version))),
            Mop::Delete { key } => w.set(key, None),
            Mop::DeleteRange { range } => {
                let gone: Vec<Key> = w.in_range(range).cloned().collect();
                for k in gone {
                    w.set(&k, None);
                }
            }
            Mop::Cas { key, expected, version, applied } => {
                let want = expected.as_ref().map(vid);
                let had = w.may(key);
                if *applied {
                    if !w.pin(key, want) {
                        return Err(miss(format!(
                            "a conditional write of {} expecting {} applied; the model holds {}",
                            show_key(key),
                            show_v(want),
                            show_may(&had)
                        )));
                    }
                    w.set(key, Some(vid(version)));
                } else {
                    let mut left = had.clone();
                    left.remove(&want);
                    if left.is_empty() {
                        return Err(miss(format!(
                            "a conditional write of {} expecting {} did not apply; the model \
                             holds it",
                            show_key(key),
                            show_v(want)
                        )));
                    }
                    w.keys.insert(key.clone(), left);
                    if w.keys.get(key) == Some(&absent()) {
                        w.keys.remove(key);
                    }
                }
            }
            Mop::Scan { range, limit, reverse, rows } => {
                scan(&mut w, range, *limit, *reverse, rows).map_err(&miss)?;
            }
            Mop::Count { range, count } => {
                let (mut lo, mut hi) = (0u64, 0u64);
                let mut maybe: Vec<Key> = Vec::new();
                for k in w.in_range(range) {
                    let m = &w.keys[k];
                    if !m.contains(&None) {
                        lo += 1;
                        hi += 1;
                    } else if m.len() > 1 {
                        hi += 1;
                        maybe.push(k.clone());
                    }
                }
                if *count < lo || *count > hi {
                    let held = if lo == hi { lo.to_string() } else { format!("{lo} to {hi}") };
                    return Err(miss(format!(
                        "counted {count} keys in {}; the model holds {held}",
                        show_range(range)
                    )));
                }
                if lo != hi && (*count == lo || *count == hi) {
                    for k in maybe {
                        let m = w.keys.get_mut(&k).expect("listed");
                        if *count == lo {
                            m.retain(Option::is_none);
                        } else {
                            m.remove(&None);
                        }
                        if m.iter().all(Option::is_none) {
                            w.keys.remove(&k);
                        }
                    }
                }
            }
            Mop::Stamp { .. } => {}
        }
    }
    Ok(w)
}
fn show_range(r: &KeyRange) -> String {
    let b = |k: &history::KeyBound| match k {
        history::KeyBound::Unbounded => "..".to_string(),
        history::KeyBound::Included(k) | history::KeyBound::Excluded(k) => show_key(k),
    };
    format!("[{}, {})", b(&r.start), b(&r.end))
}
fn scan(
    w: &mut World,
    range: &KeyRange,
    limit: Option<u32>,
    reverse: bool,
    rows: &[(Key, history::VersionRef)],
) -> Result<(), String> {
    if let Some((k, _)) = rows.iter().find(|(k, _)| !range.contains(k)) {
        return Err(format!(
            "a scan of {} returned {}, outside it",
            show_range(range),
            show_key(k)
        ));
    }
    let ordered = rows.windows(2).all(|p| if reverse { p[0].0 > p[1].0 } else { p[0].0 < p[1].0 });
    if !ordered {
        return Err(format!(
            "a {}scan of {} returned its rows out of order or repeated",
            if reverse { "reverse " } else { "" },
            show_range(range)
        ));
    }
    if let Some(l) = limit
        && rows.len() > l as usize
    {
        return Err(format!(
            "a scan of {} limited to {l} returned {} rows",
            show_range(range),
            rows.len()
        ));
    }
    let met = limit.is_some_and(|l| rows.len() == l as usize);
    let last = rows.last().map(|(k, _)| k.clone());
    let covered = |k: &Key| match (&last, met) {
        (Some(last), true) => {
            if reverse {
                k >= last
            } else {
                k <= last
            }
        }
        (None, true) => false,
        _ => true,
    };
    let found: BTreeMap<&Key, Vid> = rows.iter().map(|(k, v)| (k, vid(v))).collect();
    let keys: BTreeSet<Key> =
        w.in_range(range).cloned().chain(rows.iter().map(|(k, _)| k.clone())).collect();
    for k in keys.iter().filter(|k| covered(k)) {
        let got = found.get(k).copied();
        let had = w.may(k);
        if !w.pin(k, got) {
            return Err(format!(
                "a scan of {} found {} {}; the model holds {}",
                show_range(range),
                show_key(k),
                show_v(got),
                show_may(&had)
            ));
        }
    }
    Ok(())
}
fn land(w: &World, invoke: u64, mops: &[Mop], abandoned: bool) -> Option<World> {
    let mut w = w.clone();
    for m in mops {
        match m {
            Mop::Write { key, version } => w.set(key, Some(vid(version))),
            Mop::Delete { key } => w.set(key, None),
            Mop::DeleteRange { range } => {
                let gone: Vec<Key> = w.in_range(range).cloned().collect();
                for k in gone {
                    w.set(&k, None);
                }
            }
            Mop::Cas { key, expected, version, applied: true } => {
                if !w.pin(key, expected.as_ref().map(vid)) {
                    return None;
                }
                w.set(key, Some(vid(version)));
            }
            _ => {}
        }
    }
    w.pending.remove(&invoke);
    if abandoned {
        w.landed.insert(invoke);
    }
    Some(w)
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Agrees,
    Diverged { at: u64, detail: String },
    Unjudged(String),
}
struct Oracle<'a> {
    worlds: Vec<World>,
    held: BTreeMap<Key, May>,
    pending: BTreeMap<u64, (Vec<Mop>, bool)>,
    contract: &'a Contract,
}
impl Oracle<'_> {
    fn note_held(&mut self) {
        for w in &self.worlds {
            for (k, m) in &w.keys {
                self.held.entry(k.clone()).or_insert_with(absent).extend(m.iter().copied());
            }
        }
    }
    fn expand(&mut self) {
        let mut seen: BTreeSet<World> = self.worlds.drain(..).collect();
        let mut todo: Vec<World> = seen.iter().filter(|w| !w.pending.is_empty()).cloned().collect();
        while let Some(w) = todo.pop() {
            for &p in &w.pending {
                let (mops, abandoned) = &self.pending[&p];
                if let Some(n) = land(&w, p, mops, *abandoned)
                    && seen.insert(n.clone())
                {
                    todo.push(n);
                }
            }
            if seen.len() > MAX_WORLDS {
                break;
            }
        }
        self.worlds = seen.into_iter().collect();
        self.bound();
    }
    fn bound(&mut self) {
        if self.worlds.len() <= MAX_WORLDS {
            return;
        }
        let mut one = World::default();
        let keys: BTreeSet<Key> = self.worlds.iter().flat_map(|w| w.keys.keys().cloned()).collect();
        for k in keys {
            let m: May = self.worlds.iter().flat_map(|w| w.may(&k)).collect();
            one.keys.insert(k, m);
        }
        one.pending = self.worlds.iter().flat_map(|w| w.pending.iter().copied()).collect();
        one.landed = self.worlds.iter().flat_map(|w| w.landed.iter().copied()).collect();
        self.worlds = vec![one];
    }
    fn ok(&mut self, at: u64, invoke: u64, mops: &[Mop]) -> Option<Verdict> {
        let before = self.worlds.clone();
        self.expand();
        let kept: BTreeSet<World> =
            self.worlds.iter().filter_map(|w| replay(w, mops).ok()).collect();
        if kept.is_empty() {
            return Some(self.diverged(at, invoke, mops, &before));
        }
        self.worlds = kept.into_iter().collect();
        self.bound();
        self.note_held();
        None
    }
    fn diverged(&self, at: u64, invoke: u64, mops: &[Mop], before: &[World]) -> Verdict {
        let first = &before[0];
        let miss = replay(first, mops).err().map_or_else(
            || {
                "its answers fit only a world in which a pending transaction took effect in a way \
                none can"
                    .to_string()
            },
            |m| format!("its micro-operation {} {}", m.mop, m.detail),
        );
        let mut detail = format!("transaction {invoke} diverged from the model: {miss}");
        if before.len() > 1 {
            let _ = write!(
                detail,
                " (in the first of {} worlds the history leaves open)",
                before.len()
            );
        }
        let _ = write!(detail, ". The model before it:");
        if first.keys.is_empty() {
            detail.push_str(" empty");
        }
        for (k, m) in &first.keys {
            let _ = write!(detail, " {}={}", show_key(k), show_may(m));
        }
        if !first.pending.is_empty() {
            let p: Vec<String> = first.pending.iter().map(u64::to_string).collect();
            let _ = write!(detail, "; pending {}", p.join(", "));
        }
        Verdict::Diverged { at, detail }
    }
    fn late(&mut self, at: u64, invoke: u64, outcome: Outcome, mops: &[Mop]) -> Option<Verdict> {
        match outcome {
            Outcome::Ok => {
                let mut kept = Vec::new();
                for w in self.worlds.drain(..) {
                    if w.landed.contains(&invoke) {
                        kept.push(w);
                    } else if w.pending.contains(&invoke)
                        && let Some(n) = land(&w, invoke, mops, true)
                    {
                        kept.push(n);
                    }
                }
                self.worlds = kept;
            }
            Outcome::Fail => {
                self.worlds.retain(|w| !w.landed.contains(&invoke));
                for w in &mut self.worlds {
                    w.pending.remove(&invoke);
                }
            }
            Outcome::Info => return None,
        }
        self.pending.remove(&invoke);
        let set: BTreeSet<World> = self.worlds.drain(..).collect();
        self.worlds = set.into_iter().collect();
        if self.worlds.is_empty() {
            return Some(Verdict::Diverged {
                at,
                detail: format!(
                    "transaction {invoke}'s late reply ({outcome:?}) fits no state the model \
                     allows: its effect was seen and it failed, or it applied where it could not"
                ),
            });
        }
        None
    }
    fn crash(&mut self, w: &RawWindow) {
        self.expand();
        for x in &mut self.worlds {
            x.pending.clear();
            x.landed.clear();
        }
        self.pending.clear();
        self.note_held();
        let classes = w.classes();
        let level = if classes.is_empty() {
            Some(Survival::Synced)
        } else {
            self.contract.combined(&classes, w.nodes().len(), 1).map(|c| c.level)
        };
        if level == Some(Survival::Synced) {
            let set: BTreeSet<World> = self.worlds.drain(..).collect();
            self.worlds = set.into_iter().collect();
            return;
        }
        let mut one = World::default();
        for (k, m) in &self.held {
            let mut m = m.clone();
            m.insert(None);
            one.keys.insert(k.clone(), m);
        }
        self.worlds = vec![one];
    }
}
#[must_use]
pub fn check(entries: &[Entry], contract: &Contract, damage: &Active) -> Verdict {
    let raw = windows::windows(entries, damage);
    let opens: BTreeMap<u64, &RawWindow> = raw.iter().map(|w| (w.open, w)).collect();
    let wipes: BTreeSet<u64> = raw.iter().filter_map(|w| w.wiped).collect();
    let mut o = Oracle {
        worlds: vec![World::default()],
        held: BTreeMap::new(),
        pending: BTreeMap::new(),
        contract,
    };
    let mut open: Option<u64> = None;
    for e in entries {
        if let Some(w) = opens.get(&e.index) {
            o.crash(w);
            open = None;
        }
        if wipes.contains(&e.index) {
            o.worlds = vec![World::default()];
            o.held.clear();
        }
        match &e.event {
            Event::Invoke { .. } => {
                if let Some(other) = open {
                    return Verdict::Unjudged(format!(
                        "calls {other} and {} overlap: the model replays one worker's calls",
                        e.index
                    ));
                }
                open = Some(e.index);
            }
            Event::Complete { invoke, completion, observed } => {
                if open == Some(*invoke) {
                    open = None;
                }
                match completion.outcome {
                    Outcome::Ok => {
                        if let Some(v) = o.ok(e.index, *invoke, &observed.mops) {
                            return v;
                        }
                    }
                    Outcome::Fail => {}
                    Outcome::Info => {
                        o.pending.insert(*invoke, (observed.mops.clone(), false));
                        for w in &mut o.worlds {
                            w.pending.insert(*invoke);
                        }
                    }
                }
            }
            Event::Abandon { invoke, recorded, .. } => {
                if open == Some(*invoke) {
                    open = None;
                }
                o.pending.insert(*invoke, (recorded.clone(), true));
                for w in &mut o.worlds {
                    w.pending.insert(*invoke);
                }
            }
            Event::Late { invoke, completion, observed } => {
                if o.pending.contains_key(invoke)
                    && let Some(v) = o.late(e.index, *invoke, completion.outcome, &observed.mops)
                {
                    return v;
                }
            }
            _ => {}
        }
    }
    Verdict::Agrees
}
