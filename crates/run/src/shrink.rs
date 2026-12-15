use crate::checker::{self, Inputs};
use crate::manifest::{Manifest, RunResult};
pub use check::shrink::Budget;
use check::shrink::{self as core, Certified, Judge, Judgement, Outcome, Refusal};
use check::verdict::{Validation, Verdict};
use history::{Entry, Event};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use types::{ClassFamily, Fingerprint, Incarnation, NodeId, Validity};
pub const DIR: &str = "shrink";
pub const HISTORY: &str = "history";
pub const IMAGE: &str = "image";
pub const NEW: &str = "new";
pub const SUMMARY: &str = "shrink.json";
pub const SHRUNK: &str = "shrunk.json";
pub const NEW_FAILURE: &str = "new.json";
pub const VERSION: u32 = 1;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub budget: Budget,
    pub images: u32,
    pub time_limit: Option<Duration>,
    pub history_only: bool,
    pub run_level: Option<crate::runlevel::search::Options>,
}
pub const IMAGES: u32 = 8;
impl Default for Options {
    fn default() -> Options {
        Options {
            budget: Budget::default(),
            images: IMAGES,
            time_limit: None,
            history_only: false,
            run_level: Some(crate::runlevel::search::Options::default()),
        }
    }
}
#[must_use]
pub fn judgement(entries: &[Entry], inputs: &Inputs, v: &Verdict) -> Judgement {
    let stall = if v.findings.iter().any(|f| stall_class(&f.fingerprint)) {
        crate::lifecycle::stall(entries, &inputs.lifecycle)
    } else {
        None
    };
    Judgement {
        validity: v.validity,
        fingerprint: v.fingerprint.clone(),
        findings: v
            .findings
            .iter()
            .map(|f| core::Found {
                validity: f.validity,
                fingerprint: f.fingerprint.clone(),
                at: f.at,
                since: stall
                    .filter(|&(at, _)| stall_class(&f.fingerprint) && at == f.at)
                    .and_then(|(_, since)| since),
            })
            .collect(),
        certified: match v.findings.first().map(|f| &f.validation) {
            Some(Validation::Accepted) => Certified::Accepted,
            Some(Validation::Rejected { reason }) => Certified::Rejected(reason.clone()),
            _ => Certified::NotApplicable,
        },
    }
}
fn stall_class(f: &Fingerprint) -> bool {
    f.source == "lifecycle" && f.class == "stall"
}
const READS_VALUES: [&str; 3] = ["bank", "internal", "probes"];
pub struct RunJudge<'a> {
    inputs: &'a Inputs,
    deadline: Option<Instant>,
}
impl<'a> RunJudge<'a> {
    #[must_use]
    pub fn new(inputs: &'a Inputs, deadline: Option<Instant>) -> RunJudge<'a> {
        RunJudge { inputs, deadline }
    }
}
impl Judge for RunJudge<'_> {
    fn judge(&mut self, entries: &[Entry]) -> Option<Judgement> {
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return None;
        }
        Some(judgement(entries, self.inputs, &checker::verdict(entries, self.inputs)))
    }
    fn made_by_absence(&self, f: &Fingerprint) -> bool {
        stall_class(f)
    }
    fn reads_values(&self) -> bool {
        self.inputs.analysis.analyzers.iter().any(|a| READS_VALUES.contains(&a.as_str()))
    }
    fn together(&self, entries: &[Entry]) -> Vec<Vec<u64>> {
        if self.inputs.analysis.analyzers.iter().any(|a| a == "probes") {
            workloads::probes::together(entries)
        } else {
            Vec::new()
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "outcome")]
pub enum ImageStep {
    NotTried {
        why: String,
    },
    Reproduced {
        incarnation: u32,
        dir: String,
        tried: Vec<ImageChild>,
    },
    NotReproduced {
        tried: Vec<ImageChild>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stopped: Option<String>,
    },
}
impl Default for ImageStep {
    fn default() -> ImageStep {
        ImageStep::NotTried { why: "not yet".into() }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageChild {
    pub incarnation: u32,
    pub dir: Option<String>,
    pub validity: Option<Validity>,
    pub fingerprint: Option<Fingerprint>,
    pub reproduced: bool,
    pub history: Option<Fingerprint>,
    pub error: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum End {
    #[default]
    Running,
    Shrunk,
    Stopped,
    Refused,
    Error,
}
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Summary {
    pub version: u32,
    pub end: End,
    pub why: Option<String>,
    pub recording: Option<Fingerprint>,
    pub image: ImageStep,
    pub from: String,
    pub goal: Option<Fingerprint>,
    pub fingerprint: Option<Fingerprint>,
    pub certificate: String,
    pub before: Size,
    pub after: Size,
    pub invocations: Vec<u64>,
    pub kinds: Vec<KindTally>,
    pub stopped: Option<String>,
    pub new_failures: Vec<NewFailure>,
    pub run_level: Option<crate::runlevel::shell::Summary>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Size {
    pub entries: u64,
    pub operations: u64,
    pub mops: u64,
}
impl Size {
    #[must_use]
    pub fn of(entries: &[Entry]) -> Size {
        Size {
            entries: entries.len() as u64,
            operations: core::Operations::of(entries).units.len() as u64,
            mops: entries
                .iter()
                .filter_map(core::sub::mops)
                .map(<[history::Mop]>::len)
                .sum::<usize>() as u64,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct KindTally {
    pub kind: String,
    pub judged: u64,
    pub accepted: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NewFailure {
    pub fingerprint: Option<Fingerprint>,
    pub candidates: u64,
    pub dir: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Shrunk {
    pub version: u32,
    pub record: String,
}
impl Summary {
    pub fn read(shrink: &Path) -> Result<Summary, String> {
        let at = shrink.join(SUMMARY);
        let text = std::fs::read_to_string(&at).map_err(|e| format!("{}: {e}", at.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", at.display()))
    }
    fn write(&self, shrink: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::replay::write_atomic(&shrink.join(SUMMARY), (text + "\n").as_bytes())
    }
}
#[derive(Debug, Clone)]
pub struct Done {
    pub summary: Summary,
    pub dir: PathBuf,
    pub outcome: Option<Outcome>,
}
#[must_use]
pub fn is_shrunk(dir: &Path) -> bool {
    dir.join(SHRUNK).is_file()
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
    Err(format!("{}: no shrink number left", base.display()))
}
fn rel(run: &Path, at: &Path) -> String {
    at.strip_prefix(run).map_or_else(|_| at.display().to_string(), |p| p.display().to_string())
}
struct Recording {
    manifest: Manifest,
    entries: Vec<Entry>,
    inputs: Inputs,
    own: Verdict,
}
fn recording(dir: &Path) -> Result<Recording, String> {
    let manifest = Manifest::read(dir)?;
    let recorded =
        RunResult::read(dir).map_err(|e| format!("{}: result.json: {e}", dir.display()))?;
    let entries = read_history(dir)?;
    let inputs = crate::inputs(&manifest)?;
    let own = checker::verdict(&entries, &inputs);
    if own.validity != recorded.validity || own.fingerprint != recorded.fingerprint {
        return Err(format!(
            "not shrunk: {} recorded {:?} {}, its history alone gives {:?} {} (a failure the \
             history alone does not show, such as a process's property, is not shrunk here)",
            dir.display(),
            recorded.validity,
            show(recorded.fingerprint.as_ref()),
            own.validity,
            show(own.fingerprint.as_ref()),
        ));
    }
    Ok(Recording { manifest, entries, inputs, own })
}
fn own_verdict(dir: &Path) -> Result<Verdict, String> {
    let manifest = Manifest::read(dir)?;
    let inputs = crate::inputs(&manifest)?;
    Ok(checker::verdict(&read_history(dir)?, &inputs))
}
pub fn shrink(dir: &Path, opts: &Options) -> Result<Done, String> {
    let rec = recording(dir)?;
    core::Goal::new(judgement(&rec.entries, &rec.inputs, &rec.own))
        .map_err(|e| format!("not shrunk: {e}"))?;
    core::renumberable(&rec.entries).map_err(|e| format!("not shrunk: {e}"))?;
    let (_, out) = begin(dir)?;
    let deadline = opts.time_limit.map(|t| Instant::now() + t);
    let mut summary =
        Summary { version: VERSION, recording: rec.own.fingerprint.clone(), ..Summary::default() };
    summary.write(&out)?;
    let result = run_steps(dir, &out, &rec, opts, deadline, &mut summary);
    if summary.end != End::Error
        && result.is_ok()
        && !opts.history_only
        && let Some(search) = opts.run_level
    {
        summary.write(&out)?;
        summary.run_level = Some(crate::runlevel::shell::run(
            dir,
            &out,
            &crate::runlevel::shell::Options { search, deadline },
        ));
    }
    match &result {
        Ok(_) => {}
        Err(e) => {
            summary.end = if e.starts_with("not shrunk") { End::Refused } else { End::Error };
            summary.why = Some(e.clone());
        }
    }
    summary.write(&out)?;
    result.map(|outcome| Done { summary, dir: out, outcome })
}
fn run_steps(
    dir: &Path,
    out: &Path,
    rec: &Recording,
    opts: &Options,
    deadline: Option<Instant>,
    summary: &mut Summary,
) -> Result<Option<Outcome>, String> {
    let (image, children) = if opts.history_only {
        (ImageStep::NotTried { why: "--history-only".into() }, Vec::new())
    } else {
        from_image(dir, out, rec, opts.images, deadline)?
    };
    summary.new_failures.extend(children);
    summary.image = image;
    summary.write(out)?;
    if let ImageStep::NotReproduced { stopped: Some(why), .. } = &summary.image
        && !why.starts_with("budget")
        && !why.starts_with("time-limit")
    {
        return Err(format!("the crash-image step: {why}"));
    }
    let child = match &summary.image {
        ImageStep::Reproduced { dir: child, .. } => Some(dir.join(child)),
        _ => None,
    };
    let (from, entries, inputs, manifest) = match &child {
        Some(c) => {
            let r = recording(c)?;
            (c.clone(), r.entries, r.inputs, r.manifest)
        }
        None => (dir.to_path_buf(), rec.entries.clone(), rec.inputs.clone(), rec.manifest.clone()),
    };
    summary.from = if from == dir { ".".into() } else { rel(dir, &from) };
    summary.before = Size::of(&entries);
    let mut judge = RunJudge::new(&inputs, deadline);
    let outcome = match core::reduce(&entries, &mut judge, opts.budget) {
        Ok(o) => o,
        Err(Refusal::Stopped) => {
            summary.end = End::Stopped;
            summary.stopped = Some("time-limit".into());
            summary.why = Some("stopped before the history was judged".into());
            return Ok(None);
        }
        Err(e) => return Err(format!("not shrunk: {e}")),
    };
    let hist = out.join(HISTORY);
    write_run(dir, &hist, &manifest, &outcome.entries, out)?;
    agrees(&hist, &outcome.judgement)?;
    for (j, n) in outcome.new_failures.iter().enumerate() {
        let at = hist.join(NEW).join(j.to_string());
        write_run(dir, &at, &manifest, &n.entries, out)?;
        let text = serde_json::to_string_pretty(&NewFailure {
            fingerprint: Some(n.fingerprint.clone()),
            candidates: n.candidates,
            dir: rel(dir, &at),
        })
        .map_err(|e| e.to_string())?;
        crate::replay::write_atomic(&at.join(NEW_FAILURE), (text + "\n").as_bytes())?;
        summary.new_failures.push(NewFailure {
            fingerprint: Some(n.fingerprint.clone()),
            candidates: n.candidates,
            dir: rel(dir, &at),
        });
    }
    summary.goal = outcome.goal.fingerprint.clone();
    summary.fingerprint = outcome.judgement.fingerprint.clone();
    summary.certificate = match &outcome.judgement.certified {
        Certified::Accepted => "accepted".into(),
        Certified::NotApplicable => "not-applicable".into(),
        Certified::Rejected(r) => format!("rejected: {r}"),
    };
    summary.after = Size::of(&outcome.entries);
    summary.invocations = outcome
        .entries
        .iter()
        .zip(&outcome.origin)
        .filter(|(e, _)| matches!(e.event, Event::Invoke { .. }))
        .map(|(_, o)| *o)
        .collect();
    summary.kinds = outcome
        .tally
        .iter()
        .map(|(k, t)| KindTally { kind: k.name().into(), judged: t.judged, accepted: t.accepted })
        .collect();
    summary.stopped = outcome.stopped.as_ref().map(|s| match s {
        core::Stop::Budget => "budget".into(),
        core::Stop::Judge => "time-limit".into(),
        core::Stop::Harness(f) => format!("Tahqiq's own failure {f}"),
    });
    summary.end = match &outcome.stopped {
        None => End::Shrunk,
        Some(core::Stop::Harness(_)) => End::Error,
        Some(_) => End::Stopped,
    };
    if let Some(core::Stop::Harness(f)) = &outcome.stopped {
        summary.why = Some(format!("a candidate's verdict is Tahqiq's own failure {f}"));
    }
    if summary.end == End::Shrunk
        && let ImageStep::NotReproduced { stopped: Some(why), .. } = &summary.image
    {
        summary.end = End::Stopped;
        summary.stopped = Some(format!("the crash-image step: {why}"));
    }
    Ok(Some(outcome))
}
fn agrees(hist: &Path, j: &Judgement) -> Result<(), String> {
    let (report, _) = crate::check_dir(hist)?;
    let first = report.failures.first();
    let certified = match first.map(|f| &f.validation) {
        Some(Validation::Accepted) => Certified::Accepted,
        Some(Validation::Rejected { reason }) => Certified::Rejected(reason.clone()),
        _ => Certified::NotApplicable,
    };
    let same = report.validity == j.validity
        && report.fingerprint == j.fingerprint
        && first.map(|f| f.at) == j.findings.first().map(|f| f.at)
        && certified == j.certified;
    if same {
        Ok(())
    } else {
        Err(format!(
            "the shrunk history re-checks as {:?} {} at {:?} ({certified:?}), not as it was \
             accepted ({} at {:?}, {:?})",
            report.validity,
            show(report.fingerprint.as_ref()),
            first.map(|f| f.at),
            show(j.fingerprint.as_ref()),
            j.findings.first().map(|f| f.at),
            j.certified,
        ))
    }
}
fn show(f: Option<&Fingerprint>) -> String {
    f.map_or_else(|| "(none)".into(), ToString::to_string)
}
fn read_history(dir: &Path) -> Result<Vec<Entry>, String> {
    Ok(history::file::read_path(dir.join("history.wh"))
        .map_err(|e| format!("{}: history: {e}", dir.display()))?
        .entries)
}
fn write_run(
    run: &Path,
    at: &Path,
    manifest: &Manifest,
    entries: &[Entry],
    shrink: &Path,
) -> Result<(), String> {
    std::fs::create_dir_all(at).map_err(|e| format!("{}: {e}", at.display()))?;
    let marker = Shrunk { version: VERSION, record: rel(run, &shrink.join(SUMMARY)) };
    let text = serde_json::to_string_pretty(&marker).map_err(|e| e.to_string())?;
    crate::replay::write_atomic(&at.join(SHRUNK), (text + "\n").as_bytes())?;
    let mut m = manifest.clone();
    m.parent = None;
    m.write(at)?;
    let path = at.join("history.wh");
    let mut w = history::file::Writer::create(&path).map_err(|e| e.to_string())?;
    for e in entries {
        w.append(e).map_err(|e| e.to_string())?;
    }
    w.sync().map_err(|e| e.to_string())?;
    drop(w);
    let checked = crate::campaign::check_dir_full(at)?;
    let cfg = m.replay_config()?;
    let report = checked.report;
    let class = report.fingerprint.as_ref().map(|f| f.class.clone());
    let result = RunResult {
        seed: m.seed.clone(),
        validity: report.validity,
        fingerprint: report.fingerprint.clone(),
        expect: cfg.expect.clone(),
        as_expected: cfg.expect.met(report.validity, class.as_deref()),
        failures: report.failures,
        stats: report.stats,
        stopped: None,
        millis: 0,
        properties: report.properties,
        coverage: checked.coverage,
        children: Vec::new(),
        swarm: m.swarm.clone(),
    };
    result.write(at)
}
#[must_use]
pub fn in_recovery(f: &Fingerprint) -> bool {
    f.family == ClassFamily::Survival
        || (f.source == "survival" && f.family != ClassFamily::Harness)
        || f.class == "recovery-hung"
}
fn not_tried(rec: &Recording) -> Result<Option<String>, String> {
    let disk = rec.manifest.replay_config()?.disk.is_some();
    Ok(why_not_tried(rec.own.fingerprint.as_ref(), rec.inputs.embedded, disk))
}
fn why_not_tried(fp: Option<&Fingerprint>, embedded: bool, disk: bool) -> Option<String> {
    let Some(fp) = fp else {
        return Some("no fingerprint".into());
    };
    if !in_recovery(fp) {
        return Some(format!("{fp} is not a failure in recovery"));
    }
    if !embedded {
        return Some(
            "a cluster's recovery is one node's among others still running: relaunching it \
             alone on its image is run-level"
                .into(),
        );
    }
    if !disk {
        return Some("the run has no [disk], so no crash image".into());
    }
    None
}
fn from_image(
    dir: &Path,
    out: &Path,
    rec: &Recording,
    images: u32,
    deadline: Option<Instant>,
) -> Result<(ImageStep, Vec<NewFailure>), String> {
    if let Some(why) = not_tried(rec)? {
        return Ok((ImageStep::NotTried { why }, Vec::new()));
    }
    let cfg = rec.manifest.replay_config()?;
    let seed = rec.manifest.seed()?;
    let recording = checker::check(&rec.entries, &rec.inputs);
    let launches: Vec<(usize, Incarnation)> = rec
        .entries
        .iter()
        .enumerate()
        .filter_map(|(at, e)| match &e.event {
            Event::Launch { node, incarnation, .. } if *node == NodeId(0) && incarnation.0 > 0 => {
                Some((at, *incarnation))
            }
            _ => None,
        })
        .collect();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let launcher = proc::Launcher::new();
    let _ = launcher.shutdown_on_signals();
    let _guard = launcher.guard();
    let mut tried: Vec<ImageChild> = Vec::new();
    let mut new = Vec::new();
    let mut launched = 0u32;
    for (at, inc) in launches {
        let image = dir.join("nodes/0/incarnations").join(inc.0.to_string()).join("image");
        if !image.is_dir() {
            tried.push(ImageChild {
                incarnation: inc.0,
                error: Some("no image saved".into()),
                ..ImageChild::default()
            });
            continue;
        }
        let stop = if launched >= images {
            Some("budget".to_string())
        } else if deadline.is_some_and(|d| Instant::now() >= d) {
            Some("time-limit".to_string())
        } else {
            None
        };
        if stop.is_some() {
            return Ok((ImageStep::NotReproduced { tried, stopped: stop }, new));
        }
        launched += 1;
        let child_dir = out.join(IMAGE).join(inc.0.to_string());
        std::fs::create_dir_all(&child_dir).map_err(|e| format!("{}: {e}", child_dir.display()))?;
        let own_image = child_dir.join(crate::fanout::IMAGE);
        disk::serve::copy_tree(&image, &own_image)
            .map_err(|e| format!("{}: copying the image: {e}", image.display()))?;
        let hash = crate::fanout::image_hash(&own_image)
            .map_err(|e| format!("{}: {e}", own_image.display()))?;
        let child = crate::runner::Child {
            prefix: rec.entries[..at].to_vec(),
            image: own_image,
            parent: crate::manifest::Parent {
                dir: dir.display().to_string(),
                seed: rec.manifest.seed.clone(),
                crash: at.saturating_sub(1) as u64,
                child: u64::from(inc.0),
                how: format!("shrink: the image of incarnation {}", inc.0),
                image: Some(hash),
            },
            sweep: None,
            own: None,
        };
        let ran = rt.block_on(crate::campaign::checked_run(
            &cfg,
            seed,
            &child_dir,
            &launcher,
            crate::runner::Drive::Child(Box::new(child)),
        ));
        let summary = match ran {
            Ok((r, _)) => {
                let written = r.write(&child_dir);
                crate::campaign::RunSummary {
                    seed,
                    dir: Some(child_dir.clone()),
                    result: Some(r),
                    error: written.err(),
                }
            }
            Err(e) => crate::campaign::RunSummary {
                seed,
                dir: Some(child_dir.clone()),
                result: None,
                error: Some(e),
            },
        };
        let mut error = crate::replay::harness_error(&summary, &recording);
        let r = summary.result.as_ref();
        let own = match (&error, r) {
            (None, Some(_)) => match own_verdict(&child_dir) {
                Ok(v) => Some(v),
                Err(e) => {
                    error = Some(e);
                    None
                }
            },
            _ => None,
        };
        let history = match (r, &own) {
            (Some(r), Some(o)) if (o.validity, &o.fingerprint) != (r.validity, &r.fingerprint) => {
                Some(o.fingerprint.clone().unwrap_or_else(|| {
                    Fingerprint::new("history", "verdict", "valid", ClassFamily::Harness)
                }))
            }
            _ => None,
        };
        let reproduced = error.is_none()
            && history.is_none()
            && r.is_some_and(|r| {
                r.validity == rec.own.validity && r.fingerprint == rec.own.fingerprint
            });
        tried.push(ImageChild {
            incarnation: inc.0,
            dir: Some(rel(dir, &child_dir)),
            validity: r.map(|r| r.validity),
            fingerprint: r.and_then(|r| r.fingerprint.clone()),
            reproduced,
            history,
            error: error.clone(),
        });
        if let Some(e) = error {
            return Ok((ImageStep::NotReproduced { tried, stopped: Some(e) }, new));
        }
        if reproduced {
            let child = rel(dir, &child_dir);
            return Ok((ImageStep::Reproduced { incarnation: inc.0, dir: child, tried }, new));
        }
        if let Some(r) = r.filter(|r| r.validity == Validity::Invalid) {
            new.push(NewFailure {
                fingerprint: r.fingerprint.clone(),
                candidates: 0,
                dir: rel(dir, &child_dir),
            });
        }
    }
    if tried.is_empty() {
        return Ok((ImageStep::NotTried { why: "no incarnation recovered".into() }, new));
    }
    Ok((ImageStep::NotReproduced { tried, stopped: None }, new))
}
