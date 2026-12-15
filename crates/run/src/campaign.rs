use crate::checker::{self, Report};
use crate::config::RunConfig;
use crate::fanout;
use crate::manifest::{Manifest, RunResult, seed_name};
use crate::runner::{self, Drive};
use proc::Launcher;
use random::Stream;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::task::JoinSet;
use types::Validity;
#[derive(Debug, Clone)]
pub struct Campaign {
    pub config: PathBuf,
    pub runs: PathBuf,
    pub iterations: Option<u64>,
    pub duration: Option<Duration>,
    pub seed: Option<u64>,
    pub parallel: u32,
    pub keep_going: bool,
    pub keep_passing: bool,
    pub failed_dir: Option<PathBuf>,
    pub guide: bool,
}
#[derive(Debug, Clone)]
pub struct RunSummary {
    pub seed: u64,
    pub dir: Option<PathBuf>,
    pub result: Option<RunResult>,
    pub error: Option<String>,
}
impl RunSummary {
    #[must_use]
    pub fn as_expected(&self) -> bool {
        self.error.is_none() && self.result.as_ref().is_some_and(|r| r.as_expected)
    }
}
#[derive(Debug, Clone, Default)]
pub struct CampaignReport {
    pub runs: Vec<RunSummary>,
    pub properties: crate::properties::Report,
    pub coverage: crate::coverage::Growth,
    pub buckets: fanout::Buckets,
}
impl CampaignReport {
    #[must_use]
    pub fn all_as_expected(&self) -> bool {
        !self.runs.is_empty()
            && self.runs.iter().all(RunSummary::as_expected)
            && self.properties.passed()
    }
    #[must_use]
    pub fn found_failure(&self) -> bool {
        self.runs.iter().any(|r| {
            r.result
                .as_ref()
                .is_some_and(|x| !x.as_expected && (r.error.is_none() || own_failure(x)))
        }) || !self.properties.required_unmet.is_empty()
    }
    #[must_use]
    pub fn harness_error(&self) -> Option<String> {
        if let Some(r) = self.runs.iter().find(|r| r.error.is_some()) {
            return Some(format!("seed {}: {}", r.seed, r.error.clone().unwrap_or_default()));
        }
        if let Some(e) = self.properties.config_errors.first() {
            return Some(format!("properties: {e}"));
        }
        self.runs.is_empty().then(|| "no run was made".to_string())
    }
}
fn own_failure(x: &RunResult) -> bool {
    let (validity, fp) = x.overall();
    validity == types::Validity::Invalid && !x.expect.met(validity, fp.map(|f| f.class.as_str()))
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Line {
    pub index: u64,
    pub seed: String,
    pub swarm: Option<crate::swarm::Draw>,
    pub validity: Option<types::Validity>,
    pub fingerprint: Option<types::Fingerprint>,
    pub expect: String,
    pub as_expected: bool,
    pub error: Option<String>,
    pub dir: Option<String>,
    pub invoked: u64,
}
pub const RUNS: &str = "runs.json";
pub const LEDGER: &str = "ledger.json";
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LedgerFile {
    pub campaign: crate::properties::Campaign,
    pub required: Vec<String>,
}
#[must_use]
pub fn seed_of(base: u64, i: u64) -> u64 {
    if i == 0 { base } else { Stream::root(base).fork(&format!("campaign/{i}")).next_u64() }
}
#[must_use]
pub fn clock_seed() -> u64 {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    Stream::root(u64::try_from(t & u128::from(u64::MAX)).unwrap_or(0))
        .fork(&std::process::id().to_string())
        .next_u64()
}
impl Campaign {
    pub fn run(&self, mut each: impl FnMut(&RunSummary)) -> Result<CampaignReport, String> {
        let cfg = RunConfig::load(&self.config).map_err(|e| e.to_string())?;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let launcher = Launcher::new();
        let _ = launcher.shutdown_on_signals();
        let _guard = launcher.guard();
        let base = self.seed.unwrap_or_else(clock_seed);
        let iterations = match (self.iterations, self.duration) {
            (None, None) => Some(1),
            (i, _) => i,
        };
        let until = self.duration.map(|d| std::time::Instant::now() + d);
        std::fs::create_dir_all(&self.runs).map_err(|e| e.to_string())?;
        if self.guide && !cfg.swarm {
            return Err("a guided campaign mutates swarm draws: its config needs [faults] swarm \
                        = true"
                .into());
        }
        if self.guide && cfg.spec.cluster.is_some() {
            return Err(
                "a guided campaign of a cluster is not built: its swarm is not guided".into()
            );
        }
        if self.guide && self.parallel > 1 {
            eprintln!("tahqiq run: a guided campaign runs one run at a time (--parallel ignored)");
        }
        let parallel = if self.guide { 1 } else { self.parallel.max(1) as usize };
        let mut corpus = crate::guide::Corpus::default();
        let mut guide_rng = random::Choices::live(Stream::root(base).fork(crate::guide::STREAM));
        let mut steps: Vec<crate::guide::Step> = Vec::new();
        let packages = crate::swarm::configured(&cfg);
        let mut props = crate::properties::Campaign::default();
        let mut covered: Vec<(u64, crate::coverage::Coverage)> = Vec::new();
        let mut buckets = fanout::Buckets::default();
        let mut lines: Vec<Line> = Vec::new();
        let report = rt.block_on(async {
            let mut report = CampaignReport::default();
            let mut set = JoinSet::new();
            let mut started = 0u64;
            let mut stop = false;
            loop {
                while !stop
                    && set.len() < parallel
                    && iterations.is_none_or(|n| started < n)
                    && until.is_none_or(|u| std::time::Instant::now() < u)
                {
                    let seed = seed_of(base, started);
                    let index = started;
                    started += 1;
                    let (mut cfg, runs, launcher) =
                        (cfg.clone(), self.runs.clone(), launcher.clone());
                    let mut run_seed = seed;
                    let mut drive = Drive::Workload;
                    if self.guide {
                        let mut guided =
                            corpus.next(&packages, crate::swarm::embedded_needs, &mut guide_rng);
                        if let Some(g) = &mut guided
                            && let Some((d, s)) = mutant(&cfg, &corpus, g)
                        {
                            (drive, run_seed) = (d, s);
                        }
                        steps.push(crate::guide::Step {
                            index,
                            seed: seed_name(seed),
                            guided: guided.clone(),
                            novelty: 0,
                        });
                        cfg.guided = guided.filter(|g| g.within.is_none());
                    }
                    set.spawn(async move {
                        (index, one_as(&cfg, run_seed, seed, &runs, &launcher, drive).await)
                    });
                }
                let Some(done) = set.join_next().await else { break };
                let (index, mut s) = match done {
                    Ok(s) => s,
                    Err(e) => (
                        u64::MAX,
                        RunSummary { seed: 0, dir: None, result: None, error: Some(e.to_string()) },
                    ),
                };
                fold(&mut props, &mut covered, &mut buckets, index, &s);
                if self.guide {
                    if let (Some(r), Some((_, c))) = (&s.result, covered.last()) {
                        let made = steps
                            .iter()
                            .find(|st| st.index == index)
                            .and_then(|st| st.guided.as_ref())
                            .map(|g| g.draw.clone());
                        let draw = r.swarm.clone().or(made).unwrap_or(crate::swarm::Draw {
                            all: true,
                            on: std::collections::BTreeMap::new(),
                        });
                        let name = seed_name(s.seed);
                        let kept = self.runs.join(CORPUS).join(&name);
                        let novelty =
                            corpus.fold_kept(&name, &draw, c, Some(kept.display().to_string()));
                        if novelty > 0
                            && let Some(dir) = &s.dir
                            && let Err(e) = keep_record(dir, &kept)
                        {
                            s.error.get_or_insert(e);
                            stop = true;
                        }
                        if let Some(step) = steps.iter_mut().find(|st| st.index == index) {
                            step.novelty = novelty;
                        }
                    }
                    if let Err(e) = write_steps(&self.runs, &steps) {
                        s.error.get_or_insert(e);
                        stop = true;
                    }
                }
                self.file(&mut s);
                lines.push(self.line(index, &s, &cfg.expect));
                let _ = self.write_reports(&cfg, &props, &covered, &buckets, &lines);
                each(&s);
                if s.error.is_some() || (!s.as_expected() && !self.keep_going) {
                    stop = true;
                }
                report.runs.push(s);
            }
            report
        });
        let (properties, coverage) =
            self.write_reports(&cfg, &props, &covered, &buckets, &lines)?;
        let mut report = report;
        report.properties = properties;
        report.coverage = coverage;
        report.buckets = buckets;
        Ok(report)
    }
    fn line(&self, index: u64, s: &RunSummary, expect: &crate::config::Expect) -> Line {
        let r = s.result.as_ref();
        Line {
            index,
            seed: seed_name(s.seed),
            swarm: r.and_then(|r| r.swarm.clone()),
            validity: r.map(|r| r.validity),
            fingerprint: r.and_then(|r| r.fingerprint.clone()),
            expect: r.map_or_else(|| expect.to_string(), |r| r.expect.to_string()),
            as_expected: s.as_expected(),
            error: s.error.clone(),
            dir: s.dir.as_ref().map(|d| {
                d.strip_prefix(&self.runs)
                    .map_or_else(|_| d.display().to_string(), |p| p.display().to_string())
            }),
            invoked: r.map_or(0, |r| r.stats.invoked),
        }
    }
    fn write_reports(
        &self,
        cfg: &RunConfig,
        props: &crate::properties::Campaign,
        covered: &[(u64, crate::coverage::Coverage)],
        buckets: &fanout::Buckets,
        lines: &[Line],
    ) -> Result<(crate::properties::Report, crate::coverage::Growth), String> {
        let properties = props.report(&cfg.required);
        let coverage = crate::coverage::growth(covered);
        let mut sorted: Vec<&Line> = lines.iter().collect();
        sorted.sort_by_key(|l| l.index);
        let ledger = LedgerFile { campaign: props.clone(), required: cfg.required.clone() };
        let mut files = vec![
            ("properties.json", serde_json::to_string_pretty(&properties)),
            ("coverage.json", serde_json::to_string_pretty(&coverage)),
            (RUNS, serde_json::to_string_pretty(&sorted)),
            (LEDGER, serde_json::to_string_pretty(&ledger)),
        ];
        if !buckets.buckets.is_empty() {
            files.push(("buckets.json", serde_json::to_string_pretty(buckets)));
        }
        for (name, value) in files {
            let text = value.map_err(|e| e.to_string())?;
            let at = self.runs.join(name);
            let tmp = self.runs.join(format!(".{name}.tmp"));
            std::fs::write(&tmp, text + "\n")
                .and_then(|()| std::fs::rename(&tmp, &at))
                .map_err(|e| format!("{}: {e}", at.display()))?;
        }
        Ok((properties, coverage))
    }
    fn file(&self, s: &mut RunSummary) {
        let (Some(dir), Some(r)) = (s.dir.clone(), &s.result) else { return };
        if s.error.is_some() {
            return;
        }
        if !self.keep_passing && r.as_expected {
            for c in r
                .children
                .iter()
                .filter(|c| c.validity == Some(Validity::Valid) && c.error.is_none())
            {
                let _ =
                    std::fs::remove_dir_all(dir.join(fanout::CHILDREN).join(c.child.to_string()));
            }
        }
        match filing(r.overall().0, r.as_expected, self.keep_passing) {
            Filing::Remove => {
                let _ = std::fs::remove_dir_all(&dir);
                s.dir = None;
            }
            Filing::Failed => {
                if let Some(failed) = &self.failed_dir {
                    let to = failed.join(seed_name(s.seed));
                    if std::fs::create_dir_all(failed).is_ok() && std::fs::rename(&dir, &to).is_ok()
                    {
                        s.dir = Some(to);
                    }
                }
            }
            Filing::Keep => {}
        }
    }
}
pub const CORPUS: &str = "corpus";
fn keep_record(dir: &Path, to: &Path) -> Result<(), String> {
    for f in ["history.wh", "manifest.toml", "nodes/0/journal.wj"] {
        let from = dir.join(f);
        if !from.exists() {
            continue;
        }
        let at = to.join(f);
        let parent = at.parent().unwrap_or(to);
        let tmp = parent.join(".keep.tmp");
        std::fs::create_dir_all(parent)
            .and_then(|()| std::fs::copy(&from, &tmp))
            .and_then(|_| std::fs::rename(&tmp, &at))
            .map_err(|e| format!("{}: {e}", at.display()))?;
    }
    Ok(())
}
pub fn mutant(
    cfg: &RunConfig,
    corpus: &crate::guide::Corpus,
    g: &mut crate::guide::Guided,
) -> Option<(Drive, u64)> {
    let w = g.within.clone()?;
    let made = (|| -> Result<(Drive, u64, String), String> {
        let parent = corpus
            .entries
            .iter()
            .find(|e| e.seed == g.parent)
            .ok_or("its parent is not in the corpus")?;
        let dir = PathBuf::from(parent.dir.as_ref().ok_or("its parent's record was not kept")?);
        let entries = history::file::read_path(dir.join("history.wh"))
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .entries;
        let manifest = Manifest::read(&dir)?;
        let (plan, _) = crate::causes::faults::list(&entries);
        let counts = crate::causes::shell::counts(&dir, &plan)?;
        let s = &cfg.schedule;
        let sector = cfg.disk.map_or(0, |d| u64::from(d.sector));
        let (made, label) = crate::guide::resolve(
            &w,
            &entries,
            &counts,
            Some(&g.draw),
            s.drive,
            s.drive_txns,
            sector,
        )?;
        let drive = match made {
            crate::guide::Made::Plan(p) => Drive::Given { plan: p },
            crate::guide::Made::Cut(mut c) => {
                c.record.recording = dir.display().to_string();
                Drive::Cut(c)
            }
        };
        Ok((drive, manifest.seed()?, label))
    })();
    match made {
        Ok((drive, seed, label)) => {
            g.mutation = label;
            Some((drive, seed))
        }
        Err(why) => {
            if let Some(parent) = corpus.entries.iter().find(|e| e.seed == g.parent) {
                g.draw = parent.draw.clone();
            }
            g.mutation = format!("same ({} not made: {why})", g.mutation);
            g.within = None;
            None
        }
    }
}
fn write_steps(runs: &Path, steps: &[crate::guide::Step]) -> Result<(), String> {
    let mut text = String::new();
    for st in steps {
        text.push_str(&serde_json::to_string(st).map_err(|e| e.to_string())?);
        text.push('\n');
    }
    let at = runs.join("guide.jsonl");
    let tmp = runs.join(".guide.jsonl.tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, &at))
        .map_err(|e| format!("{}: {e}", at.display()))
}
fn fold(
    props: &mut crate::properties::Campaign,
    covered: &mut Vec<(u64, crate::coverage::Coverage)>,
    buckets: &mut fanout::Buckets,
    index: u64,
    s: &RunSummary,
) {
    let Some(r) = &s.result else {
        props.add_errored(&seed_name(s.seed));
        return;
    };
    let run = seed_name(s.seed);
    props.add_run(&run, &r.properties);
    let mut coverage = r.coverage.clone();
    for c in &r.children {
        let name = format!("{run}/{}", c.child);
        if c.error.is_some() || c.validity.is_none() {
            props.add_errored(&name);
        } else {
            props.add_run(&name, &c.properties);
        }
        coverage.absorb(&format!("child {}", c.child), &c.coverage);
        buckets.add(&run, index, c);
    }
    covered.push((index, coverage));
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filing {
    Remove,
    Failed,
    Keep,
}
fn filing(validity: Validity, as_expected: bool, keep_passing: bool) -> Filing {
    let passed = validity == Validity::Valid && as_expected;
    if passed && !keep_passing {
        Filing::Remove
    } else if !passed {
        Filing::Failed
    } else {
        Filing::Keep
    }
}
pub async fn one(
    cfg: &RunConfig,
    seed: u64,
    runs: &Path,
    launcher: &Launcher,
    drive: Drive,
) -> RunSummary {
    one_as(cfg, seed, seed, runs, launcher, drive).await
}
pub async fn one_as(
    cfg: &RunConfig,
    seed: u64,
    name: u64,
    runs: &Path,
    launcher: &Launcher,
    drive: Drive,
) -> RunSummary {
    let dir = runner::run_dir(runs, name);
    let started = std::time::Instant::now();
    let failed =
        |e: String| RunSummary { seed: name, dir: Some(dir.clone()), result: None, error: Some(e) };
    if dir.exists() {
        return failed(format!("{} exists already", dir.display()));
    }
    let (mut result, manifest) = match checked_run(cfg, seed, &dir, launcher, drive).await {
        Ok(r) => r,
        Err(e) => return failed(e),
    };
    let mut error = match fan_out(cfg, seed, &dir, &manifest, launcher).await {
        Ok(children) => {
            result.children = children;
            None
        }
        Err(e) => Some(format!("the fan-out: {e}")),
    };
    let child_errors: Vec<String> = result
        .children
        .iter()
        .filter_map(|c| c.error.as_ref().map(|e| format!("child {}: {e}", c.child)))
        .collect();
    if error.is_none() && !child_errors.is_empty() {
        error = Some(child_errors.join("; "));
    }
    let (overall, fingerprint) = result.overall();
    result.as_expected =
        error.is_none() && cfg.expect.met(overall, fingerprint.map(|f| f.class.as_str()));
    result.millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if let Err(e) = result.write(&dir) {
        return failed(e);
    }
    let history = dir.join("history.wh");
    if let Err(e) = history::chunks::append_result(
        &history,
        result.validity,
        result.fingerprint.clone(),
        &result,
    ) {
        eprintln!("{}: the result is not in the history: {e}", history.display());
    }
    RunSummary { seed: name, dir: Some(dir), result: Some(result), error }
}
pub(crate) async fn checked_run(
    cfg: &RunConfig,
    seed: u64,
    dir: &Path,
    launcher: &Launcher,
    drive: Drive,
) -> Result<(RunResult, Manifest), String> {
    let started = std::time::Instant::now();
    let ran = runner::run(cfg, seed, dir, launcher, drive).await?;
    let (mut result, manifest) = check_run(cfg, seed, dir, &ran)?;
    result.millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok((result, manifest))
}
pub(crate) fn check_run(
    cfg: &RunConfig,
    seed: u64,
    dir: &Path,
    ran: &runner::Ran,
) -> Result<(RunResult, Manifest), String> {
    let Checked { report, harness: own, coverage, manifest } = check_dir_full(dir)?;
    crate::properties::write_harness(dir, &own)
        .map_err(|e| format!("the harness's property record: {e}"))?;
    let class = report.fingerprint.as_ref().map(|f| f.class.as_str());
    let result = RunResult {
        seed: format!("0x{}", seed_name(seed)),
        validity: report.validity,
        fingerprint: report.fingerprint.clone(),
        expect: cfg.expect.clone(),
        as_expected: cfg.expect.met(report.validity, class),
        failures: report.failures,
        stats: report.stats,
        stopped: ran.stopped.clone(),
        millis: 0,
        properties: report.properties,
        coverage,
        children: Vec::new(),
        swarm: manifest.swarm.clone(),
    };
    Ok((result, manifest))
}
async fn fan_out(
    cfg: &RunConfig,
    seed: u64,
    dir: &Path,
    manifest: &Manifest,
    launcher: &Launcher,
) -> Result<Vec<fanout::ChildResult>, String> {
    if !dir.join(fanout::BRANCHES).exists() {
        return Ok(Vec::new());
    }
    let parent = history::file::read_path(dir.join("history.wh"))
        .map_err(|e| format!("the parent's history: {e}"))?
        .entries;
    let inputs = crate::inputs(manifest)?;
    fanout::choose(dir, &parent, |pre| {
        checker::check_with(pre, &inputs, Vec::new()).validity == Validity::Invalid
    })?;
    let children = fanout::children(dir)?;
    let classes = manifest.hello()?.map(|h| disk::classes::FileClasses::new(&h.file_classes));
    let config = cfg.path.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into());
    let child_drive = cfg.power.and_then(|p| p.child_drive);
    let mut child_cfg = cfg.clone();
    if child_drive.is_some() && child_cfg.spec.contract.is_none() {
        child_cfg.spec.contract.clone_from(&manifest.contract);
    }
    let mut out = Vec::new();
    for (k, at) in children {
        let branch = fanout::Branch::read(&at)?;
        let prefix = fanout::prefix(&parent, &branch)?;
        let image_dir = at.join(fanout::IMAGE);
        let image = fanout::image_hash(&image_dir).map_err(|e| format!("{}: {e}", at.display()))?;
        let cause = fanout::cause_on(&prefix, branch.node, branch.incarnation);
        let mut bucket = fanout::bucket(&config, &branch.record, classes.as_ref(), &cause);
        bucket.role.clone_from(&branch.role);
        let crash = prefix.last().map_or(0, |e| e.index);
        let own = child_drive
            .map(|drive_ns| runner::Own::Drawn { made: fanout::made(&prefix), drive_ns });
        let child = runner::Child {
            prefix,
            image: image_dir,
            parent: crate::manifest::Parent {
                dir: dir.display().to_string(),
                seed: format!("0x{}", seed_name(seed)),
                crash,
                child: k,
                how: format!("fan-out: {}", branch.record.plan.shape.name()),
                image: Some(image.clone()),
            },
            sweep: None,
            own,
        };
        let ran = checked_run(&child_cfg, seed, &at, launcher, Drive::Child(Box::new(child))).await;
        let mut c = fanout::ChildResult {
            child: k,
            image,
            bucket,
            validity: None,
            fingerprint: None,
            error: None,
            properties: crate::properties::Ledger::default(),
            coverage: crate::coverage::Coverage::default(),
        };
        match ran {
            Ok((r, _)) => {
                if let Err(e) = r.write(&at) {
                    c.error = Some(e);
                }
                c.validity = Some(r.validity);
                c.fingerprint = r.fingerprint;
                c.properties = r.properties;
                c.coverage = r.coverage;
            }
            Err(e) => c.error = Some(e),
        }
        out.push(c);
    }
    Ok(out)
}
pub fn check_dir(dir: &Path) -> Result<(Report, Manifest), String> {
    check_dir_with_harness(dir).map(|(r, m, _)| (r, m))
}
pub fn check_dir_with_harness(dir: &Path) -> Result<(Report, Manifest, assert::Tally), String> {
    check_dir_full(dir).map(|c| (c.report, c.manifest, c.harness))
}
#[derive(Debug, Clone)]
pub struct Checked {
    pub report: Report,
    pub manifest: Manifest,
    pub harness: assert::Tally,
    pub coverage: crate::coverage::Coverage,
}
pub fn check_dir_full(dir: &Path) -> Result<Checked, String> {
    let history =
        history::file::read_path(dir.join("history.wh")).map_err(|e| format!("history: {e}"))?;
    if let Some(e) = crate::replay::unverified_crash(&history.entries) {
        return Err(format!("{}: {e}", dir.display()));
    }
    let manifest = Manifest::read(dir)?;
    let inputs = crate::inputs(&manifest)?;
    let entries = &history.entries;
    let before = crate::properties::ledger(dir, entries, &[]);
    let mut report = checker::check_with(entries, &inputs, before.findings());
    let numbered = crate::properties::node_journals(dir);
    let journals: Vec<Vec<disk::journal::Record>> =
        numbered.iter().map(|(_, j)| j.clone()).collect();
    let tally = crate::properties::harness(entries, &report.checked, &journals);
    report.properties = crate::properties::ledger_with(dir, &tally);
    let named: Vec<(String, Vec<disk::journal::Record>)> =
        numbered.into_iter().map(|(n, j)| (format!("node {n}"), j)).collect();
    let logs = crate::coverage::logs(dir);
    let classes = manifest.hello()?.map(|h| disk::classes::FileClasses::new(&h.file_classes));
    let records = crate::coverage::Records {
        entries,
        journals: &named,
        logs: &logs,
        ledger: &report.properties,
        classes: classes.as_ref(),
    };
    let coverage = crate::coverage::of(&records);
    Ok(Checked { report, manifest, harness: tally, coverage })
}
#[must_use]
pub fn runs_in(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        let before = out.len();
        if is_run(p) {
            out.push(p.clone());
        }
        nested(p, &mut out, 0);
        if out.len() == before {
            out.push(p.clone());
        }
    }
    out
}
#[must_use]
pub fn is_run(p: &std::path::Path) -> bool {
    p.join("manifest.toml").is_file()
}
fn nested(dir: &std::path::Path, out: &mut Vec<PathBuf>, depth: usize) {
    const NOT_RUNS: [&str; 9] = [
        "nodes",
        "clients",
        crate::fanout::IMAGE,
        crate::fanout::BRANCHES,
        "reproduce",
        crate::shrink::DIR,
        crate::causes::shell::DIR,
        crate::handoff::DIR,
        crate::regress::REPLAYS,
    ];
    if depth > 4 {
        return;
    }
    let mut inner: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|q| q.is_dir())
        .filter(|q| !q.file_name().and_then(|n| n.to_str()).is_some_and(|n| NOT_RUNS.contains(&n)))
        .collect();
    inner.sort();
    for q in inner {
        if is_run(&q) {
            out.push(q.clone());
        }
        nested(&q, out, depth + 1);
    }
}
