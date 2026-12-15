pub mod deps;
pub mod sub;
pub use deps::{MicroOps, Operations, event_groups, may_overlap};
use history::Entry;
use std::collections::BTreeMap;
pub use sub::{Removal, Unnumbered, build, renumberable};
use types::{Fingerprint, Validity};
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Certified {
    Accepted,
    Rejected(String),
    NotApplicable,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub validity: Validity,
    pub fingerprint: Fingerprint,
    pub at: u64,
    pub since: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judgement {
    pub validity: Validity,
    pub fingerprint: Option<Fingerprint>,
    pub findings: Vec<Found>,
    pub certified: Certified,
}
pub trait Judge {
    fn judge(&mut self, entries: &[Entry]) -> Option<Judgement>;
    fn made_by_absence(&self, _f: &Fingerprint) -> bool {
        false
    }
    fn reads_values(&self) -> bool {
        false
    }
    fn together(&self, _entries: &[Entry]) -> Vec<Vec<u64>> {
        Vec::new()
    }
}
impl<F: FnMut(&[Entry]) -> Option<Judgement>> Judge for F {
    fn judge(&mut self, entries: &[Entry]) -> Option<Judgement> {
        self(entries)
    }
}
pub const CHECKER_ERROR: &str = "checker-error";
pub const HARNESS_ERRORS: [&str; 3] = [CHECKER_ERROR, "unusable", "no-analyzer"];
fn harness_error(f: &Found) -> bool {
    f.fingerprint.family == types::ClassFamily::Harness
        && HARNESS_ERRORS.contains(&f.fingerprint.class.as_str())
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fate {
    Kept,
    Lost,
    New(Vec<Fingerprint>),
    Harness(Fingerprint),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Goal(Judgement);
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    NotFailing(Validity),
    CheckerError(String),
    Unnumbered(Unnumbered),
    Stopped,
    Harness(Fingerprint),
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::NotFailing(v) => {
                write!(f, "the history's verdict is {v:?}: nothing to shrink")
            }
            Refusal::CheckerError(e) => {
                write!(f, "the failure's certificate was rejected (a checker error): {e}")
            }
            Refusal::Unnumbered(u) => write!(f, "the history cannot be renumbered: {u}"),
            Refusal::Stopped => write!(f, "stopped before the history was judged"),
            Refusal::Harness(fp) => write!(f, "its verdict is Tahqiq's own failure {fp}"),
        }
    }
}
impl Goal {
    pub fn new(j: Judgement) -> Result<Goal, Refusal> {
        if j.validity != Validity::Invalid || j.fingerprint.is_none() {
            return Err(Refusal::NotFailing(j.validity));
        }
        if let Certified::Rejected(e) = &j.certified {
            return Err(Refusal::CheckerError(e.clone()));
        }
        if let Some(f) = j.findings.iter().find(|f| harness_error(f)) {
            return Err(Refusal::Harness(f.fingerprint.clone()));
        }
        Ok(Goal(j))
    }
    #[must_use]
    pub fn judgement(&self) -> &Judgement {
        &self.0
    }
    #[must_use]
    pub fn fate(
        &self,
        j: &Judgement,
        origin: &[u64],
        absence: &dyn Fn(&Fingerprint) -> bool,
    ) -> Fate {
        let g = &self.0;
        if let Some(f) = j.findings.iter().find(|f| harness_error(f)) {
            return Fate::Harness(f.fingerprint.clone());
        }
        if matches!(j.certified, Certified::Rejected(_))
            && let Some(f) = &j.fingerprint
        {
            return Fate::Harness(f.clone());
        }
        let known = |v: Validity, f: &Fingerprint| {
            g.findings.iter().any(|x| x.validity == v && x.fingerprint.same_failure(f))
        };
        let mut new: Vec<Fingerprint> = Vec::new();
        for f in &j.findings {
            if f.validity == Validity::Invalid
                && !known(f.validity, &f.fingerprint)
                && !absence(&f.fingerprint)
                && !new.contains(&f.fingerprint)
            {
                new.push(f.fingerprint.clone());
            }
        }
        if !new.is_empty() {
            return Fate::New(new);
        }
        let same = j.validity == g.validity && j.fingerprint == g.fingerprint;
        let place = |i: u64| usize::try_from(i).ok().and_then(|i| origin.get(i)).copied();
        let own = |f: &Found| {
            let at = place(f.at);
            let since = f.since.map(place);
            g.findings.iter().any(|x| {
                x.validity == f.validity
                    && x.fingerprint == f.fingerprint
                    && Some(x.at) == at
                    && x.since.map(Some) == since
            })
        };
        let nothing_else = j.findings.iter().all(own);
        let certified = match g.certified {
            Certified::Accepted => j.certified == Certified::Accepted,
            _ => true,
        };
        if same && nothing_else && certified { Fate::Kept } else { Fate::Lost }
    }
    #[must_use]
    pub fn accepts(&self, j: &Judgement, origin: &[u64]) -> bool {
        self.fate(j, origin, &|_| false) == Fate::Kept
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub candidates: u64,
}
pub const CANDIDATES: u64 = 20_000;
impl Default for Budget {
    fn default() -> Budget {
        Budget { candidates: CANDIDATES }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    Budget,
    Judge,
    Harness(Fingerprint),
}
#[derive(Debug, Clone, PartialEq)]
pub struct NewFailure {
    pub fingerprint: Fingerprint,
    pub entries: Vec<Entry>,
    pub origin: Vec<u64>,
    pub candidates: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Operations,
    MicroOps,
    Events,
}
impl Kind {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Kind::Operations => "operations",
            Kind::MicroOps => "micro-operations",
            Kind::Events => "events",
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    pub judged: u64,
    pub accepted: u64,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub entries: Vec<Entry>,
    pub origin: Vec<u64>,
    pub judgement: Judgement,
    pub goal: Judgement,
    pub tally: BTreeMap<Kind, Tally>,
    pub new_failures: Vec<NewFailure>,
    pub stopped: Option<Stop>,
}
impl Outcome {
    #[must_use]
    pub fn judged(&self) -> u64 {
        self.tally.values().map(|t| t.judged).sum()
    }
}
struct Search<'j, J: Judge + ?Sized> {
    judge: &'j mut J,
    goal: Goal,
    current: Vec<Entry>,
    origin: Vec<u64>,
    judgement: Judgement,
    budget: Budget,
    tally: BTreeMap<Kind, Tally>,
    new_failures: Vec<NewFailure>,
}
impl<J: Judge + ?Sized> Search<'_, J> {
    fn judged(&self) -> u64 {
        self.tally.values().map(|t| t.judged).sum()
    }
    fn try_removal(&mut self, kind: Kind, removal: &Removal) -> Result<bool, Stop> {
        if removal.is_empty() {
            return Ok(false);
        }
        if self.judged() >= self.budget.candidates {
            return Err(Stop::Budget);
        }
        let (entries, origin) = build(&self.current, removal);
        let origin: Vec<u64> = origin.iter().map(|&i| self.origin[i as usize]).collect();
        let j = self.judge.judge(&entries).ok_or(Stop::Judge)?;
        let t = self.tally.entry(kind).or_default();
        t.judged += 1;
        let judge = &*self.judge;
        let fate = self.goal.fate(&j, &origin, &|f| judge.made_by_absence(f));
        match fate {
            Fate::Kept => {
                t.accepted += 1;
                self.current = entries;
                self.origin = origin;
                self.judgement = j;
                Ok(true)
            }
            Fate::Lost => Ok(false),
            Fate::New(fingerprints) => {
                for fingerprint in fingerprints {
                    self.record(fingerprint, &entries, &origin);
                }
                Ok(false)
            }
            Fate::Harness(fingerprint) => {
                self.record(fingerprint.clone(), &entries, &origin);
                Err(Stop::Harness(fingerprint))
            }
        }
    }
    fn record(&mut self, fingerprint: Fingerprint, entries: &[Entry], origin: &[u64]) {
        match self.new_failures.iter_mut().find(|n| n.fingerprint == fingerprint) {
            Some(n) => n.candidates += 1,
            None => {
                self.new_failures.push(NewFailure {
                    fingerprint,
                    entries: entries.to_vec(),
                    origin: origin.to_vec(),
                    candidates: 1,
                });
            }
        }
    }
    fn units(&self, kind: Kind) -> Units {
        match kind {
            Kind::Operations => {
                let together = self.judge.together(&self.current);
                Units::Operations(Operations::with(&self.current, &together))
            }
            Kind::MicroOps => {
                Units::MicroOps(MicroOps::with(&self.current, self.judge.reads_values()))
            }
            Kind::Events => Units::Events(event_groups(&self.current)),
        }
    }
    fn sweep(&mut self, kind: Kind) -> Result<bool, Stop> {
        let mut changed = false;
        let mut units = self.units(kind);
        let mut size = (units.len() / 2).max(1);
        loop {
            let mut accepted = false;
            let mut end = units.len();
            while end > 0 {
                let start = end.saturating_sub(size);
                let removal = units.removal(start..end);
                if self.try_removal(kind, &removal)? {
                    accepted = true;
                    units = self.units(kind);
                    end = start.min(units.len());
                } else {
                    end = start;
                }
            }
            changed |= accepted;
            if size > 1 {
                size /= 2;
            } else if !accepted {
                return Ok(changed);
            }
        }
    }
}
enum Units {
    Operations(Operations),
    MicroOps(MicroOps),
    Events(Vec<std::collections::BTreeSet<u64>>),
}
impl Units {
    fn len(&self) -> usize {
        match self {
            Units::Operations(o) => o.units.len(),
            Units::MicroOps(m) => m.units.len(),
            Units::Events(g) => g.len(),
        }
    }
    fn removal(&self, range: std::ops::Range<usize>) -> Removal {
        match self {
            Units::Operations(o) => o.removal(range),
            Units::MicroOps(m) => m.removal(range.map(|i| m.units[i])),
            Units::Events(g) => Removal {
                entries: g[range].iter().flatten().copied().collect(),
                ..Removal::default()
            },
        }
    }
}
pub fn reduce<J: Judge + ?Sized>(
    entries: &[Entry],
    judge: &mut J,
    budget: Budget,
) -> Result<Outcome, Refusal> {
    renumberable(entries).map_err(Refusal::Unnumbered)?;
    let first = judge.judge(entries).ok_or(Refusal::Stopped)?;
    let goal = Goal::new(first.clone())?;
    let mut s = Search {
        judge,
        goal,
        current: entries.to_vec(),
        origin: (0..entries.len() as u64).collect(),
        judgement: first,
        budget,
        tally: BTreeMap::new(),
        new_failures: Vec::new(),
    };
    let stopped = (|| -> Result<(), Stop> {
        loop {
            let mut changed = false;
            for kind in [Kind::Operations, Kind::MicroOps, Kind::Events] {
                changed |= s.sweep(kind)?;
            }
            if !changed {
                return Ok(());
            }
        }
    })()
    .err();
    Ok(Outcome {
        entries: s.current,
        origin: s.origin,
        judgement: s.judgement,
        goal: s.goal.0,
        tally: s.tally,
        new_failures: s.new_failures,
        stopped,
    })
}
