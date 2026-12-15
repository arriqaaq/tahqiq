use crate::campaign::checked_run;
use crate::config::RunConfig;
use crate::manifest::{Manifest, Parent, RunResult, seed_name};
use crate::runner::{self, Child, Drive};
use disk::model::CrashRecord;
use history::{Entry, Event, KillCause};
use proc::Launcher;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use types::{Fingerprint, FsProfile, Incarnation, NodeId, Validity};
pub const ENUMERATE: &str = "enumerate";
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub ops: u64,
    pub cap: usize,
    pub parallel: usize,
    pub keep_passing: bool,
}
impl Default for Options {
    fn default() -> Options {
        Options { ops: 40, cap: 2, parallel: 4, keep_passing: false }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub boundary: usize,
    pub sync: String,
    pub label: String,
    pub targeted: bool,
    pub strict_only: bool,
    pub image: String,
    pub dir: String,
    pub validity: Option<Validity>,
    pub fingerprint: Option<Fingerprint>,
    pub error: Option<String>,
    #[serde(default)]
    pub removed: bool,
    #[serde(default)]
    pub role: Option<Role>,
    #[serde(default)]
    pub node: Option<NodeId>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkippedCut {
    pub role: Role,
    pub node: NodeId,
    pub boundary: usize,
    pub why: String,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub segment: Option<Validity>,
    pub boundaries: usize,
    pub listed: usize,
    pub states: Vec<State>,
    #[serde(default)]
    pub roles: BTreeMap<Role, NodeId>,
    #[serde(default)]
    pub skipped: Vec<SkippedCut>,
}
impl Report {
    #[must_use]
    pub fn first_failure(&self) -> Option<&State> {
        self.states.iter().find(|s| !s.strict_only && s.validity == Some(Validity::Invalid))
    }
    #[must_use]
    pub fn unjudged(&self) -> Vec<&State> {
        self.states
            .iter()
            .filter(|s| !s.strict_only)
            .filter(|s| {
                s.error.is_some()
                    || (s.validity != Some(Validity::Valid)
                        && s.validity != Some(Validity::Invalid)
                        && s.fingerprint
                            .as_ref()
                            .is_none_or(|f| f.class != types::verdict::NO_DEPENDENCIES))
            })
            .collect()
    }
    #[must_use]
    pub fn validity(&self) -> Validity {
        Validity::merge_all(
            self.states
                .iter()
                .filter(|s| !s.strict_only)
                .map(|s| s.validity.unwrap_or(Validity::Unknown)),
        )
    }
}
pub fn judges_a_power_loss(contract: &types::Contract) -> Result<(), String> {
    if contract.combined(&[types::FaultClass::PowerLoss], 1, 1).is_none() {
        return Err(
            "the contract makes no promise across a power loss: no crash state could be judged"
                .into(),
        );
    }
    Ok(())
}
pub fn segment_config(manifest: &Manifest, ops: u64) -> Result<RunConfig, String> {
    let mut doc = manifest.config.clone();
    doc.remove("faults");
    doc.remove("ballast");
    let cluster = doc
        .get("target")
        .and_then(|t| t.get("topology"))
        .and_then(toml::Value::as_str)
        .is_some_and(|t| t == "cluster");
    if cluster {
        let target = doc.get_mut("target").and_then(toml::Value::as_table_mut);
        let target = target.ok_or("[target] is not a table")?;
        let client = target.entry("client").or_insert_with(|| toml::Table::new().into());
        let client = client.as_table_mut().ok_or("[target.client] is not a table")?;
        client.insert("per_node".into(), 1.into());
        client.insert("sessions_per_driver".into(), 1.into());
    }
    let schedule = doc.entry("schedule").or_insert_with(|| toml::Table::new().into());
    let schedule = schedule.as_table_mut().ok_or("[schedule] is not a table")?;
    schedule.insert("workers".into(), 1.into());
    schedule.insert("drive_txns".into(), i64::try_from(ops).unwrap_or(i64::MAX).into());
    schedule.insert("drive".into(), "300s".into());
    schedule.insert("incarnations".into(), 1.into());
    if cluster {
        schedule.insert("settle".into(), true.into());
    }
    let mut cfg = RunConfig::from_doc(Path::new(&manifest.config_path), doc)?;
    manifest.apply_options(&mut cfg);
    if cfg.disk.is_none() {
        return Err("enumeration needs a [disk]: its images are a disk's".into());
    }
    cfg.boundaries = true;
    Ok(cfg)
}
#[must_use]
pub fn prefix(
    entries: &[Entry],
    ns: u64,
    incarnation: Incarnation,
    crash: &CrashRecord,
) -> Vec<Entry> {
    prefix_on(entries, ns, NodeId(0), incarnation, crash)
}
#[must_use]
pub fn prefix_on(
    entries: &[Entry],
    ns: u64,
    node: NodeId,
    incarnation: Incarnation,
    crash: &CrashRecord,
) -> Vec<Entry> {
    let cut = entries.iter().position(|e| e.time_ns > ns).unwrap_or(entries.len());
    let mut out = entries[..cut].to_vec();
    let mut open: std::collections::BTreeSet<u64> = std::collections::BTreeSet::new();
    for e in &out {
        match &e.event {
            Event::Invoke { .. } => {
                open.insert(e.index);
            }
            Event::Complete { invoke, .. } | Event::Abandon { invoke, .. } => {
                open.remove(invoke);
            }
            _ => {}
        }
    }
    let record = |invoke: u64| crate::fanout::record_of(&entries[cut..], invoke);
    let abandoned: Vec<Event> = open
        .iter()
        .map(|i| Event::Abandon { invoke: *i, deadline_ns: 0, recorded: record(*i) })
        .collect();
    let mut push = |event: Event| {
        let index = out.len() as u64;
        let time_ns = out.last().map_or(ns, |e: &Entry| e.time_ns.max(ns));
        out.push(Entry { index, time_ns, event });
    };
    push(Event::Kill {
        node,
        incarnation,
        cause: KillCause::Other("enumerate".into()),
        anchor: None,
    });
    for a in abandoned {
        push(a);
    }
    push(Event::PowerLoss {
        node,
        incarnation,
        seed: 0,
        sector: u64::from(crash.plan.sector),
        fs: crash.plan.profile,
        image: runner::encode(crash),
    });
    out
}
pub fn enumerate(run: &Path, options: Options) -> Result<Report, String> {
    let manifest = Manifest::read(run)?;
    let seed = manifest.seed()?;
    let cfg = segment_config(&manifest, options.ops)?;
    if cfg.workers() != 1 {
        return Err(format!("the segment has {} workers, not one", cfg.workers()));
    }
    let base = run.join(ENUMERATE);
    if base.exists() {
        return Err(format!("{} exists already", base.display()));
    }
    std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let launcher = Launcher::new();
    let _ = launcher.shutdown_on_signals();
    let _guard = launcher.guard();
    let seg = base.join("segment");
    let (segment, ran) = rt.block_on(segment_run(&cfg, seed, &seg, &launcher))?;
    if segment.validity != Validity::Valid {
        return Err(format!(
            "the segment is {:?} on its own ({}): nothing of it is enumerated",
            segment.validity,
            segment.fingerprint.as_ref().map_or_else(String::new, ToString::to_string)
        ));
    }
    let entries = history::file::read_path(seg.join("history.wh"))
        .map_err(|e| format!("the segment's history: {e}"))?
        .entries;
    let contract =
        Manifest::read(&seg)?.contract.ok_or("the segment's manifest has no contract")?;
    judges_a_power_loss(&contract)?;
    let d = cfg.disk.ok_or("no [disk]")?;
    let mut report = Report { segment: Some(segment.validity), ..Report::default() };
    let mut children: Vec<(PathBuf, Child)> = Vec::new();
    let lister = Lister { run, seg: &seg, seed, disk: d, cap: options.cap };
    match &cfg.spec.cluster {
        None => {
            report.boundaries = ran.boundaries.len();
            for (n, (ns, b)) in ran.boundaries.iter().enumerate() {
                let inc = Incarnation(u32::try_from(b.incarnation).unwrap_or(u32::MAX));
                let at = base.join(n.to_string());
                lister.boundary(&mut report, &mut children, &at, n, b, None, &|crash| {
                    Ok(prefix(&entries, *ns, inc, crash))
                })?;
            }
            for (_, b) in &ran.boundaries {
                std::fs::remove_dir_all(&b.files)
                    .map_err(|e| format!("{}: {e}", b.files.display()))?;
            }
        }
        Some(spec) => {
            let members: Vec<NodeId> = (0..spec.nodes).map(NodeId).collect();
            report.roles = role_nodes(&entries, &members, drive_end(&entries));
            for (role, node) in &report.roles.clone() {
                let list = ran.node_boundaries.get(node).map_or(&[][..], Vec::as_slice);
                report.boundaries += list.len();
                for (n, (ns, b)) in list.iter().enumerate() {
                    let running = running_at(&entries, *ns);
                    let sound = cut_sound(&entries, *ns).and_then(|()| {
                        running
                            .contains_key(node)
                            .then_some(())
                            .ok_or_else(|| format!("node {} was not running at the cut", node.0))
                    });
                    if let Err(why) = sound {
                        report.skipped.push(SkippedCut {
                            role: *role,
                            node: *node,
                            boundary: n,
                            why,
                        });
                        continue;
                    }
                    let at = base.join(role.name()).join(n.to_string());
                    lister.boundary(
                        &mut report,
                        &mut children,
                        &at,
                        n,
                        b,
                        Some((*role, *node)),
                        &|crash| cluster_prefix(&entries, *ns, *node, &running, crash),
                    )?;
                }
            }
            let bounds = seg.join("boundaries");
            if bounds.exists() {
                std::fs::remove_dir_all(&bounds)
                    .map_err(|e| format!("{}: {e}", bounds.display()))?;
            }
        }
    }
    let child_cfg = cfg_child(&cfg);
    let results = rt.block_on(async {
        let mut out: Vec<Option<Result<(RunResult, Manifest), String>>> =
            (0..children.len()).map(|_| None).collect();
        let mut set = tokio::task::JoinSet::new();
        let mut pending = children.into_iter().enumerate();
        loop {
            while set.len() < options.parallel.max(1) {
                let Some((i, (at, child))) = pending.next() else { break };
                let (cfg, launcher) = (child_cfg.clone(), launcher.clone());
                set.spawn(async move {
                    let r = checked_run(&cfg, seed, &at, &launcher, Drive::Child(Box::new(child)))
                        .await
                        .and_then(|(r, m)| r.write(&at).map(|()| (r, m)));
                    (i, r)
                });
            }
            let Some(done) = set.join_next().await else { break };
            match done {
                Ok((i, r)) => out[i] = Some(r),
                Err(e) => return Err(format!("a child's task: {e}")),
            }
        }
        Ok(out)
    })?;
    for (s, r) in report.states.iter_mut().zip(results) {
        match r {
            Some(Ok((r, _))) => {
                s.validity = Some(r.validity);
                s.fingerprint = r.fingerprint;
            }
            Some(Err(e)) => s.error = Some(e),
            None => s.error = Some("never run".into()),
        }
        if s.validity == Some(Validity::Valid) && !options.keep_passing {
            std::fs::remove_dir_all(run.join(&s.dir)).map_err(|e| format!("{}: {e}", s.dir))?;
            s.removed = true;
        }
    }
    let text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    std::fs::write(base.join("report.json"), text + "\n").map_err(|e| e.to_string())?;
    Ok(report)
}
fn cfg_child(cfg: &RunConfig) -> RunConfig {
    let mut c = cfg.clone();
    c.boundaries = false;
    c
}
async fn segment_run(
    cfg: &RunConfig,
    seed: u64,
    dir: &Path,
    launcher: &Launcher,
) -> Result<(RunResult, runner::Ran), String> {
    let ran = runner::run(cfg, seed, dir, launcher, Drive::Workload).await?;
    let (result, _) = crate::campaign::check_run(cfg, seed, dir, &ran)?;
    result.write(dir)?;
    if let Some(want) = cfg.schedule.drive_txns {
        let entries = history::file::read_path(dir.join("history.wh"))
            .map_err(|e| format!("the segment's history: {e}"))?
            .entries;
        whole_segment(&entries, want)?;
    }
    Ok((result, ran))
}
#[must_use]
pub fn drive_end(entries: &[Entry]) -> u64 {
    entries
        .iter()
        .find(|e| matches!(e.event, Event::Phase { phase: types::Phase::Heal }))
        .or(entries.last())
        .map_or(0, |e| e.time_ns)
}
struct Lister<'a> {
    run: &'a Path,
    seg: &'a Path,
    seed: u64,
    disk: crate::config::DiskConfig,
    cap: usize,
}
impl Lister<'_> {
    #[allow(clippy::too_many_arguments)]
    fn boundary(
        &self,
        report: &mut Report,
        children: &mut Vec<(PathBuf, Child)>,
        at: &Path,
        n: usize,
        b: &disk::serve::Boundary,
        role: Option<(Role, NodeId)>,
        prefix_of: &dyn Fn(&CrashRecord) -> Result<Vec<Entry>, String>,
    ) -> Result<(), String> {
        let d = self.disk;
        let sync = match b.op {
            Some(op) => format!("{op:?} {:?}", b.path).to_lowercase(),
            None => "the drive's end".to_string(),
        };
        let whose =
            role.map_or_else(String::new, |(r, node)| format!("{} node {}, ", r.name(), node.0));
        let mut seen: BTreeMap<String, ()> = BTreeMap::new();
        let mut made = 0usize;
        for fs in [d.fs, FsProfile::Strict] {
            let fs = fs.usable()?;
            let strict_only = fs != d.fs;
            for (targeted, choices) in b.model.enumerate(fs, d.sector, self.cap) {
                report.listed += 1;
                let plan = b.model.plan_with(fs, d.sector, &choices);
                let at = at.join(made.to_string());
                let image = at.join(crate::fanout::IMAGE);
                std::fs::create_dir_all(&at).map_err(|e| e.to_string())?;
                disk::serve::copy_tree(&b.files, &image)
                    .map_err(|e| format!("{}: {e}", image.display()))?;
                let crash_report = b
                    .model
                    .apply(&plan, &image)
                    .map_err(|e| format!("{}: {e}", image.display()))?;
                let hash = crate::fanout::image_hash(&image).map_err(|e| e.to_string())?;
                if seen.insert(hash.clone(), ()).is_some() {
                    std::fs::remove_dir_all(&at).map_err(|e| e.to_string())?;
                    continue;
                }
                made += 1;
                if let Some(peers) = &b.peers {
                    let mut names: Vec<std::ffi::OsString> = std::fs::read_dir(peers)
                        .map_err(|e| format!("{}: {e}", peers.display()))?
                        .map(|e| e.map(|e| e.file_name()))
                        .collect::<Result<_, _>>()
                        .map_err(|e| format!("{}: {e}", peers.display()))?;
                    names.sort();
                    let to = at.join(crate::fanout::PEERS);
                    std::fs::create_dir_all(&to).map_err(|e| e.to_string())?;
                    for m in names {
                        disk::serve::copy_tree(&peers.join(&m), &to.join(&m))
                            .map_err(|e| format!("{}: {e}", to.display()))?;
                    }
                }
                let record = CrashRecord {
                    plan,
                    choices: Some(choices),
                    planning: None,
                    report: crash_report,
                };
                let pre = prefix_of(&record)?;
                let crash = pre.last().map_or(0, |e| e.index);
                let child = Child {
                    prefix: pre,
                    image,
                    parent: Parent {
                        dir: self.seg.display().to_string(),
                        seed: format!("0x{}", seed_name(self.seed)),
                        crash,
                        child: made as u64 - 1,
                        how: format!(
                            "enumerate: {whose}boundary {n} ({sync}), {}{}",
                            targeted.label(),
                            if strict_only { ", strict only" } else { "" }
                        ),
                        image: Some(hash.clone()),
                    },
                    sweep: None,
                    own: None,
                };
                report.states.push(State {
                    boundary: n,
                    sync: sync.clone(),
                    label: targeted.label(),
                    targeted: targeted.is_targeted(),
                    strict_only,
                    image: hash,
                    dir: at.strip_prefix(self.run).unwrap_or(&at).display().to_string(),
                    validity: None,
                    fingerprint: None,
                    error: None,
                    removed: false,
                    role: role.map(|(r, _)| r),
                    node: role.map(|(_, n)| n),
                });
                children.push((at, child));
            }
        }
        Ok(())
    }
}
pub fn whole_segment(entries: &[history::Entry], want: u64) -> Result<(), String> {
    let settles: Vec<u64> = entries
        .iter()
        .filter(|e| matches!(e.event, Event::Invoke { phase: types::Phase::Settle, .. }))
        .map(|e| e.index)
        .collect();
    if !settles.is_empty() {
        let served = entries.iter().any(|e| {
            matches!(
                & e.event, Event::Complete { invoke, completion, .. } if completion
                .outcome == history::Outcome::Ok && settles.contains(invoke)
            )
        });
        if !served {
            return Err(format!(
                "the cluster never served: none of its {} settle reads was answered ok within \
                 the run's budget, so its drive never ran and nothing of it is enumerated",
                settles.len()
            ));
        }
    }
    let drove = drive_transactions(entries);
    if drove < want {
        return Err(format!(
            "the segment ran {drove} of its {want} transactions (its time cap or its workload's \
             end came first): nothing of it is enumerated"
        ));
    }
    Ok(())
}
#[must_use]
pub fn drive_transactions(entries: &[history::Entry]) -> u64 {
    entries
        .iter()
        .filter(|e| matches!(e.event, Event::Invoke { phase: types::Phase::Drive, .. }))
        .count() as u64
}
#[must_use]
pub fn child_dir(run: &Path, n: usize, k: usize) -> PathBuf {
    run.join(ENUMERATE).join(n.to_string()).join(k.to_string())
}
#[derive(Debug, Clone)]
pub struct Target {
    pub fault: String,
    pub class: String,
    pub at: String,
    pub sweep: runner::Sweep,
    pub rot: Option<crate::config::RotSettings>,
    pub skipped: Option<String>,
}
#[must_use]
pub fn sweep_targets(
    ops: &[&disk::journal::Entry],
    sizes: &BTreeMap<String, u64>,
    contract: &types::Contract,
    sector: u32,
    next: u64,
) -> Vec<Target> {
    use disk::policy::{Action, Errno};
    let unit = u64::from(sector.max(1));
    let mut targets: Vec<Target> = Vec::new();
    let mut read: BTreeMap<String, (String, BTreeSet<u64>)> = BTreeMap::new();
    for e in ops {
        if e.key.op == types::FsOpKind::Read
            && let Some(c) = &e.key.class
        {
            let size = sizes.get(&e.key.path).copied().unwrap_or(0);
            let end = e.offset.saturating_add(e.size.max(1)).min(size);
            let covered = (e.offset / unit..end.div_ceil(unit)).filter(|s| s * unit < size);
            let at =
                read.entry(e.key.path.clone()).or_insert_with(|| (c.0.clone(), BTreeSet::new()));
            at.1.extend(covered);
        }
    }
    let mut classes_seen: BTreeSet<String> = BTreeSet::new();
    for (path, (class, sectors)) in &read {
        if !classes_seen.insert(class.clone()) {
            continue;
        }
        for &s in sectors {
            for (name, kind) in [
                ("bit-flip", types::Rot::Bit),
                ("zeros", types::Rot::Zero),
                ("junk", types::Rot::Junk),
            ] {
                let package = faults::rot::RotConfig {
                    kinds: vec![kind],
                    zones: vec![faults::rot::Zone {
                        class: Some(class.clone()),
                        extent: faults::rot::Extent::Range(s * unit, (s + 1) * unit),
                        chunk: unit,
                    }],
                    budget: 1,
                    max_zones: None,
                    down: 0.0,
                    live: 0.0,
                    read: 1.0,
                    transient: 0.0,
                    write: 0.0,
                    sector,
                };
                let skipped = (!contract.detects(kind.damage()))
                    .then(|| format!("the contract has no damage entry detecting {kind:?}"));
                targets.push(Target {
                    fault: name.into(),
                    class: class.clone(),
                    at: format!("{path} sector {s}"),
                    sweep: runner::Sweep::Damage,
                    rot: Some(crate::config::RotSettings { package, refusals: 2 }),
                    skipped,
                });
            }
        }
    }
    let recovery = ops.iter().filter(|e| e.phase == types::NodePhase::Recovering);
    for e in recovery {
        let errnos: &[(&str, Errno)] = match e.key.op {
            types::FsOpKind::Read => &[("read-eio", Errno::Io)],
            types::FsOpKind::Write => &[("write-eio", Errno::Io), ("enospc", Errno::NoSpace)],
            _ => &[],
        };
        for (name, errno) in errnos {
            let action = Action::Errno(*errno);
            let skipped = action
                .class()
                .filter(|c| contract.combined(&[*c], 1, 1).is_none())
                .map(|c| format!("the contract has no clause for {c:?}"));
            let recorded = crate::replay::Recorded {
                faults: vec![(next, e.key.clone(), action)],
                ..crate::replay::Recorded::default()
            };
            targets.push(Target {
                fault: (*name).into(),
                class: e.key.class.as_ref().map_or_else(|| "other".into(), |c| c.0.clone()),
                at: format!("{:?} {} #{}", e.key.op, e.key.path, e.key.nth).to_lowercase(),
                sweep: runner::Sweep::Recorded(Box::new(recorded)),
                rot: None,
                skipped,
            });
        }
    }
    targets
}
pub const SWEEP: &str = "sweep";
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Swept {
    pub fault: String,
    pub class: String,
    pub at: String,
    pub skipped: Option<String>,
    pub delivered: bool,
    pub dir: String,
    pub validity: Option<Validity>,
    pub fingerprint: Option<Fingerprint>,
    pub error: Option<String>,
    #[serde(default)]
    pub removed: bool,
    #[serde(default)]
    pub role: Option<Role>,
    #[serde(default)]
    pub node: Option<NodeId>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SweepReport {
    pub segment: Option<Validity>,
    pub faults: Vec<Swept>,
    #[serde(default)]
    pub roles: BTreeMap<Role, NodeId>,
}
impl SweepReport {
    #[must_use]
    pub fn skipped(&self) -> usize {
        self.faults.iter().filter(|f| f.skipped.is_some()).count()
    }
    #[must_use]
    pub fn first_failure(&self) -> Option<&Swept> {
        self.faults.iter().find(|f| f.validity == Some(Validity::Invalid))
    }
    #[must_use]
    pub fn validity(&self) -> Validity {
        let ran: Vec<Validity> = self
            .faults
            .iter()
            .filter(|f| f.skipped.is_none())
            .map(|f| match (f.validity, f.delivered, &f.error) {
                (Some(Validity::Invalid), _, None) => Validity::Invalid,
                (Some(v), true, None) => v,
                _ => Validity::Unknown,
            })
            .collect();
        if ran.is_empty() { Validity::Unknown } else { Validity::merge_all(ran) }
    }
}
pub fn sweep(run: &Path, options: Options) -> Result<SweepReport, String> {
    let manifest = Manifest::read(run)?;
    let seed = manifest.seed()?;
    let mut cfg = segment_config(&manifest, options.ops)?;
    cfg.boundaries = false;
    let base = run.join(SWEEP);
    if base.exists() {
        return Err(format!("{} exists already", base.display()));
    }
    std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let launcher = Launcher::new();
    let _ = launcher.shutdown_on_signals();
    let _guard = launcher.guard();
    let seg = base.join("segment");
    let (segment, _) = rt.block_on(segment_run(&cfg, seed, &seg, &launcher))?;
    if segment.validity != Validity::Valid {
        return Err(format!(
            "the segment is {:?} on its own: nothing of it is swept",
            segment.validity
        ));
    }
    let seg_manifest = Manifest::read(&seg)?;
    let contract = seg_manifest.contract.clone().ok_or("the segment's manifest has no contract")?;
    let entries = history::file::read_path(seg.join("history.wh"))
        .map_err(|e| format!("the segment's history: {e}"))?
        .entries;
    let sector = cfg.disk.map_or(512, |d| d.sector);
    let mut report = SweepReport { segment: Some(segment.validity), ..SweepReport::default() };
    let mut children: Vec<SweepChild> = Vec::new();
    let sweeper = Sweeper { run, seg: &seg, seed, cfg: &cfg, contract: &contract };
    match &cfg.spec.cluster {
        None => {
            let journal = crate::properties::journals(&seg).into_iter().next().unwrap_or_default();
            let ops = journal_ops(&journal);
            let last = ops.iter().map(|e| e.incarnation).max().unwrap_or(0);
            let last_ops: Vec<&disk::journal::Entry> = ops
                .iter()
                .copied()
                .filter(|e| {
                    e.incarnation == last
                        && matches!(
                            e.phase,
                            types::NodePhase::Recovering | types::NodePhase::Serving
                        )
                })
                .collect();
            let backing = seg.join("nodes/0/backing");
            let sizes = file_sizes(&last_ops, &backing);
            let targets = sweep_targets(&last_ops, &sizes, &contract, sector, last + 1);
            let from = SweepFrom { backing: &backing, peers: &[], prefix: &entries, role: None };
            sweeper.push(&mut report, &mut children, &base, targets, &from)?;
        }
        Some(spec) => {
            let members: Vec<NodeId> = (0..spec.nodes).map(NodeId).collect();
            report.roles = role_nodes(&entries, &members, drive_end(&entries));
            let classes: Vec<wire::FileClassSpec> =
                seg_manifest.hello()?.map(|h| h.file_classes).unwrap_or_default();
            for (role, node) in &report.roles.clone() {
                let prefix = sweep_prefix(&entries, *node, &classes);
                let backing = seg.join("nodes").join(node.0.to_string()).join("backing");
                let peers: Vec<(NodeId, PathBuf)> = members
                    .iter()
                    .filter(|m| *m != node)
                    .map(|m| (*m, seg.join("nodes").join(m.0.to_string()).join("backing")))
                    .collect();
                let from = SweepFrom {
                    backing: &backing,
                    peers: &peers,
                    prefix: &prefix,
                    role: Some((*role, *node)),
                };
                let at = base.join(role.name());
                let clean = at.join("clean");
                let child = sweeper.child(&clean, &from, None, "sweep: clean".into(), 0)?;
                let child_cfg = Sweeper::child_cfg(&cfg, &contract, None, &clean)?;
                let (r, _) = rt.block_on(checked_run(
                    &child_cfg,
                    seed,
                    &clean,
                    &launcher,
                    Drive::Child(Box::new(child)),
                ))?;
                r.write(&clean)?;
                if r.validity != Validity::Valid {
                    return Err(format!(
                        "the {} node {}'s clean child ({}) is {:?} on its own{}: nothing of it is \
                         swept",
                        role.name(),
                        node.0,
                        clean.display(),
                        r.validity,
                        r.fingerprint.as_ref().map_or_else(String::new, |f| format!(" ({f})"))
                    ));
                }
                let journal = crate::properties::node_journals(&clean)
                    .into_iter()
                    .find_map(|(n, j)| (n == node.0).then_some(j))
                    .unwrap_or_default();
                let inc = next_incarnation(&prefix, *node);
                let ops = recovery_ops(&journal, inc);
                let sizes = file_sizes(&ops, &backing);
                let targets = sweep_targets(&ops, &sizes, &contract, sector, inc);
                if !options.keep_passing {
                    std::fs::remove_dir_all(&clean)
                        .map_err(|e| format!("{}: {e}", clean.display()))?;
                }
                sweeper.push(&mut report, &mut children, &at, targets, &from)?;
            }
        }
    }
    let results = rt.block_on(async {
        let mut out: BTreeMap<usize, (Result<RunResult, String>, usize)> = BTreeMap::new();
        let mut set = tokio::task::JoinSet::new();
        let mut pending = children.into_iter();
        loop {
            while set.len() < options.parallel.max(1) {
                let Some(SweepChild { index, at, cfg, child, prefix }) = pending.next() else {
                    break;
                };
                let launcher = launcher.clone();
                set.spawn(async move {
                    let r = checked_run(&cfg, seed, &at, &launcher, Drive::Child(Box::new(child)))
                        .await
                        .and_then(|(r, _)| r.write(&at).map(|()| r));
                    (index, (r, prefix))
                });
            }
            let Some(done) = set.join_next().await else { break };
            match done {
                Ok((i, r)) => {
                    out.insert(i, r);
                }
                Err(e) => return Err(format!("a child's task: {e}")),
            }
        }
        Ok(out)
    })?;
    for (i, (r, prefix)) in results {
        let s = &mut report.faults[i];
        match r {
            Ok(r) => {
                s.validity = Some(r.validity);
                s.fingerprint = r.fingerprint;
                let h = history::file::read_path(run.join(&s.dir).join("history.wh"))
                    .map(|h| h.entries)
                    .unwrap_or_default();
                s.delivered = delivered(&h, prefix);
            }
            Err(e) => s.error = Some(e),
        }
        if s.validity == Some(Validity::Valid)
            && s.delivered
            && s.error.is_none()
            && !options.keep_passing
        {
            std::fs::remove_dir_all(run.join(&s.dir)).map_err(|e| format!("{}: {e}", s.dir))?;
            s.removed = true;
        }
    }
    let text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    std::fs::write(base.join("report.json"), text + "\n").map_err(|e| e.to_string())?;
    Ok(report)
}
#[must_use]
pub fn delivered(entries: &[Entry], prefix: usize) -> bool {
    entries
        .iter()
        .skip(prefix)
        .any(|e| matches!(e.event, Event::Fault { .. } | Event::Damage { .. }))
}
fn journal_ops(journal: &[disk::journal::Record]) -> Vec<&disk::journal::Entry> {
    journal
        .iter()
        .filter_map(|r| match r {
            disk::journal::Record::Op(e) => Some(e),
            _ => None,
        })
        .collect()
}
fn file_sizes(ops: &[&disk::journal::Entry], backing: &Path) -> BTreeMap<String, u64> {
    ops.iter()
        .map(|e| {
            (
                e.key.path.clone(),
                std::fs::metadata(backing.join(&e.key.path)).map_or(0, |m| m.len()),
            )
        })
        .collect()
}
#[must_use]
pub fn recovery_ops(journal: &[disk::journal::Record], inc: u64) -> Vec<&disk::journal::Entry> {
    journal_ops(journal)
        .into_iter()
        .filter(|e| e.incarnation == inc && e.phase == types::NodePhase::Recovering)
        .collect()
}
#[must_use]
pub fn next_incarnation(prefix: &[Entry], node: NodeId) -> u64 {
    prefix
        .iter()
        .filter_map(|e| match &e.event {
            Event::Launch { node: n, incarnation, .. } if *n == node => {
                Some(u64::from(incarnation.0) + 1)
            }
            _ => None,
        })
        .max()
        .unwrap_or(0)
}
pub const SWEPT: &str = "sweep-node";
#[must_use]
pub fn sweep_prefix(
    entries: &[Entry],
    node: NodeId,
    classes: &[wire::FileClassSpec],
) -> Vec<Entry> {
    let mut out = entries.to_vec();
    out.push(Entry {
        index: out.len() as u64,
        time_ns: out.last().map_or(0, |e| e.time_ns),
        event: Event::Note {
            node: Some(node),
            kind: SWEPT.into(),
            detail: runner::encode(&classes.to_vec()),
        },
    });
    out
}
struct SweepChild {
    index: usize,
    at: PathBuf,
    cfg: RunConfig,
    child: Child,
    prefix: usize,
}
struct SweepFrom<'a> {
    backing: &'a Path,
    peers: &'a [(NodeId, PathBuf)],
    prefix: &'a [Entry],
    role: Option<(Role, NodeId)>,
}
struct Sweeper<'a> {
    run: &'a Path,
    seg: &'a Path,
    seed: u64,
    cfg: &'a RunConfig,
    contract: &'a types::Contract,
}
impl Sweeper<'_> {
    fn push(
        &self,
        report: &mut SweepReport,
        children: &mut Vec<SweepChild>,
        base: &Path,
        targets: Vec<Target>,
        from: &SweepFrom<'_>,
    ) -> Result<(), String> {
        let whose = from
            .role
            .map_or_else(String::new, |(r, node)| format!("{} node {}, ", r.name(), node.0));
        for (k, t) in targets.into_iter().enumerate() {
            let at = base.join(k.to_string());
            let s = Swept {
                fault: t.fault,
                class: t.class,
                at: t.at,
                skipped: t.skipped,
                delivered: false,
                dir: at.strip_prefix(self.run).unwrap_or(&at).display().to_string(),
                validity: None,
                fingerprint: None,
                error: None,
                removed: false,
                role: from.role.map(|(r, _)| r),
                node: from.role.map(|(_, n)| n),
            };
            if s.skipped.is_none() {
                let index = report.faults.len();
                let how = format!("sweep: {whose}{} at {}", s.fault, s.at);
                let child = self.child(&at, from, Some(t.sweep), how, index)?;
                let cfg = Self::child_cfg(self.cfg, self.contract, t.rot, &at)?;
                let prefix = from.prefix.len();
                children.push(SweepChild { index, at, cfg, child, prefix });
            }
            report.faults.push(s);
        }
        Ok(())
    }
    fn child(
        &self,
        at: &Path,
        from: &SweepFrom<'_>,
        sweep: Option<runner::Sweep>,
        how: String,
        index: usize,
    ) -> Result<Child, String> {
        let image = at.join(crate::fanout::IMAGE);
        std::fs::create_dir_all(at).map_err(|e| e.to_string())?;
        sweep_image(from.backing, &image)?;
        for (m, backing) in from.peers {
            sweep_image(backing, &at.join(crate::fanout::PEERS).join(m.0.to_string()))?;
        }
        let crash = from.prefix.last().map_or(0, |e| e.index);
        let hash = crate::fanout::image_hash(&image).map_err(|e| e.to_string())?;
        Ok(Child {
            prefix: from.prefix.to_vec(),
            image,
            parent: Parent {
                dir: self.seg.display().to_string(),
                seed: format!("0x{}", seed_name(self.seed)),
                crash,
                child: index as u64,
                how,
                image: Some(hash),
            },
            sweep,
            own: None,
        })
    }
    fn child_cfg(
        cfg: &RunConfig,
        contract: &types::Contract,
        rot: Option<crate::config::RotSettings>,
        at: &Path,
    ) -> Result<RunConfig, String> {
        let mut c = cfg.clone();
        if let Some(rot) = rot.as_ref().filter(|_| cfg.spec.cluster.is_none()) {
            let mut faults = toml::Table::new();
            faults.insert("packages".into(), toml::Value::Array(vec!["rot".into()]));
            faults.insert("rot".into(), rot.to_table().into());
            c.doc.insert("faults".into(), faults.into());
            let read = RunConfig::from_doc(&c.path, c.doc.clone())
                .map_err(|e| format!("{}: the child's config: {e}", at.display()))?;
            if read.rot.as_ref() != Some(rot) {
                return Err(format!(
                    "{}: its rot does not read back from its config",
                    at.display()
                ));
            }
        }
        c.rot = rot;
        c.spec.contract = Some(contract.clone());
        Ok(c)
    }
}
fn sweep_image(backing: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    disk::serve::copy_tree(backing, to).map_err(|e| format!("{}: {e}", to.display()))?;
    let orphans = to.join(disk::model::ORPHANS);
    if orphans.exists() {
        std::fs::remove_dir_all(&orphans).map_err(|e| e.to_string())?;
    }
    Ok(())
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Primary,
    Follower,
}
impl Role {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Role::Primary => "primary",
            Role::Follower => "follower",
        }
    }
}
#[must_use]
pub fn role_at(entries: &[Entry], node: NodeId, ns: u64) -> Role {
    let leader = entries
        .iter()
        .take_while(|e| e.time_ns <= ns)
        .filter_map(|e| match &e.event {
            Event::Note { kind, detail, .. } if kind == "leader" => {
                ::faults::anchor::leader_of(detail)
            }
            _ => None,
        })
        .last();
    if leader == Some(node) { Role::Primary } else { Role::Follower }
}
#[must_use]
pub fn role_nodes(entries: &[Entry], members: &[NodeId], ns: u64) -> BTreeMap<Role, NodeId> {
    let mut out = BTreeMap::new();
    for n in members {
        out.entry(role_at(entries, *n, ns)).or_insert(*n);
    }
    out
}
pub fn cut_sound(entries: &[Entry], ns: u64) -> Result<(), String> {
    let cut = entries.iter().position(|e| e.time_ns > ns).unwrap_or(entries.len());
    let mut open: BTreeSet<u64> = BTreeSet::new();
    for e in &entries[..cut] {
        match &e.event {
            Event::Invoke { .. } => {
                open.insert(e.index);
            }
            Event::Complete { invoke, .. } | Event::Abandon { invoke, .. } => {
                open.remove(invoke);
            }
            _ => {}
        }
    }
    if open.len() > 1 {
        return Err(format!(
            "{} calls open at the cut (invocations {}): an abandoned call's reads could name a \
             write no prefix holds",
            open.len(),
            open.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
        ));
    }
    let Some(&b) = open.iter().next() else { return Ok(()) };
    for e in &entries[cut..] {
        match &e.event {
            Event::Complete { invoke, .. } | Event::Abandon { invoke, .. } if *invoke == b => {
                return Ok(());
            }
            Event::Invoke { .. } => {
                return Err(format!(
                    "invocation {} began while invocation {b}, open at the cut, ran: its reads \
                     could name that call's writes, which no prefix holds",
                    e.index
                ));
            }
            _ => {}
        }
    }
    Ok(())
}
pub fn cluster_prefix(
    entries: &[Entry],
    ns: u64,
    node: NodeId,
    running: &BTreeMap<NodeId, Incarnation>,
    crash: &CrashRecord,
) -> Result<Vec<Entry>, String> {
    cut_sound(entries, ns)?;
    let inc =
        *running.get(&node).ok_or_else(|| format!("node {} not running at the cut", node.0))?;
    let mut out = prefix_on(entries, ns, node, inc, crash);
    for (n, i) in running {
        if *n == node {
            continue;
        }
        let index = out.len() as u64;
        let time_ns = out.last().map_or(ns, |e| e.time_ns.max(ns));
        out.push(Entry {
            index,
            time_ns,
            event: Event::Kill {
                node: *n,
                incarnation: *i,
                cause: KillCause::Other(PEER_STOPPED.into()),
                anchor: None,
            },
        });
    }
    Ok(out)
}
pub const PEER_STOPPED: &str = "enumerate-peer";
#[must_use]
pub fn running_at(entries: &[Entry], ns: u64) -> BTreeMap<NodeId, Incarnation> {
    let mut out = BTreeMap::new();
    for e in entries.iter().take_while(|e| e.time_ns <= ns) {
        match &e.event {
            Event::Launch { node, incarnation, .. } => {
                out.insert(*node, *incarnation);
            }
            Event::Kill { node, incarnation, .. } if out.get(node) == Some(incarnation) => {
                out.remove(node);
            }
            _ => {}
        }
    }
    out
}
