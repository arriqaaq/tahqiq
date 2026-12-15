use super::edits::{Edits, Size};
use crate::gauntlet::{self, Anchor, Spend, Trial};
use crate::rate::Trial as Outcome;
use crate::replay::Divergence;
use random::Decision;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
pub type Logs = BTreeMap<String, Vec<Decision>>;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Pass {
    Incarnations,
    Faults,
    Intents,
    Workers,
    Values,
    Ballast,
    Regenerate,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum Candidate {
    Edits { edits: Edits },
    Regenerated { logs: Logs },
}
impl Candidate {
    #[must_use]
    pub fn hash(&self) -> String {
        let text = serde_json::to_string(self).unwrap_or_default();
        blake3::hash(text.as_bytes()).to_hex()[..16].to_string()
    }
}
#[derive(Debug, Clone)]
pub struct Replayed {
    pub outcome: Outcome,
    pub dir: Option<String>,
    pub divergence: Option<Divergence>,
    pub size: Option<Size>,
    pub logs: Option<Logs>,
    pub unmet: Vec<String>,
}
pub trait Lab {
    fn admitted(&self, c: &Candidate) -> Result<(), String>;
    fn replay(&mut self, c: &Candidate, at: &str) -> Replayed;
    fn stop(&self) -> bool;
    fn judged(&mut self, tried: &Tried) {
        let _ = tried;
    }
    fn size(&self, e: &Edits) -> Size;
    fn unattributed(&self, _e: &Edits) -> u64 {
        0
    }
    fn units(&self, pass: Pass, e: &Edits) -> Vec<Vec<Unit>>;
    fn save(&mut self, record: &Record) -> Result<(), String>;
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit(pub Edits);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub replays: u64,
    pub regenerate: bool,
}
pub const REPLAYS: u64 = 600;
impl Default for Options {
    fn default() -> Options {
        Options { replays: REPLAYS, regenerate: true }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum End {
    #[default]
    Running,
    Done,
    Budget,
    Stopped,
    Error,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tried {
    pub n: u64,
    pub pass: Option<Pass>,
    pub hash: String,
    pub size: Size,
    pub trial: Trial,
    pub accepted: bool,
    pub divergence: Option<Divergence>,
    pub witness: Option<String>,
    pub unmet: Vec<String>,
    pub unattributed: u64,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tally {
    pub judged: u64,
    pub accepted: u64,
    pub duplicates: u64,
    pub refused: u64,
    pub unresolved: u64,
}
pub const VERSION: u32 = 1;
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub version: u32,
    pub end: End,
    pub why: Option<String>,
    pub fingerprint: Option<types::Fingerprint>,
    pub anchor_start: f64,
    pub anchor: f64,
    pub spend: Option<Spend>,
    pub budget: u64,
    pub replays: u64,
    pub before: Size,
    pub best: Edits,
    pub after: Size,
    pub witness: Option<String>,
    pub regenerated: Option<Regenerated>,
    pub passes: BTreeMap<String, Tally>,
    pub tried: Vec<Tried>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Regenerated {
    pub logs: Logs,
    pub length: usize,
    pub size: Size,
    pub witness: Option<String>,
}
#[must_use]
pub fn answered(given: &Logs, used: &Logs) -> Logs {
    if given.is_empty() {
        return used.clone();
    }
    given
        .iter()
        .map(|(name, g)| {
            let u = used.get(name).map_or(&[][..], Vec::as_slice);
            let kept = g.iter().zip(u).take_while(|(a, b)| a == b).count();
            (name.clone(), g[..kept].to_vec())
        })
        .collect()
}
#[must_use]
pub fn shortlex_lt(a: &Logs, b: &Logs) -> bool {
    let len = |l: &Logs| l.values().map(Vec::len).sum::<usize>();
    let flat = |l: &Logs| -> Vec<(String, u64, u64)> {
        l.iter()
            .flat_map(|(n, v)| v.iter().map(move |d| (n.clone(), rank(d).0, rank(d).1)))
            .collect()
    };
    match len(a).cmp(&len(b)) {
        std::cmp::Ordering::Less => true,
        std::cmp::Ordering::Greater => false,
        std::cmp::Ordering::Equal => flat(a) < flat(b),
    }
}
fn rank(d: &Decision) -> (u64, u64) {
    match *d {
        Decision::Bits { value } => (0, value),
        Decision::Choose { value, .. } => (1, value),
        Decision::Chance { value, .. } => (2, u64::from(value)),
        Decision::Unit { bits } => (3, bits),
    }
}
fn lowered(d: &Decision) -> Vec<Decision> {
    let halves = |v: u64| -> Vec<u64> {
        let mut out = Vec::new();
        if v > 0 {
            out.push(0);
            let mut h = v / 2;
            while h > 0 && h < v {
                out.push(h);
                h /= 2;
            }
        }
        out.dedup();
        out
    };
    match *d {
        Decision::Bits { value } => {
            halves(value).into_iter().map(|v| Decision::Bits { value: v }).collect()
        }
        Decision::Choose { n, value } => {
            halves(value).into_iter().map(|v| Decision::Choose { n, value: v }).collect()
        }
        Decision::Chance { p_bits, value: true } => {
            vec![Decision::Chance { p_bits, value: false }]
        }
        Decision::Chance { .. } => Vec::new(),
        Decision::Unit { bits } => halves(bits)
            .into_iter()
            .map(|v| Decision::Unit { bits: v })
            .filter(|u| {
                matches!(
                    u, Decision::Unit { bits } if f64::from_bits(* bits).is_finite()
                )
            })
            .collect(),
    }
}
fn sizes(n: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut s = n / 2;
    if n == 1 {
        s = 1;
    }
    while s >= 1 {
        out.push(s);
        if s == 1 {
            break;
        }
        s /= 2;
    }
    out
}
struct Search<'a, L: Lab> {
    lab: &'a mut L,
    opts: Options,
    record: Record,
    seen: BTreeSet<String>,
    anchor: Anchor,
    spend: Spend,
}
enum Halt {
    Budget,
    Stopped,
    Error(String),
}
pub fn search(anchor: f64, opts: Options, lab: &mut impl Lab, mut record: Record) -> Record {
    record.version = VERSION;
    record.budget = opts.replays;
    record.anchor_start = anchor;
    record.anchor = anchor;
    record.before = lab.size(&Edits::default());
    record.after = lab.size(&record.best);
    let mut s = Search {
        lab,
        opts,
        record,
        seen: BTreeSet::new(),
        anchor: Anchor(anchor),
        spend: Spend::default(),
    };
    let halt = s.run();
    s.record.end = match &halt {
        None => End::Done,
        Some(Halt::Budget) => End::Budget,
        Some(Halt::Stopped) => End::Stopped,
        Some(Halt::Error(_)) => End::Error,
    };
    s.record.why = match halt {
        None => None,
        Some(Halt::Budget) => Some(format!("the budget of {} replays", s.opts.replays)),
        Some(Halt::Stopped) => Some("the wall-clock cap".into()),
        Some(Halt::Error(e)) => Some(e),
    };
    let _ = s.save();
    s.record
}
impl<L: Lab> Search<'_, L> {
    fn save(&mut self) -> Result<(), Halt> {
        self.record.anchor = self.anchor.0;
        self.record.spend = Some(self.spend);
        let r = self.record.clone();
        self.lab.save(&r).map_err(Halt::Error)
    }
    fn run(&mut self) -> Option<Halt> {
        if let Err(h) = self.save() {
            return Some(h);
        }
        loop {
            let mut any = false;
            for pass in [
                Pass::Incarnations,
                Pass::Faults,
                Pass::Intents,
                Pass::Workers,
                Pass::Values,
                Pass::Ballast,
            ] {
                match self.pass(pass) {
                    Ok(a) => any |= a,
                    Err(h) => return Some(h),
                }
            }
            if !any {
                break;
            }
        }
        if self.opts.regenerate
            && let Err(h) = self.regenerate()
        {
            return Some(h);
        }
        None
    }
    fn pass(&mut self, pass: Pass) -> Result<bool, Halt> {
        let mut any = false;
        let groups = self.lab.units(pass, &self.record.best).len();
        for g in 0..groups {
            let group =
                |s: &Self| s.lab.units(pass, &s.record.best).into_iter().nth(g).unwrap_or_default();
            let n = group(self).len();
            for size in sizes(n) {
                let mut end = group(self).len();
                while end > 0 {
                    let units = group(self);
                    end = end.min(units.len());
                    let start = end.saturating_sub(size);
                    let mut edits = self.record.best.clone();
                    for Unit(u) in &units[start..end] {
                        edits.faults.extend(&u.faults);
                        edits.txns.extend(&u.txns);
                        edits.values.extend(&u.values);
                        edits.ballast.extend(&u.ballast);
                        edits.ballast_values |= u.ballast_values;
                    }
                    any |= self.candidate(pass, &Candidate::Edits { edits })?;
                    end = start;
                }
            }
        }
        Ok(any)
    }
    fn candidate(&mut self, pass: Pass, c: &Candidate) -> Result<bool, Halt> {
        let key = format!("{pass:?}");
        let hash = c.hash();
        if !self.seen.insert(hash.clone()) {
            self.record.passes.entry(key).or_default().duplicates += 1;
            return Ok(false);
        }
        let size = match c {
            Candidate::Edits { edits } => {
                let size = self.lab.size(edits);
                if !size.shorter_than(&self.record.after) {
                    return Ok(false);
                }
                size
            }
            Candidate::Regenerated { .. } => Size::default(),
        };
        if self.lab.admitted(c).is_err() {
            self.record.passes.entry(key).or_default().refused += 1;
            return Ok(false);
        }
        let n = self.record.tried.len() as u64;
        let unattributed = match c {
            Candidate::Edits { edits } => self.lab.unattributed(edits),
            Candidate::Regenerated { .. } => 0,
        };
        let mut tried = Tried {
            n,
            pass: Some(pass),
            hash,
            size,
            unattributed,
            trial: Trial::charged(&mut self.spend, self.anchor.0),
            ..Tried::default()
        };
        let mut witness: Option<(String, Option<Size>, Option<Logs>)> = None;
        let mut halt: Option<Halt> = None;
        let accepted = loop {
            match tried.trial.next() {
                gauntlet::Next::Done(a) => break a,
                gauntlet::Next::Replay => {}
            }
            let stopping = if self.record.replays >= self.opts.replays {
                Some(Halt::Budget)
            } else if self.lab.stop() {
                Some(Halt::Stopped)
            } else {
                None
            };
            if let Some(h) = stopping {
                if tried.trial.accepted {
                    halt = Some(h);
                    break true;
                }
                self.record.tried.push(tried);
                return Err(h);
            }
            let at = format!("run/{n}/{}", tried.trial.evidence.replays);
            let r = self.lab.replay(c, &at);
            self.record.replays += 1;
            if tried.divergence.is_none() {
                tried.divergence.clone_from(&r.divergence);
            }
            let failed = match &r.outcome {
                Outcome::Failed => true,
                Outcome::Missed => false,
                Outcome::HarnessError(e) => {
                    let h = Halt::Error(format!("candidate {n}, replay at {at}: {e}"));
                    if tried.trial.accepted {
                        halt = Some(h);
                        break true;
                    }
                    self.record.tried.push(tried);
                    return Err(h);
                }
            };
            if !failed && !r.unmet.is_empty() && tried.trial.accepted {
                tried.unmet.clone_from(&r.unmet);
                break true;
            }
            if !failed && !r.unmet.is_empty() {
                tried.unmet.clone_from(&r.unmet);
                tried.divergence.clone_from(&r.divergence);
                self.record.passes.entry(key).or_default().unresolved += 1;
                self.lab.judged(&tried);
                self.record.tried.push(tried);
                self.save()?;
                return Ok(false);
            }
            if failed {
                let better = match (&witness, &r.size) {
                    (None, _) => true,
                    (Some((_, Some(w), _)), Some(s)) => s.shorter_than(w),
                    _ => false,
                };
                if better && let Some(d) = &r.dir {
                    witness = Some((d.clone(), r.size, r.logs.clone()));
                }
            }
            tried.trial.record(failed);
        };
        let entry = self.record.passes.entry(key).or_default();
        entry.judged += 1;
        tried.witness = witness.as_ref().map(|w| w.0.clone());
        let mut take = accepted;
        if accepted {
            match c {
                Candidate::Edits { edits } => {
                    assert!(
                        size.shorter_than(&self.record.after),
                        "a candidate is never longer than the best so far"
                    );
                    self.record.best = edits.clone();
                    self.record.after = size;
                    self.record.witness = tried.witness.clone();
                }
                Candidate::Regenerated { logs } => {
                    let (wdir, wsize, wlogs) = witness.clone().unwrap_or_default();
                    let wsize = wsize.unwrap_or_default();
                    let used = wlogs.map_or_else(|| logs.clone(), |u| answered(logs, &u));
                    tried.size = wsize;
                    let fits = match &self.record.regenerated {
                        None => true,
                        Some(best) => {
                            shortlex_lt(&used, &best.logs) && wsize.no_longer_than(&best.size)
                        }
                    };
                    take = fits;
                    if fits {
                        self.record.regenerated = Some(Regenerated {
                            length: used.values().map(Vec::len).sum(),
                            logs: used,
                            size: wsize,
                            witness: Some(wdir),
                        });
                    }
                }
            }
            if take {
                self.anchor.raise(&tried.trial.evidence);
                self.record.passes.entry(format!("{pass:?}")).or_default().accepted += 1;
            }
        }
        tried.accepted = take;
        self.lab.judged(&tried);
        self.record.tried.push(tried);
        self.save()?;
        match halt {
            Some(h) => Err(h),
            None => Ok(take),
        }
    }
    fn regenerate(&mut self) -> Result<(), Halt> {
        if !self.candidate(Pass::Regenerate, &Candidate::Regenerated { logs: Logs::new() })? {
            return Ok(());
        }
        loop {
            let mut any = false;
            let names: Vec<String> = self
                .record
                .regenerated
                .as_ref()
                .map(|r| r.logs.keys().cloned().collect())
                .unwrap_or_default();
            for name in names {
                any |= self.delete_chunks(&name)?;
                any |= self.lower(&name)?;
            }
            if !any {
                return Ok(());
            }
        }
    }
    fn incumbent_logs(&self) -> Logs {
        self.record.regenerated.as_ref().map(|r| r.logs.clone()).unwrap_or_default()
    }
    fn delete_chunks(&mut self, name: &str) -> Result<bool, Halt> {
        let mut any = false;
        let n = self.incumbent_logs().get(name).map_or(0, Vec::len);
        for size in sizes(n) {
            let mut end = self.incumbent_logs().get(name).map_or(0, Vec::len);
            while end > 0 {
                let mut logs = self.incumbent_logs();
                let log = logs.entry(name.to_string()).or_default();
                end = end.min(log.len());
                let start = end.saturating_sub(size);
                log.drain(start..end);
                any |= self.candidate(Pass::Regenerate, &Candidate::Regenerated { logs })?;
                end = start;
            }
        }
        Ok(any)
    }
    fn lower(&mut self, name: &str) -> Result<bool, Halt> {
        let mut any = false;
        let n = self.incumbent_logs().get(name).map_or(0, Vec::len);
        for i in 0..n {
            let Some(d) = self.incumbent_logs().get(name).and_then(|l| l.get(i).copied()) else {
                break;
            };
            for smaller in lowered(&d) {
                let mut logs = self.incumbent_logs();
                if let Some(slot) = logs.get_mut(name).and_then(|l| l.get_mut(i)) {
                    *slot = smaller;
                }
                if self.candidate(Pass::Regenerate, &Candidate::Regenerated { logs })? {
                    any = true;
                    break;
                }
            }
        }
        Ok(any)
    }
}
