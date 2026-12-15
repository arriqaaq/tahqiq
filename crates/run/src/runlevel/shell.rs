use super::edits::{Edits, Recording, Shrinker, Size, membership_holds};
use super::regen::{self, Regenerate};
use super::search::{self, Candidate, Lab, Pass, Record, Replayed, Unit};
use crate::causes::faults::{self, Counts, Fault};
use crate::config::{RunConfig, WorkloadConfig};
use crate::rate::{Trial, ceiling};
use crate::replay::{Bench, Plan};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Instant;
pub const RECORD: &str = "run.json";
pub const RUNS: &str = "run";
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    pub search: search::Options,
    pub deadline: Option<Instant>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Summary {
    pub ran: bool,
    pub refused: Option<Refusal>,
    pub end: search::End,
    pub why: Option<String>,
    pub record: String,
    pub witness: Option<String>,
    pub regenerated: Option<String>,
    pub before: Size,
    pub after: Size,
    pub replays: u64,
    pub anchor: (f64, f64),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Refusal {
    Rate,
    Child,
    Harness,
}
pub fn anchor(dir: &Path, binary: &str) -> Result<f64, String> {
    let f = crate::failure::FailureFile::read(dir).map_err(|_| {
        "no reproduction rate established (failure.toml): run `tahqiq reproduce --until-rate` \
         first, whose anchor the gauntlet judges candidates against"
            .to_string()
    })?;
    if f.outcome != "reproduced" || !f.is_rate() || f.without_damage {
        return Err(format!(
            "the established reproduction is no rate of the recorded failure ({}): run \
             `tahqiq reproduce --until-rate` first",
            f.summary
        ));
    }
    if f.binary.as_deref() != Some(binary) {
        return Err(format!(
            "the rate was established on {}, not on {binary}: reproduce on this build first",
            f.binary.as_deref().unwrap_or("an unknown build")
        ));
    }
    Ok(f.anchor.lower_bound().min(ceiling()))
}
pub fn gate(dir: &Path, binary: &str) -> Result<f64, String> {
    let floor = crate::causes::search::BOOST_FLOOR;
    let rare = match crate::failure::FailureFile::read(dir) {
        Ok(f)
            if f.outcome == "rejected"
                && f.is_rate()
                && !f.without_damage
                && f.binary.as_deref() == Some(binary) =>
        {
            format!(
                "the failure's discovery was rejected on this build ({}): it is rare",
                f.summary
            )
        }
        _ => {
            let anchor = anchor(dir, binary)?;
            if anchor >= floor {
                return Ok(anchor);
            }
            format!("the anchor {anchor:.3} is below {floor}")
        }
    };
    let boost = crate::causes::shell::adopted_run(dir).map_or_else(String::new, |b| {
        let b = b.strip_prefix(dir).unwrap_or(&b).display().to_string();
        format!("; a cause search adopted the boosted run {b}, which is shrunk once it has a rate")
    });
    Err(format!(
        "{rare}: the failure goes to `tahqiq causes` first, whose boost raises a low rate before \
         it is shrunk{boost}"
    ))
}
fn shrinker(cfg: &RunConfig) -> Box<Shrinker> {
    fn typed<W: workloads::Workload + 'static>(c: W::Config) -> Box<Shrinker>
    where
        W::Config: 'static,
    {
        Box::new(move |b: &history::Bytes| {
            let i: W::Intent = ciborium::from_reader(b.0.as_slice()).ok()?;
            let s = W::smaller_values(&c, &i)?;
            let mut out = Vec::new();
            ciborium::into_writer(&s, &mut out).ok()?;
            Some(history::Bytes(out))
        })
    }
    match &cfg.workload {
        WorkloadConfig::ListAppend(c) => typed::<workloads::list_append::ListAppend>(c.clone()),
        WorkloadConfig::Register(c) => typed::<workloads::register::Register>(c.clone()),
        WorkloadConfig::Timestamps(c) => typed::<workloads::timestamps::Timestamps>(c.clone()),
        WorkloadConfig::Ranges(c) => typed::<workloads::ranges::Ranges>(c.clone()),
        WorkloadConfig::Internal(c) => typed::<workloads::internal::Internal>(c.clone()),
        WorkloadConfig::Model(c) => typed::<workloads::model::ModelWorkload>(c.clone()),
        WorkloadConfig::Bank(_) | WorkloadConfig::Probes(_) | WorkloadConfig::Acks(_) => {
            Box::new(|_| None)
        }
    }
}
#[must_use]
pub fn run(dir: &Path, out: &Path, opts: &Options) -> Summary {
    let rel = |p: &Path| {
        p.strip_prefix(dir).map_or_else(|_| p.display().to_string(), |q| q.display().to_string())
    };
    let refused = |kind: Refusal, why: String| Summary {
        why: Some(why),
        refused: Some(kind),
        ..Summary::default()
    };
    if crate::manifest::Manifest::read(dir).is_ok_and(|m| m.parent.is_some()) {
        return refused(
            Refusal::Child,
            "not applicable: a fan-out or enumeration child replays as a child (its parent's \
             prefix and image), never as a variant of a plan; its crash image and history are \
             what is shrunk"
                .into(),
        );
    }
    let bench = match Bench::new(dir) {
        Ok(b) => b,
        Err(e) => return refused(Refusal::Harness, format!("not replayable: {e}")),
    };
    let anchor = match gate(dir, bench.binary()) {
        Ok(a) => a,
        Err(e) => return refused(Refusal::Rate, e),
    };
    let entries = bench.entries();
    let (plan, list) = faults::list(entries);
    let counts = match crate::causes::shell::counts(dir, &plan) {
        Ok(c) => c,
        Err(e) => return refused(Refusal::Harness, e),
    };
    let cfg = bench.config().clone();
    let shrink = shrinker(&cfg);
    let mut lab = Shell {
        bench: &bench,
        out: out.to_path_buf(),
        plan: &plan,
        faults: &list,
        counts: &counts,
        shrink: &*shrink,
        least: cfg.ballast.as_ref().map_or(0, |b| b.value_bytes[0]),
        nodes: cfg.spec.cluster.as_ref().map(|c| c.nodes),
        deadline: opts.deadline,
        problems: Vec::new(),
        incumbents: Incumbents::default(),
    };
    let _guard = bench.guard();
    let record = Record { fingerprint: bench.report().fingerprint.clone(), ..Record::default() };
    let record = search::search(anchor, opts.search, &mut lab, record);
    let under = |w: &Option<String>| w.as_ref().map(|w| rel(&out.join(w)));
    Summary {
        ran: true,
        refused: None,
        end: record.end,
        why: record.why.clone().or_else(|| lab.problems.first().cloned()),
        record: rel(&out.join(RECORD)),
        witness: under(&record.witness),
        regenerated: record.regenerated.as_ref().and_then(|r| under(&r.witness)),
        before: record.before,
        after: record.after,
        replays: record.replays,
        anchor: (record.anchor_start, record.anchor),
    }
}
struct Shell<'a> {
    bench: &'a Bench,
    out: PathBuf,
    plan: &'a Plan,
    faults: &'a [Fault],
    counts: &'a Counts,
    shrink: &'a Shrinker,
    least: u32,
    nodes: Option<u32>,
    deadline: Option<Instant>,
    problems: Vec<String>,
    incumbents: Incumbents,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Incumbents {
    edits: Option<u64>,
    regenerated: Option<u64>,
}
fn prunable(tried: &search::Tried, replays: &[String], incumbents: &mut Incumbents) -> Vec<String> {
    let own = format!("run/{}", tried.n);
    if !tried.accepted {
        return vec![own];
    }
    let mut out: Vec<String> = replays
        .iter()
        .filter(|r| !tried.witness.as_ref().is_some_and(|w| Path::new(w).starts_with(r.as_str())))
        .cloned()
        .collect();
    let slot = if tried.pass == Some(search::Pass::Regenerate) {
        &mut incumbents.regenerated
    } else {
        &mut incumbents.edits
    };
    if let Some(old) = slot.replace(tried.n)
        && old != tried.n
    {
        out.push(format!("run/{old}"));
    }
    out
}
impl Shell<'_> {
    fn recording(&self) -> Recording<'_> {
        Recording {
            plan: self.plan,
            faults: self.faults,
            counts: self.counts,
            shrink: self.shrink,
            least_bytes: self.least,
        }
    }
}
impl Lab for Shell<'_> {
    fn admitted(&self, c: &Candidate) -> Result<(), String> {
        let Candidate::Edits { edits } = c else { return Ok(()) };
        let plan = self.recording().apply(edits);
        if let Some(n) = self.nodes {
            membership_holds(&plan, n)?;
            if !faults::acts_admitted(&plan) {
                return Err("an act not admitted by what the acts before it left in force".into());
            }
        }
        Ok(())
    }
    fn replay(&mut self, c: &Candidate, at: &str) -> Replayed {
        let runs = self.out.join(at);
        let attempt = match c {
            Candidate::Edits { edits } => self.bench.replay(&self.recording().apply(edits), &runs),
            Candidate::Regenerated { logs } => {
                self.bench.regenerate(Regenerate { logs: logs.clone() }, &runs)
            }
        };
        let dir = attempt.run.dir.clone();
        let rel = dir.as_ref().map(|d| {
            d.strip_prefix(&self.out)
                .map_or_else(|_| d.display().to_string(), |p| p.display().to_string())
        });
        let (size, logs) = match (c, &dir) {
            (Candidate::Regenerated { .. }, Some(d)) => regenerated(d),
            _ => (None, None),
        };
        let trial = attempt.trial();
        let unmet = match (c, &dir) {
            (Candidate::Edits { edits }, Some(d)) => unmet(&self.recording().apply(edits), d),
            _ => Vec::new(),
        };
        let outcome = match (c, &trial, &logs) {
            (Candidate::Regenerated { .. }, Trial::Failed, None) => Trial::HarnessError(format!(
                "{at}: the regenerated run's {} or history cannot be read",
                regen::FILE
            )),
            _ => trial,
        };
        Replayed { outcome, dir: rel, divergence: attempt.divergence, size, logs, unmet }
    }
    fn stop(&self) -> bool {
        self.deadline.is_some_and(|d| Instant::now() >= d)
    }
    fn judged(&mut self, tried: &search::Tried) {
        let own = format!("run/{}", tried.n);
        let mut replays: Vec<String> = std::fs::read_dir(self.out.join(&own))
            .map(|d| {
                d.filter_map(Result::ok)
                    .filter(|e| e.path().is_dir())
                    .map(|e| format!("{own}/{}", e.file_name().to_string_lossy()))
                    .collect()
            })
            .unwrap_or_default();
        replays.sort();
        let why = if tried.accepted {
            "a replay of a run-level candidate that is not, or is no longer, the witness"
        } else {
            "a replay of a run-level candidate not accepted"
        };
        for rel in prunable(tried, &replays, &mut self.incumbents) {
            if let Err(e) = crate::prune::under(&self.out.join(rel), why) {
                self.problems.push(e);
            }
        }
    }
    fn size(&self, e: &Edits) -> Size {
        self.recording().size(e)
    }
    fn unattributed(&self, e: &Edits) -> u64 {
        self.recording().unattributed(e)
    }
    fn units(&self, pass: Pass, e: &Edits) -> Vec<Vec<Unit>> {
        units(&self.recording(), pass, e)
    }
    fn save(&mut self, record: &Record) -> Result<(), String> {
        let text = serde_json::to_string_pretty(record).map_err(|e| format!("{RECORD}: {e}"))?;
        crate::replay::write_atomic(&self.out.join(RECORD), (text + "\n").as_bytes())
            .inspect_err(|e| self.problems.push(e.clone()))
    }
}
fn unmet(plan: &Plan, dir: &Path) -> Vec<String> {
    let entries = history::file::read_path(dir.join("history.wh")).map(|h| h.entries);
    plan.recorded
        .faults
        .iter()
        .filter(|(inc, key, _)| {
            entries.as_ref().map_or(true, |e| !crate::causes::shell::met(e, *inc, key))
        })
        .map(|(inc, key, action)| {
            format!("{action:?} at {:?} {} #{} in incarnation {inc}", key.op, key.path, key.nth)
        })
        .collect()
}
fn regenerated(dir: &Path) -> (Option<Size>, Option<search::Logs>) {
    let Ok(h) = history::file::read_path(dir.join("history.wh")) else { return (None, None) };
    let (plan, list) = faults::list(&h.entries);
    let counts = Counts::default();
    let none = |_: &history::Bytes| None;
    let r =
        Recording { plan: &plan, faults: &list, counts: &counts, shrink: &none, least_bytes: 0 };
    (Some(r.size(&Edits::default())), regen::read(dir).ok())
}
#[must_use]
pub fn units(r: &Recording<'_>, pass: Pass, e: &Edits) -> Vec<Vec<Unit>> {
    let one = |f: Edits| Unit(f);
    let fault = |id: usize| one(Edits { faults: [id].into_iter().collect(), ..Edits::default() });
    let txns = r.txns();
    let workers: std::collections::BTreeSet<u32> = txns.iter().map(|(_, w)| *w).collect();
    match pass {
        Pass::Incarnations => {
            vec![
                r.incarnation_faults()
                    .into_iter()
                    .filter(|f| !e.faults.contains(f))
                    .map(fault)
                    .collect(),
            ]
        }
        Pass::Faults => {
            vec![
                r.other_faults().into_iter().filter(|f| !e.faults.contains(f)).map(fault).collect(),
            ]
        }
        Pass::Intents => workers
            .iter()
            .map(|w| {
                txns.iter()
                    .filter(|(o, ww)| ww == w && !e.txns.contains(o))
                    .map(|(o, _)| {
                        one(Edits { txns: [*o].into_iter().collect(), ..Edits::default() })
                    })
                    .collect()
            })
            .collect(),
        Pass::Workers => {
            vec![
                workers
                    .iter()
                    .filter_map(|w| {
                        let left: std::collections::BTreeSet<usize> = txns
                            .iter()
                            .filter(|(o, ww)| ww == w && !e.txns.contains(o))
                            .map(|(o, _)| *o)
                            .collect();
                        (!left.is_empty()).then(|| one(Edits { txns: left, ..Edits::default() }))
                    })
                    .collect(),
            ]
        }
        Pass::Values => {
            vec![
                r.lowerable()
                    .into_iter()
                    .filter(|o| !e.txns.contains(o) && !e.values.contains(o))
                    .map(|o| one(Edits { values: [o].into_iter().collect(), ..Edits::default() }))
                    .collect(),
            ]
        }
        Pass::Ballast => {
            let gone = super::edits::removed_ballast(r.plan, &e.ballast);
            let mut out: Vec<Unit> = (0..r.plan.ballast.len())
                .filter(|i| !gone.contains(i))
                .map(|i| one(Edits { ballast: [i].into_iter().collect(), ..Edits::default() }))
                .collect();
            if !e.ballast_values && r.size(e).ballast > r.plan.ballast.len() - gone.len() {
                out.push(one(Edits { ballast_values: true, ..Edits::default() }));
            }
            vec![out]
        }
        Pass::Regenerate => Vec::new(),
    }
}
