use super::dd::{self, Config, Isolated};
use super::faults::{Destination, Fault, Timeline};
use super::logs::{Logs, Ranker};
pub use super::stats::Reading;
use super::stats::{self, Effect, Point, Verdict};
use crate::rate::{Evidence, Trial};
use crate::replay::Plan;
use crate::swarm::Draw;
use random::{Choices, Stream};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Variant {
    Recorded,
    Keeping(Config),
    MovedStep { fault: usize, to: usize },
    MovedDisk { fault: usize, nth: u64 },
    Cut { k: usize, branch: u64 },
    Boost { k: usize, branch: u64, draw: Draw },
}
#[derive(Debug, Clone)]
pub struct Replayed {
    pub trial: Trial,
    pub logs: Logs,
    pub unmet: bool,
    pub dir: Option<String>,
}
pub trait Lab {
    fn replay(&mut self, variant: &Variant, at: &str) -> Replayed;
    fn stop(&self) -> bool;
    fn save(&mut self, record: &Record) -> Result<(), String>;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub with: u32,
    pub without: u32,
    pub grid: usize,
    pub refine: usize,
    pub dd_budget: usize,
    pub seed: u64,
    pub boost_pool: usize,
    pub boost_holdout: u32,
    pub max_without: u32,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sizing {
    pub needed: Option<u32>,
    pub replays: u32,
    pub short: Option<String>,
}
pub const BOOST_FLOOR: f64 = 0.30;
impl Default for Options {
    fn default() -> Options {
        Options {
            with: stats::WITH,
            without: stats::WITHOUT,
            grid: 5,
            refine: 4,
            dd_budget: 32,
            seed: 0,
            boost_pool: 16,
            boost_holdout: stats::WITH,
            max_without: stats::MAX_WITHOUT,
        }
    }
}
#[derive(Debug, Clone)]
pub struct Inputs {
    pub plan: Plan,
    pub faults: Vec<Fault>,
    pub timeline: Timeline,
    pub counts: super::faults::Counts,
    pub anchor: Option<Evidence>,
    pub logs: Logs,
    pub cut_refused: Option<String>,
    pub mix: Mix,
}
#[derive(Debug, Clone, Default)]
pub struct Mix {
    pub draw: Option<Draw>,
    pub configured: Vec<String>,
    pub cluster: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Base {
    pub source: String,
    pub evidence: Evidence,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Perturbed {
    pub fault: usize,
    pub to: Vec<u64>,
    pub evidence: Evidence,
    pub unmet: u32,
    pub effect: Option<Effect>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Curve {
    pub points: Vec<Point>,
    pub reading: Option<Reading>,
    pub refused: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Isolation {
    pub none: Option<(Evidence, Verdict)>,
    pub isolated: Option<Isolated>,
    pub refused: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Candidate {
    pub k: Option<usize>,
    pub branch: u64,
    pub evidence: Evidence,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Boost {
    pub ran: bool,
    pub raise: Vec<String>,
    pub draw: Option<Draw>,
    pub candidates: Vec<Candidate>,
    pub winner: Option<usize>,
    pub holdout: Evidence,
    pub adopted: bool,
    pub run: Option<String>,
    pub menu: Option<Draw>,
    pub refused: Option<String>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum End {
    #[default]
    Running,
    Done,
    Stopped,
    Error,
}
pub const VERSION: u32 = 1;
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub version: u32,
    pub end: End,
    pub why: Option<String>,
    pub fingerprint: Option<types::Fingerprint>,
    pub depends: Vec<usize>,
    pub suppresses: Vec<usize>,
    pub timing: Vec<usize>,
    pub base: Option<Base>,
    pub scores: Vec<usize>,
    pub removed: Vec<Perturbed>,
    pub moved: Vec<Perturbed>,
    pub curve: Curve,
    pub dd: Isolation,
    pub boost: Boost,
    pub sizing: Sizing,
    pub faults: Vec<Fault>,
}
enum Stop {
    Cap,
    Error(String),
}
impl From<String> for Stop {
    fn from(e: String) -> Stop {
        Stop::Error(e)
    }
}
struct Search<'a, L: Lab> {
    lab: &'a mut L,
    inputs: &'a Inputs,
    opts: Options,
    ranker: Ranker,
    rec: Record,
    last: Option<(Option<String>, bool)>,
}
impl<L: Lab> Search<'_, L> {
    fn replays(
        &mut self,
        v: &dyn Fn(u32) -> Variant,
        n: u32,
        at: &str,
        mut note: impl FnMut(&mut Record, bool, bool),
    ) -> Result<Evidence, Stop> {
        let mut e = Evidence::default();
        for i in 0..n {
            self.one(&v(i), &format!("{at}/{i}"), &mut e, &mut note)?;
        }
        Ok(e)
    }
    fn one(
        &mut self,
        v: &Variant,
        at: &str,
        e: &mut Evidence,
        note: &mut impl FnMut(&mut Record, bool, bool),
    ) -> Result<bool, Stop> {
        if self.lab.stop() {
            return Err(Stop::Cap);
        }
        let r = self.lab.replay(v, at);
        let failed = match r.trial {
            Trial::Failed => true,
            Trial::Missed => false,
            Trial::HarnessError(err) => return Err(Stop::Error(format!("{at}: {err}"))),
        };
        self.ranker.add(r.logs, failed);
        self.last = Some((r.dir, failed));
        e.record(failed);
        note(&mut self.rec, failed, r.unmet);
        self.lab.save(&self.rec)?;
        Ok(r.unmet)
    }
    fn verdict(&mut self, v: &Variant, at: &str) -> Result<(Evidence, Verdict), Stop> {
        let mut e = Evidence::default();
        loop {
            if let Some(verdict) = stats::verdict(&e) {
                return Ok((e, verdict));
            }
            let i = e.replays;
            if self.one(v, &format!("{at}/{i}"), &mut e, &mut |_, _, _| {})? {
                return Ok((e, Verdict::Unresolved));
            }
        }
    }
    fn judged(base: Evidence, e: Evidence, unmet: u32) -> Effect {
        if unmet > 0 { Effect::NotShown } else { stats::effect(base, e) }
    }
    fn all(&self) -> Config {
        self.inputs.faults.iter().map(|f| f.id).collect()
    }
    fn base(&mut self) -> Result<Evidence, Stop> {
        if let Some(a) = self.inputs.anchor {
            self.rec.base = Some(Base { source: "anchor".into(), evidence: a });
            self.lab.save(&self.rec)?;
            return Ok(a);
        }
        self.rec.base = Some(Base { source: "measured".into(), evidence: Evidence::default() });
        self.replays(&|_| Variant::Recorded, self.opts.with, "base", |r, failed, _| {
            if let Some(b) = &mut r.base {
                b.evidence.record(failed);
            }
        })
    }
    fn next(&mut self, done: &BTreeSet<usize>) -> Option<usize> {
        self.rec.scores = self.ranker.scores(&self.inputs.faults);
        self.ranker.rank(&self.inputs.faults).into_iter().find(|i| !done.contains(i))
    }
    fn removals(&mut self, base: Evidence) -> Result<(), Stop> {
        let mut done = BTreeSet::new();
        while let Some(i) = self.next(&done) {
            done.insert(i);
            let id = self.inputs.faults[i].id;
            let keep: Config = self.all().into_iter().filter(|&f| f != id).collect();
            self.rec.removed.push(Perturbed { fault: id, ..Perturbed::default() });
            let v = Variant::Keeping(keep);
            let e = self.replays(
                &|_| v.clone(),
                self.rec.sizing.replays,
                &format!("remove/{id}"),
                |r, f, u| {
                    if let Some(p) = r.removed.last_mut() {
                        p.evidence.record(f);
                        p.unmet += u32::from(u);
                    }
                },
            )?;
            let unmet = self.rec.removed.last().map_or(0, |p| p.unmet);
            let effect = Self::judged(base, e, unmet);
            if let Some(p) = self.rec.removed.last_mut() {
                p.effect = Some(effect);
            }
            match effect {
                Effect::Depends => self.rec.depends.push(id),
                Effect::Suppresses => self.rec.suppresses.push(id),
                Effect::NotShown => {}
            }
            self.lab.save(&self.rec)?;
        }
        Ok(())
    }
    fn places(&self, f: &Fault) -> Option<Vec<Variant>> {
        let stream = Stream::root(self.opts.seed).fork(&format!("causes/move/{}", f.id));
        let mut c = Choices::live(stream);
        let i = self.inputs;
        let within = super::faults::destinations(f, &i.plan, &i.timeline, &i.counts);
        if within.is_empty() {
            return None;
        }
        let moves = (0..self.rec.sizing.replays).map(|_| match *c.pick(&within) {
            Destination::Point(to) => Variant::MovedStep { fault: f.id, to },
            Destination::Nth(nth) => Variant::MovedDisk { fault: f.id, nth },
        });
        Some(moves.collect())
    }
    fn moves(&mut self, base: Evidence) -> Result<(), Stop> {
        for i in self.ranker.rank(&self.inputs.faults) {
            let f = &self.inputs.faults[i];
            let Some(places) = self.places(f) else { continue };
            let id = f.id;
            let to: Vec<u64> = places
                .iter()
                .map(|v| match v {
                    Variant::MovedStep { to, .. } => u64::try_from(*to).unwrap_or(u64::MAX),
                    Variant::MovedDisk { nth, .. } => *nth,
                    _ => unreachable!("a move is a step's or a disk fault's"),
                })
                .collect();
            self.rec.moved.push(Perturbed { fault: id, to, ..Perturbed::default() });
            let n = u32::try_from(places.len()).unwrap_or(u32::MAX);
            let e = self.replays(
                &|j| places[j as usize].clone(),
                n,
                &format!("move/{id}"),
                |r, f, u| {
                    if let Some(p) = r.moved.last_mut() {
                        p.evidence.record(f);
                        p.unmet += u32::from(u);
                    }
                },
            )?;
            let unmet = self.rec.moved.last().map_or(0, |p| p.unmet);
            let effect = Self::judged(base, e, unmet);
            if let Some(p) = self.rec.moved.last_mut() {
                p.effect = Some(effect);
            }
            if effect == Effect::Depends {
                self.rec.timing.push(id);
            }
            self.lab.save(&self.rec)?;
        }
        Ok(())
    }
    fn curve(&mut self) -> Result<(), Stop> {
        if let Some(why) = &self.inputs.cut_refused {
            self.rec.curve.refused = Some(why.clone());
            self.lab.save(&self.rec)?;
            return Ok(());
        }
        let n = self.inputs.timeline.transactions();
        let without = self.opts.without;
        let mut halt: Option<Stop> = None;
        let (grid, refine) = (self.opts.grid, self.opts.refine);
        let (points, reading, _) = stats::curve(n, grid, refine, |k| {
            let cut = |b: u32| Variant::Cut { k, branch: u64::from(b) };
            match self.replays(&cut, without, &format!("curve/{k}"), |_, _, _| {}) {
                Ok(e) => {
                    self.rec.curve.points.push(Point { k, evidence: e });
                    Ok(e)
                }
                Err(h) => {
                    halt = Some(h);
                    Err("halted".into())
                }
            }
        });
        if let Some(h) = halt {
            return Err(h);
        }
        self.rec.curve.points = points;
        self.rec.curve.reading = Some(reading);
        self.lab.save(&self.rec)?;
        Ok(())
    }
    fn raise(&self) -> BTreeSet<String> {
        let faults = &self.inputs.faults;
        let ids: Vec<usize> = if self.rec.depends.is_empty() {
            faults.iter().map(|f| f.id).filter(|i| !self.rec.suppresses.contains(i)).collect()
        } else {
            self.rec.depends.clone()
        };
        ids.iter().filter_map(|&i| faults.get(i)).map(|f| f.package.clone()).collect()
    }
    fn boost(&mut self, base: Evidence) -> Result<(), Stop> {
        let anchor = base.lower_bound();
        if anchor >= BOOST_FLOOR {
            return Ok(());
        }
        let mix = &self.inputs.mix;
        let raise = self.raise();
        let refused = self.inputs.cut_refused.clone();
        let configured: Vec<&str> = mix.configured.iter().map(String::as_str).collect();
        let needs = if mix.cluster {
            |_: &str| -> &'static [&'static str] { &[] }
        } else {
            crate::swarm::embedded_needs
        };
        let draw =
            crate::swarm::boosted(mix.draw.as_ref(), &configured, &raise, needs, mix.cluster);
        self.rec.boost.raise = raise.into_iter().collect();
        let draw = match (refused, draw) {
            (Some(why), _) => {
                self.rec.boost.refused = Some(why);
                return self.lab.save(&self.rec).map_err(Stop::from);
            }
            (None, None) => {
                self.rec.boost.refused = Some(format!(
                    "no mix to shift: none of {:?} is a package the config configures at a level \
                     it can be raised from",
                    self.rec.boost.raise
                ));
                return self.lab.save(&self.rec).map_err(Stop::from);
            }
            (None, Some(d)) => d,
        };
        self.rec.boost.ran = true;
        self.rec.boost.draw = Some(draw.clone());
        let n = self.inputs.timeline.transactions();
        let lo = match self.rec.curve.reading {
            Some(Reading::Rise { to, .. }) => to.min(n),
            _ => 0,
        };
        let mut c = Choices::live(Stream::root(self.opts.seed).fork("causes/boost"));
        let mut candidates = vec![Candidate::default()];
        for j in 1..self.opts.boost_pool.max(1) {
            let span = u64::try_from(n - lo + 1).unwrap_or(u64::MAX);
            let k = lo + usize::try_from(c.choose(span)).unwrap_or(0);
            candidates.push(Candidate { k: Some(k), branch: j as u64, ..Candidate::default() });
        }
        self.rec.boost.candidates = candidates;
        self.lab.save(&self.rec)?;
        let variant = |cand: &Candidate| match cand.k {
            None => Variant::Recorded,
            Some(k) => Variant::Boost { k, branch: cand.branch, draw: draw.clone() },
        };
        let mut alive: Vec<usize> = (0..self.rec.boost.candidates.len()).collect();
        let mut per_round = 2u32;
        while alive.len() > 1 {
            for &idx in &alive {
                let v = variant(&self.rec.boost.candidates[idx]);
                for _ in 0..per_round {
                    let i = self.rec.boost.candidates[idx].evidence.replays;
                    let mut e = Evidence::default();
                    self.one(&v, &format!("boost/{idx}/{i}"), &mut e, &mut |r, f, _| {
                        r.boost.candidates[idx].evidence.record(f);
                    })?;
                }
            }
            let cands = &self.rec.boost.candidates;
            alive.sort_by(|&a, &b| {
                let (x, y) = (cands[a].evidence, cands[b].evidence);
                (u64::from(y.failures) * u64::from(x.replays))
                    .cmp(&(u64::from(x.failures) * u64::from(y.replays)))
            });
            alive.truncate(alive.len().div_ceil(2));
            per_round = per_round.saturating_mul(2);
        }
        let winner = alive[0];
        self.rec.boost.winner = Some(winner);
        if self.rec.boost.candidates[winner].k.is_none() {
            self.rec.boost.refused = Some(
                "the race's winner is the recorded plan, its mix unshifted: no boost to adopt"
                    .into(),
            );
            return self.lab.save(&self.rec).map_err(Stop::from);
        }
        let v = variant(&self.rec.boost.candidates[winner]);
        let mut first: Option<String> = None;
        for i in 0..self.opts.boost_holdout {
            let mut e = Evidence::default();
            self.one(&v, &format!("boost/holdout/{i}"), &mut e, &mut |r, f, _| {
                r.boost.holdout.record(f);
            })?;
            if first.is_none()
                && let Some((dir, true)) = self.last.take()
            {
                first = dir;
            }
        }
        let holdout = self.rec.boost.holdout;
        self.rec.boost.adopted = holdout.failures > 0 && holdout.lower_bound() > anchor;
        if self.rec.boost.adopted {
            self.rec.boost.run = first;
        }
        if self.rec.boost.adopted {
            self.rec.boost.menu = Some(draw);
        }
        self.lab.save(&self.rec)?;
        Ok(())
    }
    fn dd(&mut self, base: Evidence) -> Result<(), Stop> {
        if stats::verdict(&base) != Some(Verdict::Fails) {
            self.rec.dd.refused = Some(format!(
                "the recorded plan is not shown to fail ({} of {} replays): there is no failing \
                 configuration to isolate from (a rare failure is raised first, by the boost)",
                base.failures, base.replays
            ));
            self.lab.save(&self.rec)?;
            return Ok(());
        }
        let (e, v) = self.verdict(&Variant::Keeping(Config::new()), "dd/none")?;
        self.rec.dd.none = Some((e, v.clone()));
        if v != Verdict::Passes {
            self.rec.dd.refused = Some(
                "the plan with every fault removed still fails: the failure depends on no \
                 recorded fault"
                    .into(),
            );
            self.lab.save(&self.rec)?;
            return Ok(());
        }
        let mut halt: Option<Stop> = None;
        let mut j = 0usize;
        let all = self.all();
        let isolated = dd::dd(Config::new(), all, self.opts.dd_budget, |c| {
            let at = format!("dd/{j}");
            j += 1;
            match self.verdict(&Variant::Keeping(c.clone()), &at) {
                Ok((_, v)) => Ok(v),
                Err(h) => {
                    halt = Some(h);
                    Err("halted".into())
                }
            }
        });
        self.rec.dd.isolated = Some(isolated);
        self.lab.save(&self.rec)?;
        halt.map_or(Ok(()), Err)
    }
    fn run(&mut self) -> Result<(), Stop> {
        self.lab.save(&self.rec)?;
        let base = self.base()?;
        self.rec.sizing = sizing(base, &self.opts);
        self.lab.save(&self.rec)?;
        self.removals(base)?;
        self.moves(base)?;
        self.curve()?;
        self.boost(base)?;
        self.dd(base)
    }
}
#[must_use]
pub fn sizing(base: Evidence, opts: &Options) -> Sizing {
    let needed = stats::sized(base);
    match needed {
        Some(n) if n <= opts.max_without => {
            Sizing { needed, replays: n.max(opts.without), short: None }
        }
        Some(n) => Sizing {
            needed,
            replays: opts.without,
            short: Some(format!(
                "base too low to show dependence within the budget: needs {n} replays per \
                 removed or moved fault, has {}",
                opts.max_without
            )),
        },
        None => Sizing {
            needed,
            replays: opts.without,
            short: Some(format!(
                "base too low to show dependence: {} of {} replays failed, a lower bound of 0, \
                 which no count of replays without a fault can fall below",
                base.failures, base.replays
            )),
        },
    }
}
pub fn search(inputs: &Inputs, opts: Options, lab: &mut impl Lab, record: Record) -> Record {
    let mut ranker = Ranker::default();
    ranker.add(inputs.logs.clone(), true);
    let rec = Record { version: VERSION, faults: inputs.faults.clone(), ..record };
    let mut s = Search { lab, inputs, opts, ranker, rec, last: None };
    (s.rec.end, s.rec.why) = match s.run() {
        Ok(()) => (End::Done, None),
        Err(Stop::Cap) => (End::Stopped, Some("time-limit".into())),
        Err(Stop::Error(e)) => (End::Error, Some(e)),
    };
    let _ = s.lab.save(&s.rec);
    s.rec
}
