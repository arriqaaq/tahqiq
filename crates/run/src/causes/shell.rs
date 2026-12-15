use super::faults::{self, Fault, Timeline};
use super::logs;
use super::search::{self, Inputs, Lab, Record, Replayed, Variant};
use crate::rate::{Evidence, Trial};
use crate::replay::{Bench, Plan, REPLAYED_ACT};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
pub const DIR: &str = "causes";
pub const RECORD: &str = "causes.toml";
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    pub search: search::Options,
    pub time_limit: Option<Duration>,
}
#[derive(Debug, Clone)]
pub struct Done {
    pub dir: PathBuf,
    pub record: Record,
    pub problems: Vec<String>,
}
pub fn begin(dir: &Path) -> Result<(u32, PathBuf), String> {
    let base = dir.join(DIR);
    std::fs::create_dir_all(&base).map_err(|e| format!("{}: {e}", base.display()))?;
    for k in 0u32.. {
        let at = base.join(k.to_string());
        match std::fs::create_dir(&at) {
            Ok(()) => return Ok((k, at)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", at.display())),
        }
    }
    Err(format!("{}: no search number left", base.display()))
}
fn anchor(dir: &Path, binary: &str) -> Option<Evidence> {
    let f = crate::failure::FailureFile::read(dir).ok()?;
    (f.outcome == "reproduced"
        && f.is_rate()
        && !f.without_damage
        && f.binary.as_deref() == Some(binary)
        && f.anchor.replays >= super::stats::WITH)
        .then_some(f.anchor)
}
fn cut_refused(bench: &Bench, dir: &Path, plan: &Plan) -> Option<String> {
    if let Err(e) = bench.cut(crate::cut::Point::at(0, 0), dir) {
        return Some(e);
    }
    let cfg = bench.config();
    let rot = cfg.cluster_faults.as_ref().is_some_and(|c| c.rot.is_some());
    if cfg.spec.cluster.is_some() && (rot || !plan.recorded.damage.is_empty()) {
        return Some("a cut of a cluster run with damage at rest is not served".into());
    }
    None
}
fn mix(bench: &Bench) -> search::Mix {
    mix_for(bench.config(), bench.manifest().swarm.clone())
}
#[must_use]
pub fn mix_for(cfg: &crate::config::RunConfig, draw: Option<crate::swarm::Draw>) -> search::Mix {
    let cluster = cfg.cluster_faults.as_ref();
    let configured = match cluster {
        Some(f) => crate::swarm::configured_cluster(f),
        None => crate::swarm::configured(cfg),
    };
    search::Mix {
        draw,
        configured: configured.into_iter().map(str::to_string).collect(),
        cluster: cluster.is_some(),
    }
}
pub(crate) fn counts(dir: &Path, plan: &Plan) -> Result<faults::Counts, String> {
    let keyed =
        !plan.recorded.faults.is_empty() || plan.recorded.damage.iter().any(|d| d.anchor.is_some());
    let journal = crate::properties::node_journals(dir).into_iter().find(|(n, _)| *n == 0);
    match journal {
        Some((_, records)) => Ok(faults::Counts::of(&records)),
        None if keyed => Err(format!(
            "{}: the recording's disk journal (nodes/0/journal.wj) cannot be read, and its disk \
             faults cannot be placed without it",
            dir.display()
        )),
        None => Ok(faults::Counts::default()),
    }
}
pub fn run(dir: &Path, opts: &Options) -> Result<Done, String> {
    let bench = Bench::new(dir)?;
    let seed = bench.manifest().seed()?;
    let entries = bench.entries();
    let (plan, list) = faults::list(entries);
    let counts = counts(dir, &plan)?;
    let inputs = Inputs {
        timeline: Timeline::of(entries),
        counts,
        anchor: anchor(dir, bench.binary()),
        logs: logs::templates(&crate::coverage::logs(dir)),
        cut_refused: cut_refused(&bench, dir, &plan),
        mix: mix(&bench),
        plan,
        faults: list,
    };
    let (_, out) = begin(dir)?;
    let _guard = bench.guard();
    let record = Record { fingerprint: bench.report().fingerprint.clone(), ..Record::default() };
    let mut lab = Shell {
        bench: &bench,
        recording: dir,
        out: out.clone(),
        inputs: &inputs,
        deadline: opts.time_limit.map(|t| Instant::now() + t),
        problems: Vec::new(),
    };
    let record = search::search(&inputs, search::Options { seed, ..opts.search }, &mut lab, record);
    Ok(Done { dir: out, record, problems: lab.problems })
}
struct Shell<'a> {
    bench: &'a Bench,
    recording: &'a Path,
    out: PathBuf,
    inputs: &'a Inputs,
    deadline: Option<Instant>,
    problems: Vec<String>,
}
impl Shell<'_> {
    fn fault(&self, id: usize) -> Result<&Fault, String> {
        self.inputs.faults.get(id).ok_or_else(|| format!("no fault {id} in the recording"))
    }
    fn plan(&self, v: &Variant) -> Result<Plan, String> {
        let (plan, list, t) = (&self.inputs.plan, &self.inputs.faults, &self.inputs.timeline);
        match v {
            Variant::Recorded => Ok(plan.clone()),
            Variant::Keeping(keep) => {
                Ok(faults::keeping(plan, list, keep, &self.inputs.counts))
            }
            Variant::MovedStep { fault, to } => {
                faults::moved(plan, self.fault(*fault)?, *to, t)
                    .ok_or_else(|| {
                        format!("fault {fault} cannot be moved to point {to}")
                    })
            }
            Variant::MovedDisk { fault, nth } => {
                faults::moved_disk(plan, self.fault(*fault)?, *nth, &self.inputs.counts)
                    .ok_or_else(|| {
                        format!(
                            "fault {fault} is no disk fault, or its read's corruption cannot move to read {nth}"
                        )
                    })
            }
            Variant::Cut { .. } | Variant::Boost { .. } => Err("a cut is no plan".into()),
        }
    }
}
impl Shell<'_> {
    fn must_meet(&self, v: &Variant) -> Vec<(u64, types::FaultKey)> {
        match v {
            Variant::MovedDisk { fault, .. } => {
                let Some(faults::Kind::Disk { index }) = self.fault(*fault).ok().map(|f| &f.kind)
                else {
                    return Vec::new();
                };
                self.plan(v)
                    .ok()
                    .and_then(|p| p.recorded.faults.get(*index).map(|(i, k, _)| (*i, k.clone())))
                    .into_iter()
                    .collect()
            }
            Variant::Keeping(keep) => {
                let (plan, list) = (&self.inputs.plan, &self.inputs.faults);
                faults::keeping_placed(plan, list, keep, &self.inputs.counts).1
            }
            _ => Vec::new(),
        }
    }
    fn carried_out(&self, v: &Variant, dir: &Path) -> bool {
        let must = self.must_meet(v);
        let acts =
            matches!(v, Variant::MovedStep { .. }) && self.bench.config().spec.cluster.is_some();
        if must.is_empty() && !acts {
            return true;
        }
        let Ok(h) = history::file::read_path(dir.join("history.wh")) else { return false };
        if acts && h.entries.iter().any(|e| replayed_act_not_run(&e.event)) {
            return false;
        }
        must.iter().all(|(inc, key)| met(&h.entries, *inc, key))
    }
}
impl Lab for Shell<'_> {
    fn replay(&mut self, v: &Variant, at: &str) -> Replayed {
        let runs = self.out.join(at);
        let attempt = match v {
            Variant::Cut { k, branch } | Variant::Boost { k, branch, .. } => {
                match self.bench.cut(crate::cut::Point::at(*k, *branch), self.recording) {
                    Ok(mut c) => {
                        if let Variant::Boost { draw, .. } = v {
                            c.record.draw = Some(draw.clone());
                        }
                        self.bench.cut_run(c, &runs)
                    }
                    Err(e) => {
                        return Replayed {
                            trial: Trial::HarnessError(e),
                            logs: logs::Logs::new(),
                            unmet: false,
                            dir: None,
                        };
                    }
                }
            }
            _ => match self.plan(v) {
                Ok(plan) => self.bench.replay(&plan, &runs),
                Err(e) => {
                    return Replayed {
                        trial: Trial::HarnessError(e),
                        logs: logs::Logs::new(),
                        unmet: false,
                        dir: None,
                    };
                }
            },
        };
        let logs = attempt
            .run
            .dir
            .as_ref()
            .map(|d| logs::templates(&crate::coverage::logs(d)))
            .unwrap_or_default();
        let unmet = attempt.run.dir.as_deref().is_some_and(|d| !self.carried_out(v, d));
        if !matches!(v, Variant::Boost { .. })
            && let Err(e) = crate::prune::under(&runs, "a cause search's replay, judged")
        {
            self.problems.push(e);
        }
        let dir = attempt.run.dir.as_deref().map(|d| {
            d.strip_prefix(&self.out)
                .map_or_else(|_| d.display().to_string(), |r| r.display().to_string())
        });
        Replayed { trial: attempt.trial(), logs, unmet, dir }
    }
    fn stop(&self) -> bool {
        self.deadline.is_some_and(|d| Instant::now() >= d)
    }
    fn save(&mut self, record: &Record) -> Result<(), String> {
        let text = toml::to_string(record).map_err(|e| format!("{RECORD}: {e}"))?;
        crate::replay::write_atomic(&self.out.join(RECORD), text.as_bytes()).inspect_err(|e| {
            self.problems.push(e.clone());
        })
    }
}
#[must_use]
pub fn adopted_run(dir: &Path) -> Option<PathBuf> {
    let base = dir.join(DIR);
    let mut ks: Vec<u32> = std::fs::read_dir(&base)
        .ok()?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    ks.sort_unstable();
    ks.into_iter().rev().find_map(|k| {
        let at = base.join(k.to_string());
        let r = read(&at).ok()?;
        r.boost.adopted.then_some(())?;
        r.boost.run.map(|run| at.join(run))
    })
}
fn replayed_act_not_run(e: &history::Event) -> bool {
    let history::Event::FaultOp { op, .. } = e else { return false };
    if !matches!(op.step, history::FaultStep::Invoke) {
        return false;
    }
    let ciborium::Value::Map(m) = &op.detail.0 else { return false };
    let field = |name: &str| {
        m.iter().find(|(k, _)| matches!(k, ciborium::Value::Text(t) if t == name)).map(|(_, v)| v)
    };
    field("not-run").is_some()
        && matches!(field("note"), Some(ciborium::Value::Text(t)) if t == REPLAYED_ACT)
}
pub(crate) fn met(entries: &[history::Entry], inc: u64, key: &types::FaultKey) -> bool {
    let same = |k: &types::FaultKey| {
        k.op == key.op
            && k.nth == key.nth
            && (k.path == key.path || (k.class.is_some() && k.class == key.class))
    };
    entries.iter().any(|e| match &e.event {
        history::Event::Fault { incarnation, key: k, .. } => {
            u64::from(incarnation.0) == inc && same(k)
        }
        history::Event::Kill { incarnation, anchor: Some(k), .. } => {
            u64::from(incarnation.0) == inc && same(k)
        }
        _ => false,
    })
}
pub fn read(dir: &Path) -> Result<Record, String> {
    let path = dir.join(RECORD);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}
