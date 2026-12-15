use crate::campaign::{RunSummary, check_dir, one};
use crate::composer::{KillWhy, NodeCall, RunCall};
use crate::config::RunConfig;
use crate::runner::Drive;
use disk::model::CrashRecord;
use disk::policy::{Action, FaultRecord, Matches};
use generators::{Body, Ctx, Event, Gen, Next, NodeChange, Op};
use history::{Entry, Event as HEvent, FaultStep, KillCause, Outcome};
use proc::Launcher;
use random::Choices;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use types::{FaultKey, Fingerprint, Incarnation, NodeId, Phase, Validity, WorkerId};
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Txn {
        ordinal: usize,
        worker: WorkerId,
        intent: history::Bytes,
    },
    Kill {
        after: BTreeSet<usize>,
        serving: BTreeSet<NodeId>,
    },
    Lifecycle {
        call: NodeCall,
        kill_ns: Option<u64>,
        after: BTreeSet<usize>,
        serving: BTreeSet<NodeId>,
    },
    Act {
        resolved: faults::Resolved,
        after: BTreeSet<usize>,
        serving: BTreeSet<NodeId>,
    },
}
impl Step {
    #[must_use]
    pub fn ends(&self) -> Vec<NodeId> {
        match self {
            Step::Txn { .. } => vec![],
            Step::Kill { .. } => vec![NodeId(0)],
            Step::Lifecycle { call, kill_ns, .. } => {
                if *call == NodeCall::Shutdown || kill_ns.is_some() {
                    vec![NodeId(0)]
                } else {
                    vec![]
                }
            }
            Step::Act { resolved, .. } => ends(&resolved.act),
        }
    }
}
fn ends(act: &faults::Act) -> Vec<NodeId> {
    match act {
        faults::Act::Kill { nodes }
        | faults::Act::PowerLoss { nodes }
        | faults::Act::Replace { nodes } => nodes.clone(),
        _ => vec![],
    }
}
pub const REPLAYED_ACT: &str = "a replayed act";
pub const FAULT_MATCHES: &str = "replay-fault-matches";
pub const DAMAGE_MATCHES: &str = "replay-damage-matches";
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedDamage {
    pub node: NodeId,
    pub incarnation: u64,
    pub anchor: Option<FaultKey>,
    pub how: types::Rot,
    pub path: String,
    pub class: Option<types::FileClass>,
    pub offset: u64,
    pub len: u64,
    pub before: Vec<u8>,
    pub after: Vec<u8>,
    pub read: Option<types::ReadDamage>,
    pub intended: Option<u64>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recorded {
    pub faults: Vec<(u64, FaultKey, Action)>,
    pub crashes: BTreeMap<Incarnation, (u64, CrashRecord)>,
    pub node_crashes: BTreeMap<(NodeId, Incarnation), (u64, CrashRecord)>,
    pub damage: Vec<RecordedDamage>,
    pub scores: BTreeMap<(u64, FaultKey), u32>,
}
impl Recorded {
    #[must_use]
    pub fn without_damage(&self) -> Recorded {
        Recorded {
            faults: self
                .faults
                .iter()
                .filter(|(_, _, a)| *a != Action::DamageAfter)
                .cloned()
                .collect(),
            crashes: self.crashes.clone(),
            node_crashes: self.node_crashes.clone(),
            damage: Vec::new(),
            scores: self.scores.clone(),
        }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub outcomes: Vec<Option<Outcome>>,
    pub incarnations: u64,
    pub recorded: Recorded,
    pub anchored_kills: usize,
    pub ballast: Vec<check::ballast::Record>,
    pub builds: BTreeMap<u32, usize>,
}
#[derive(Deserialize)]
struct KillDetail {
    why: KillWhy,
}
impl Plan {
    #[must_use]
    pub fn from_history(entries: &[Entry]) -> Plan {
        let mut plan = Plan::default();
        let mut ordinal_of: BTreeMap<u64, usize> = BTreeMap::new();
        let mut completed: BTreeSet<usize> = BTreeSet::new();
        let mut pending_kill: Option<usize> = None;
        let mut anchored: BTreeSet<usize> = BTreeSet::new();
        let mut phase = Phase::Setup;
        let mut ready: BTreeSet<NodeId> = BTreeSet::new();
        let mut initial: Option<BTreeSet<NodeId>> = None;
        let mut back: BTreeSet<NodeId> = BTreeSet::new();
        for e in entries {
            match &e.event {
                HEvent::Phase { phase: p } => {
                    phase = *p;
                    if phase == Phase::Drive && initial.is_none() {
                        initial = Some(ready.clone());
                    }
                }
                HEvent::Ready { node, .. } => {
                    ready.insert(*node);
                    if initial.is_some() {
                        back.insert(*node);
                    }
                }
                HEvent::Exit { node, .. } => {
                    ready.remove(node);
                    back.remove(node);
                }
                HEvent::Invoke { worker, intent, phase: Phase::Drive, .. } => {
                    let intent = intent.clone();
                    let ordinal = plan.outcomes.len();
                    plan.outcomes.push(None);
                    ordinal_of.insert(e.index, ordinal);
                    plan.steps.push(Step::Txn { ordinal, worker: *worker, intent });
                }
                HEvent::Complete { invoke, completion, .. } => {
                    if let Some(&o) = ordinal_of.get(invoke) {
                        plan.outcomes[o] = Some(completion.outcome);
                        completed.insert(o);
                    }
                }
                HEvent::Abandon { invoke, .. } => {
                    if let Some(&o) = ordinal_of.get(invoke) {
                        plan.outcomes[o] = Some(Outcome::Info);
                        completed.insert(o);
                    }
                }
                HEvent::FaultOp { op, scope } if op.step == FaultStep::Invoke => {
                    let why = op.detail.decode::<KillDetail>().map(|d| d.why);
                    let lifecycle = op.detail.decode::<crate::runner::LifecycleDetail>();
                    if op.kind.0 == "upgrade"
                        && let Ok(u) = op.detail.decode::<crate::runner::UpgradeDetail>()
                    {
                        plan.builds.insert(u.incarnation, u.build);
                    }
                    let serving = back.clone();
                    let step = if op.kind.0 == "kill" && why.is_ok_and(|w| w != KillWhy::Heal) {
                        pending_kill = Some(plan.steps.len());
                        Some(Step::Kill { after: completed.clone(), serving })
                    } else if matches!(op.kind.0.as_str(), "maintain" | "shutdown")
                        && let Ok(d) = lifecycle
                    {
                        let (call, kill_ns) = (d.call, d.kill_ns);
                        Some(Step::Lifecycle { call, kill_ns, after: completed.clone(), serving })
                    } else if phase == Phase::Drive
                        && let Ok(act) = op.detail.decode::<faults::Act>()
                    {
                        let resolved = faults::Resolved { act, scope: *scope };
                        Some(Step::Act { resolved, after: completed.clone(), serving })
                    } else {
                        None
                    };
                    if let Some(step) = step {
                        for n in step.ends() {
                            ready.remove(&n);
                            back.remove(&n);
                        }
                        plan.steps.push(step);
                    }
                }
                HEvent::Fault { incarnation, key, action, .. } => {
                    if let Ok(r) = action.decode::<FaultRecord>() {
                        let inc = u64::from(incarnation.0);
                        plan.recorded.faults.push((inc, key.clone(), r.action));
                        if let Some(s) = r.score {
                            plan.recorded.scores.insert((inc, key.clone()), s);
                        }
                    }
                }
                HEvent::Kill { incarnation, cause: KillCause::Timer, anchor, .. } => {
                    let step = pending_kill.take();
                    if let Some(key) = anchor {
                        let inc = u64::from(incarnation.0);
                        plan.recorded.faults.push((inc, key.clone(), Action::KillAfter));
                        plan.anchored_kills += 1;
                        anchored.extend(step);
                    }
                }
                HEvent::PowerLoss { node, incarnation, seed, image, .. } => {
                    if let Ok(r) = image.decode::<CrashRecord>() {
                        plan.recorded
                            .node_crashes
                            .insert((*node, *incarnation), (*seed, r.clone()));
                        plan.recorded.crashes.insert(*incarnation, (*seed, r));
                    }
                }
                HEvent::Damage {
                    node,
                    incarnation,
                    how,
                    path,
                    class,
                    offset,
                    len,
                    before,
                    after,
                    anchor,
                    read,
                    intended,
                    ..
                } => {
                    plan.recorded.damage.push(RecordedDamage {
                        node: *node,
                        incarnation: u64::from(incarnation.0),
                        anchor: anchor.clone(),
                        how: *how,
                        path: path.clone(),
                        class: class.clone(),
                        offset: *offset,
                        len: *len,
                        before: before.0.clone(),
                        after: after.0.clone(),
                        read: *read,
                        intended: *intended,
                    });
                }
                HEvent::Launch { .. } => plan.incarnations += 1,
                _ => {}
            }
        }
        plan.steps = plan
            .steps
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !anchored.contains(i))
            .map(|(_, s)| s)
            .collect();
        plan.ballast = check::ballast::records(entries)
            .map(|(_, r)| r)
            .filter(|r| !matches!(r, check::ballast::Record::Done { .. }))
            .collect();
        plan
    }
    #[must_use]
    pub fn faults(&self) -> usize {
        self.recorded.faults.len()
    }
    #[must_use]
    pub fn without_damage(&self) -> Plan {
        Plan { recorded: self.recorded.without_damage(), ..self.clone() }
    }
    #[must_use]
    pub fn kills(&self) -> usize {
        self.steps.iter().filter(|s| matches!(s, Step::Kill { .. })).count()
    }
    #[must_use]
    pub fn acts(&self) -> usize {
        self.steps.iter().filter(|s| matches!(s, Step::Act { .. })).count()
    }
}
pub type Rebase<I> = Arc<dyn Fn(&I, Option<&I>) -> Option<I> + Send + Sync>;
#[derive(Clone)]
pub struct ReplayGen<I> {
    steps: Arc<[Decoded<I>]>,
    next: usize,
    running: BTreeMap<WorkerId, usize>,
    completed: Arc<BTreeSet<usize>>,
    last: BTreeMap<WorkerId, I>,
    rebase: Rebase<I>,
    ending: BTreeSet<NodeId>,
    in_flight: Vec<NodeId>,
    left: BTreeSet<NodeId>,
}
impl<I> std::fmt::Debug for ReplayGen<I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplayGen").field("next", &self.next).finish_non_exhaustive()
    }
}
#[derive(Debug, Clone)]
enum Decoded<I> {
    Txn {
        ordinal: usize,
        worker: WorkerId,
        intent: I,
    },
    Kill {
        after: BTreeSet<usize>,
        serving: BTreeSet<NodeId>,
    },
    Lifecycle {
        call: NodeCall,
        kill_ns: Option<u64>,
        after: BTreeSet<usize>,
        serving: BTreeSet<NodeId>,
    },
    Act {
        resolved: Arc<faults::Resolved>,
        after: BTreeSet<usize>,
        serving: BTreeSet<NodeId>,
    },
}
impl<I> ReplayGen<I> {
    #[must_use]
    pub fn issued(&self) -> usize {
        self.next
    }
    #[must_use]
    pub fn len(&self) -> usize {
        self.steps.len()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
    fn serve(&self, ctx: &Ctx, serving: &BTreeSet<NodeId>) -> bool {
        serving.iter().all(|n| {
            self.left.contains(n)
                || (n.0 < ctx.topology().nodes()
                    && ctx.node_state(*n) == generators::NodeState::Ready
                    && !self.ending.contains(n))
        })
    }
    fn issue(&mut self, nodes: Vec<NodeId>) {
        self.ending.extend(nodes.iter().copied());
        self.in_flight = nodes;
    }
}
impl<I: serde::de::DeserializeOwned + Clone + Send + Sync + 'static> ReplayGen<I> {
    pub fn new(plan: &Plan) -> Result<ReplayGen<I>, String> {
        let steps = plan
            .steps
            .iter()
            .map(|s| match s {
                Step::Txn { ordinal, worker, intent } => {
                    ciborium::from_reader::<I, _>(intent.as_slice())
                        .map(|intent| Decoded::Txn { ordinal: *ordinal, worker: *worker, intent })
                        .map_err(|e| {
                            format!("drive transaction {ordinal}: not this workload's intent: {e}")
                        })
                }
                Step::Kill { after, serving } => {
                    Ok(Decoded::Kill { after: after.clone(), serving: serving.clone() })
                }
                Step::Lifecycle { call, kill_ns, after, serving } => Ok(Decoded::Lifecycle {
                    call: call.clone(),
                    kill_ns: *kill_ns,
                    after: after.clone(),
                    serving: serving.clone(),
                }),
                Step::Act { resolved, after, serving } => Ok(Decoded::Act {
                    resolved: Arc::new(resolved.clone()),
                    after: after.clone(),
                    serving: serving.clone(),
                }),
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(ReplayGen {
            steps: steps.into(),
            next: 0,
            running: BTreeMap::new(),
            completed: Arc::new(BTreeSet::new()),
            last: BTreeMap::new(),
            rebase: Arc::new(|i: &I, _: Option<&I>| Some(i.clone())),
            ending: BTreeSet::new(),
            in_flight: Vec::new(),
            left: BTreeSet::new(),
        })
    }
    #[must_use]
    pub fn rebased(mut self, rebase: Rebase<I>) -> ReplayGen<I> {
        self.rebase = rebase;
        self
    }
}
impl<I: generators::Payload> Gen for ReplayGen<I> {
    type Call = RunCall<I>;
    fn op(&self, ctx: &Ctx, _rng: &mut Choices) -> Next<Self> {
        let mut me = self.clone();
        loop {
            let Some(step) = me.steps.get(me.next) else {
                return if me.running.is_empty() { Next::Done } else { Next::Pending(me) };
            };
            match step {
                Decoded::Txn { ordinal, worker, intent } => {
                    if !ctx.is_free(*worker) {
                        return Next::Pending(me);
                    }
                    let Some(intent) = (me.rebase)(intent, me.last.get(worker)) else {
                        let ordinal = *ordinal;
                        Arc::make_mut(&mut me.completed).insert(ordinal);
                        me.next += 1;
                        continue;
                    };
                    let (ordinal, worker) = (*ordinal, *worker);
                    me.next += 1;
                    me.running.insert(worker, ordinal);
                    let call = RunCall::txn(intent, Phase::Drive);
                    return Next::Op(Op::call(ctx.time(), worker, call), me);
                }
                Decoded::Kill { after, serving } => {
                    let fw = ctx.fault_worker();
                    if !ctx.is_free(fw)
                        || !after.is_subset(&me.completed)
                        || !me.serve(ctx, serving)
                    {
                        return Next::Pending(me);
                    }
                    me.next += 1;
                    me.issue(vec![NodeId(0)]);
                    let call = RunCall::Kill { node: NodeId(0), why: KillWhy::Replay, delay_ns: 0 };
                    return Next::Op(Op::call(ctx.time(), fw, call), me);
                }
                Decoded::Lifecycle { call, kill_ns, after, serving } => {
                    let fw = ctx.fault_worker();
                    if !ctx.is_free(fw)
                        || !after.is_subset(&me.completed)
                        || !me.serve(ctx, serving)
                    {
                        return Next::Pending(me);
                    }
                    let ends = *call == NodeCall::Shutdown || kill_ns.is_some();
                    let call = RunCall::Lifecycle {
                        node: NodeId(0),
                        call: call.clone(),
                        kill_ns: *kill_ns,
                    };
                    me.next += 1;
                    me.issue(if ends { vec![NodeId(0)] } else { vec![] });
                    return Next::Op(Op::call(ctx.time(), fw, call), me);
                }
                Decoded::Act { resolved, after, serving } => {
                    let fw = ctx.fault_worker();
                    if !ctx.is_free(fw)
                        || !after.is_subset(&me.completed)
                        || !me.serve(ctx, serving)
                    {
                        return Next::Pending(me);
                    }
                    let call = RunCall::Act { resolved: Arc::clone(resolved) };
                    me.next += 1;
                    me.issue(ends(&resolved.act));
                    return Next::Op(Op::call(ctx.time(), fw, call), me);
                }
            }
        }
    }
    fn update(mut self, ctx: &Ctx, event: &Event<RunCall<I>>) -> Option<Self> {
        match event {
            Event::Node { node, change } => match change {
                NodeChange::Died { .. } | NodeChange::Ready => {
                    self.ending.remove(node);
                }
                NodeChange::Left { .. } => {
                    self.ending.remove(node);
                    self.left.insert(*node);
                }
                NodeChange::Launched => {}
            },
            Event::Completed {
                worker,
                outcome,
                body:
                    Body::Call(RunCall::Kill { .. } | RunCall::Lifecycle { .. } | RunCall::Act { .. }),
                ..
            } if *worker == ctx.fault_worker() => {
                let issued = std::mem::take(&mut self.in_flight);
                if *outcome != generators::Outcome::Ok {
                    for n in issued {
                        self.ending.remove(&n);
                    }
                }
            }
            _ => {}
        }
        if let Event::Completed {
            worker,
            outcome,
            body: Body::Call(RunCall::Txn { phase: Phase::Drive, intent, .. }),
            ..
        } = event
            && let Some(o) = self.running.remove(worker)
        {
            Arc::make_mut(&mut self.completed).insert(o);
            if *outcome == generators::Outcome::Ok {
                self.last.insert(*worker, intent.clone());
            } else {
                self.last.remove(worker);
            }
        }
        Some(self)
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Divergence {
    pub transactions: usize,
    pub replayed: usize,
    pub outcomes_differ: usize,
    pub kills: usize,
    pub kills_fired: usize,
    pub anchored_kills: usize,
    pub faults: usize,
    pub matches: Option<Matches>,
    pub power_losses: usize,
    pub power_exact: usize,
    pub power_replanned: usize,
    pub damage: usize,
    pub damage_matches: Option<Matches>,
    pub incarnations: (u64, u64),
    #[serde(default)]
    pub acts: usize,
    #[serde(default)]
    pub acts_done: usize,
}
impl Divergence {
    #[must_use]
    pub fn not_carried_out(&self) -> Option<String> {
        let mut why = Vec::new();
        if self.kills_fired < self.kills {
            why.push(format!("{} of {} kills fired", self.kills_fired, self.kills));
        }
        let made = self.power_exact + self.power_replanned;
        if made < self.power_losses {
            why.push(format!("{made} of {} power losses made", self.power_losses));
        }
        match &self.matches {
            Some(m) if m.unmatched > 0 => {
                why.push(format!("{} of {} disk faults never met", m.unmatched, self.faults));
            }
            None if self.faults > 0 => {
                why.push(format!("{} disk faults unreported", self.faults));
            }
            _ => {}
        }
        match &self.damage_matches {
            Some(m) if m.unmatched > 0 => {
                why.push(format!("{} of {} damage never done", m.unmatched, self.damage));
            }
            None if self.damage > 0 => {
                why.push(format!("{} damage unreported", self.damage));
            }
            _ => {}
        }
        if self.acts_done < self.acts {
            why.push(format!("{} of {} acts run", self.acts_done, self.acts));
        }
        (!why.is_empty()).then(|| why.join("; "))
    }
}
#[derive(Debug, Clone)]
pub struct Attempt {
    pub run: RunSummary,
    pub reproduced: bool,
    pub harness_error: Option<String>,
    pub binary: Option<String>,
    pub divergence: Option<Divergence>,
}
impl Attempt {
    #[must_use]
    pub fn trial(&self) -> crate::rate::Trial {
        match (&self.harness_error, self.reproduced) {
            (Some(e), _) => crate::rate::Trial::HarnessError(e.clone()),
            (None, true) => crate::rate::Trial::Failed,
            (None, false) => crate::rate::Trial::Missed,
        }
    }
}
#[must_use]
pub fn harness_error(run: &RunSummary, recording: &crate::checker::Report) -> Option<String> {
    let r = match (&run.error, &run.result) {
        (Some(e), _) => return Some(e.clone()),
        (None, None) => return Some("the replay left no result".to_string()),
        (None, Some(r)) => r,
    };
    if let Some(f) = r.fingerprint.as_ref().filter(|f| f.unjudged()) {
        return Some(format!(
            "the replay's verdict is Tahqiq's own failure {f}: it was not judged"
        ));
    }
    let own: Vec<&Fingerprint> = recording.failures.iter().map(|f| &f.fingerprint).collect();
    r.failures.iter().find(|f| f.fingerprint.unjudged() && !own.contains(&&f.fingerprint)).map(
        |f| {
            format!(
                "the replay carries Tahqiq's own failure {} ({}), which the recording does not: \
                 part of it was not judged",
                f.fingerprint, f.detail
            )
        },
    )
}
fn launched(entries: &[Entry]) -> (BTreeSet<String>, Option<String>) {
    let all: Vec<String> = entries
        .iter()
        .filter_map(|e| match &e.event {
            HEvent::Launch { binary, .. } => Some(binary.0.clone()),
            _ => None,
        })
        .collect();
    let last = all.last().cloned();
    (all.into_iter().collect(), last)
}
#[must_use]
pub fn judge(
    recording: &crate::checker::Report,
    builds: &BTreeSet<String>,
    plan: &Plan,
    run: RunSummary,
    entries: Result<&[Entry], &str>,
) -> Attempt {
    let (divergence, binary, history_error) = match &entries {
        Ok(e) => {
            let (all, last) = launched(e);
            let foreign: Vec<&String> = all.iter().filter(|b| !builds.contains(*b)).collect();
            let error = (!foreign.is_empty()).then(|| {
                format!(
                    "the replay launched {}, a build neither the recording nor this reproduction \
                     launches: the build changed",
                    foreign.iter().map(|b| b.as_str()).collect::<Vec<_>>().join(", ")
                )
            });
            (Some(diverge(plan, e)), last, error)
        }
        Err(e) => (None, None, Some(format!("the replay's history cannot be read: {e}"))),
    };
    let harness_error = harness_error(&run, recording).or(history_error);
    let reproduced = harness_error.is_none()
        && run.result.as_ref().is_some_and(|r| {
            matches(
                recording.validity,
                recording.fingerprint.as_ref(),
                r.validity,
                r.fingerprint.as_ref(),
            )
        });
    Attempt { run, reproduced, harness_error, binary, divergence }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub damage: bool,
    pub across_builds: bool,
}
impl Default for Options {
    fn default() -> Options {
        Options { damage: true, across_builds: false }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "attribution")]
pub enum Attribution {
    Confirmed { replays: u32 },
    Persists { replays: u32, fingerprint: Fingerprint },
    Undecided { replays: u32 },
    Stopped { replays: u32, why: String },
}
#[derive(Debug, Clone)]
pub struct Reproduction {
    pub dir: PathBuf,
    pub attempts: Vec<Attempt>,
    pub attribution: Option<Attribution>,
    pub stopped: Option<crate::rate::Stop>,
    pub failure: crate::failure::FailureFile,
    pub problems: Vec<String>,
}
pub fn check_image(dir: &Path, parent: &crate::manifest::Parent) -> Result<(), String> {
    let Some(want) = &parent.image else { return Ok(()) };
    let image = dir.join(crate::fanout::IMAGE);
    let got = crate::fanout::image_hash(&image).map_err(|e| format!("{}: {e}", image.display()))?;
    if &got != want {
        return Err(format!(
            "{}: not the image the child recovered from (hash {got}, recorded {want})",
            image.display()
        ));
    }
    Ok(())
}
struct Replayer {
    report: crate::checker::Report,
    child: Option<crate::runner::Child>,
    cfg: RunConfig,
    seed: u64,
    rt: tokio::runtime::Runtime,
    launcher: Launcher,
}
impl Replayer {
    fn attempt(&self, plan: &Plan, runs: &Path, builds: &BTreeSet<String>) -> Attempt {
        let given = match &self.child {
            Some(c) => Drive::Child(Box::new(c.clone())),
            None => Drive::Given { plan: Box::new(plan.clone()) },
        };
        let run = self.rt.block_on(one(&self.cfg, self.seed, runs, &self.launcher, given));
        let entries =
            run.dir.as_ref().ok_or_else(|| "the replay left no directory".to_string()).and_then(
                |d| {
                    history::file::read_path(d.join("history.wh"))
                        .map(|h| h.entries)
                        .map_err(|e| e.to_string())
                },
            );
        judge(&self.report, builds, plan, run, entries.as_deref().map_err(String::as_str))
    }
}
pub(crate) fn unverified_crash(entries: &[Entry]) -> Option<&'static str> {
    entries.iter().find_map(|e| match &e.event {
        HEvent::PowerLoss { fs, .. } => fs.usable().err(),
        _ => None,
    })
}
pub const ANCHORED_AT_A_RELEASE: &str = "recorded at a release, which is no longer a fault point \
     (the disk decides a store's release at its close and never asks its policy about the \
     kernel's release): replaying it would run a different history; record the run again";
fn anchored_at_a_release(entries: &[Entry]) -> Option<&'static str> {
    let at_release = |k: &types::FaultKey| k.op == types::FsOpKind::Release;
    entries
        .iter()
        .any(|e| match &e.event {
            HEvent::Fault { key, .. } => at_release(key),
            HEvent::Kill { anchor, .. } | HEvent::Damage { anchor, .. } => {
                anchor.as_ref().is_some_and(at_release)
            }
            _ => false,
        })
        .then_some(ANCHORED_AT_A_RELEASE)
}
struct Prepared {
    replayer: Replayer,
    recorded: Plan,
    served_corrupt: bool,
    recording_builds: BTreeSet<String>,
    recording_binary: Option<String>,
    binary: String,
}
impl Prepared {
    fn new(dir: &Path) -> Result<Prepared, String> {
        if crate::shrink::is_shrunk(dir) {
            return Err(format!(
                "{}: a shrunk history (`{}`), not a run to replay: reproduce the run it was \
                 shrunk from",
                dir.display(),
                crate::shrink::SHRUNK
            ));
        }
        let entries =
            history::file::read_path(dir.join("history.wh")).map_err(|e| e.to_string())?.entries;
        unverified_crash(&entries).map_or(Ok(()), |e| Err(format!("{}: {e}", dir.display())))?;
        anchored_at_a_release(&entries)
            .map_or(Ok(()), |e| Err(format!("{}: {e}", dir.display())))?;
        let (report, manifest) = check_dir(dir)?;
        let recorded = Plan::from_history(&entries);
        let served_corrupt =
            report.fingerprint.as_ref().is_some_and(|f| f.class == check::damage::SERVED_CORRUPT);
        let recording_binary = entries.iter().find_map(|e| match &e.event {
            HEvent::Launch { binary, .. } => Some(binary.0.clone()),
            _ => None,
        });
        let (recording_builds, _) = launched(&entries);
        if let Some(parent) = &manifest.parent {
            check_image(dir, parent)?;
        }
        let child = manifest.parent.clone().map(|parent| {
            let prefix: Vec<history::Entry> =
                entries.iter().take_while(|e| e.index <= parent.crash).cloned().collect();
            let plan = Plan::from_history(&entries[prefix.len()..]);
            let drove = plan.steps.iter().any(|s| matches!(s, Step::Txn { .. }));
            let own = plan.recorded.clone();
            let empty = own.faults.is_empty() && own.damage.is_empty();
            crate::runner::Child {
                prefix,
                image: dir.join(crate::fanout::IMAGE),
                parent,
                sweep: (!empty || drove).then(|| crate::runner::Sweep::Recorded(Box::new(own))),
                own: drove.then(|| crate::runner::Own::Recorded(Box::new(plan))),
            }
        });
        let cfg = {
            let mut cfg = manifest.replay_config()?;
            if manifest.parent.is_some() && cfg.spec.contract.is_none() {
                cfg.spec.contract.clone_from(&manifest.contract);
            }
            cfg
        };
        let binary = crate::runner::target_binary(&cfg.spec).0;
        let replayer = Replayer {
            report,
            child,
            cfg,
            seed: manifest.seed()?,
            rt: tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?,
            launcher: Launcher::new(),
        };
        Ok(Prepared {
            replayer,
            recorded,
            served_corrupt,
            recording_builds,
            recording_binary,
            binary,
        })
    }
    fn builds(&self, options: Options) -> Result<BTreeSet<String>, String> {
        builds(&self.recording_builds, &self.binary, options.across_builds)
    }
    fn plan(&self, options: Options) -> Plan {
        if options.damage { self.recorded.clone() } else { self.recorded.without_damage() }
    }
    fn stamp(&self, f: &mut crate::failure::FailureFile, k: u32, options: Options) {
        f.reproduction = Some(k);
        f.without_damage = !options.damage;
        f.recording_binary.clone_from(&self.recording_binary);
        f.binary = Some(self.binary.clone());
        f.across_builds = options.across_builds;
    }
    #[allow(clippy::too_many_arguments)]
    fn attribution(
        &self,
        dir: &Path,
        rdir: &Path,
        options: Options,
        builds: &BTreeSet<String>,
        replays: u32,
        mut stop: impl FnMut() -> bool,
        problems: &mut Vec<String>,
    ) -> Option<crate::failure::AttributionRecord> {
        if !(self.served_corrupt && options.damage) {
            return None;
        }
        let bare = self.recorded.without_damage();
        let mut made: Vec<Attempt> = Vec::new();
        let mut why = None;
        for n in 0..replays {
            if stop() {
                why = Some(format!("the wall-clock cap, before replay {n} without the damage"));
                break;
            }
            let a = self.replayer.attempt(
                &bare,
                &rdir.join("without-damage").join(n.to_string()),
                builds,
            );
            let end = a.harness_error.is_some() || wrong_answer(&a).is_some();
            made.push(a);
            if end {
                break;
            }
        }
        let attribution = attribute(&made, why);
        let replays = crate::failure::replays(dir, &made, |_| "without-damage");
        match serde_json::to_string_pretty(&attribution) {
            Ok(json) => {
                if let Err(e) = write_atomic(&rdir.join("attribution.json"), json.as_bytes()) {
                    problems.push(e);
                }
            }
            Err(e) => problems.push(format!("attribution.json: {e}")),
        }
        Some(crate::failure::AttributionRecord { attribution, replays })
    }
}
fn builds(
    recording: &BTreeSet<String>,
    now: &str,
    across_builds: bool,
) -> Result<BTreeSet<String>, String> {
    if recording.contains(now) {
        return Ok(recording.clone());
    }
    if !across_builds {
        return Err(format!(
            "the target's build is {now}, the recording launched {}: a reproduction on another \
             build is asked for with --across-builds",
            if recording.is_empty() {
                "none recorded".to_string()
            } else {
                recording.iter().map(String::as_str).collect::<Vec<_>>().join(", ")
            }
        ));
    }
    let mut all = recording.clone();
    all.insert(now.to_string());
    Ok(all)
}
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}
pub fn begin(dir: &Path) -> Result<(u32, PathBuf), String> {
    let base = dir.join("reproduce");
    std::fs::create_dir_all(&base).map_err(|e| format!("{}: {e}", base.display()))?;
    for k in 0u32.. {
        let at = base.join(k.to_string());
        match std::fs::create_dir(&at) {
            Ok(()) => return Ok((k, at)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", at.display())),
        }
    }
    Err(format!("{}: no reproduction number left", base.display()))
}
pub fn spent(dir: &Path, binary: &str) -> Result<crate::rate::Budget, String> {
    let base = dir.join("reproduce");
    let entries = match std::fs::read_dir(&base) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(crate::rate::Budget::default());
        }
        Err(e) => return Err(format!("{}: {e}", base.display())),
    };
    let mut budget = crate::rate::Budget::default();
    for e in entries {
        let e = e.map_err(|e| format!("{}: {e}", base.display()))?;
        let numbered = e.file_name().to_str().is_some_and(|n| n.parse::<u32>().is_ok());
        if !numbered || !e.path().join(crate::failure::FILE).exists() {
            continue;
        }
        let f = crate::failure::FailureFile::read(&e.path())?;
        if f.is_rate() && f.batch.is_some() && f.binary.as_deref() == Some(binary) {
            budget.spent += 1;
        }
    }
    Ok(budget)
}
pub fn charge(dir: &Path, binary: &str) -> Result<u32, String> {
    let mut budget = spent(dir, binary)?;
    budget.charge().ok_or_else(|| {
        format!(
            "the recording's discovery budget on {binary} is spent: {} batches made ({}), so a \
             fluke re-run until accepted is accepted at most {:.1} % of the time; the outcomes \
             recorded stand",
            crate::rate::BATCHES,
            dir.join("reproduce").display(),
            100.0 * crate::rate::composed(FLUKE_ACCEPTS, crate::rate::BATCHES),
        )
    })
}
pub fn reproduce(
    dir: &Path,
    attempts: u32,
    options: Options,
    mut each: impl FnMut(u32, &Attempt),
) -> Result<Reproduction, String> {
    if attempts == 0 {
        return Err("no attempts asked for: a count of none says nothing".to_string());
    }
    let p = Prepared::new(dir)?;
    let builds = p.builds(options)?;
    let (k, rdir) = begin(dir)?;
    let _ = p.replayer.launcher.shutdown_on_signals();
    let _guard = p.replayer.launcher.guard();
    let fingerprint = p.replayer.report.fingerprint.clone();
    let record = |made: &[Attempt], stopped: Option<&crate::rate::Stop>, finished| {
        let mut f = crate::failure::FailureFile::counted(
            dir,
            fingerprint.as_ref(),
            made,
            stopped,
            finished,
        );
        p.stamp(&mut f, k, options);
        f
    };
    record(&[], None, false).write(&rdir)?;
    let plan = p.plan(options);
    let mut out = Vec::new();
    let mut stopped = None;
    let mut problems = Vec::new();
    for n in 0..attempts {
        let a = p.replayer.attempt(&plan, &rdir.join(n.to_string()), &builds);
        each(n, &a);
        let error = a.harness_error.clone();
        out.push(a);
        if let Some(error) = error {
            stopped = Some(crate::rate::Stop::HarnessError { replay: n, error });
            break;
        }
        if let Err(e) = record(&out, None, false).write(&rdir) {
            problems.push(e);
        }
    }
    let attribution = if stopped.is_none() {
        p.attribution(dir, &rdir, options, &builds, attempts, || false, &mut problems)
    } else {
        None
    };
    let mut failure = record(&out, stopped.as_ref(), true);
    failure.attribution.clone_from(&attribution);
    if let Err(e) = failure.write(&rdir) {
        problems.push(e);
    }
    Ok(Reproduction {
        dir: rdir,
        attempts: out,
        attribution: attribution.map(|a| a.attribution),
        stopped,
        failure,
        problems,
    })
}
#[derive(Debug, Clone)]
pub struct RateReproduction {
    pub dir: PathBuf,
    pub outcome: crate::rate::Outcome,
    pub attempts: Vec<Attempt>,
    pub attribution: Option<Attribution>,
    pub failure: crate::failure::FailureFile,
    pub established: bool,
    pub problems: Vec<String>,
}
pub fn reproduce_until_rate(
    dir: &Path,
    options: Options,
    limit: Option<std::time::Duration>,
    mut each: impl FnMut(u32, &Attempt),
) -> Result<RateReproduction, String> {
    if !options.damage {
        return Err("a rate is the recorded plan's: replaying without the damage takes \
                    --attempts"
            .to_string());
    }
    let p = Prepared::new(dir)?;
    let fingerprint = reproducible(&p.replayer.report)?;
    let builds = p.builds(options)?;
    let batch = charge(dir, &p.binary)?;
    let (k, rdir) = begin(dir)?;
    let _ = p.replayer.launcher.shutdown_on_signals();
    let _guard = p.replayer.launcher.guard();
    let stamp = |mut f: crate::failure::FailureFile, charged: bool| {
        p.stamp(&mut f, k, options);
        if charged {
            f.batch = Some(batch);
            f.budget = Some(crate::rate::BATCHES);
        }
        f
    };
    stamp(
        crate::failure::FailureFile::running(dir, &fingerprint, &crate::rate::Scheme::new(), &[]),
        true,
    )
    .write(&rdir)?;
    let plan = p.plan(options);
    let started = std::time::Instant::now();
    let past = || limit.is_some_and(|l| started.elapsed() >= l);
    let mut out: Vec<Attempt> = Vec::new();
    let mut shadow = crate::rate::Scheme::new();
    let mut problems = Vec::new();
    let outcome = crate::rate::drive(
        |n| {
            let a = p.replayer.attempt(&plan, &rdir.join(n.to_string()), &builds);
            each(n, &a);
            let trial = a.trial();
            out.push(a);
            if let Err(e) =
                crate::prune::under(&rdir.join(n.to_string()), "a rate's replay, counted")
            {
                problems.push(e);
            }
            if !matches!(trial, crate::rate::Trial::HarnessError(_)) {
                shadow.record(trial == crate::rate::Trial::Failed);
                let running =
                    crate::failure::FailureFile::running(dir, &fingerprint, &shadow, &out);
                if let Err(e) = stamp(running, true).write(&rdir) {
                    problems.push(e);
                }
            }
            trial
        },
        past,
    );
    let mut failure = crate::failure::FailureFile::new(dir, &fingerprint, &outcome, &out);
    let charged = !out.is_empty();
    failure = stamp(failure, charged);
    let made = u32::try_from(out.len()).unwrap_or(u32::MAX);
    let attribution = match outcome {
        crate::rate::Outcome::Stopped { .. } => None,
        _ => p.attribution(dir, &rdir, options, &builds, made, past, &mut problems),
    };
    failure.attribution.clone_from(&attribution);
    if let Err(e) = failure.write(&rdir) {
        problems.push(e);
    }
    let established = failure.establish(dir).unwrap_or_else(|e| {
        problems.push(e);
        false
    });
    Ok(RateReproduction {
        dir: rdir,
        outcome,
        attempts: out,
        attribution: attribution.map(|a| a.attribution),
        failure,
        established,
        problems,
    })
}
const FLUKE_ACCEPTS: f64 = 0.005_88;
pub fn reproducible(report: &crate::checker::Report) -> Result<Fingerprint, String> {
    reproducible_verdict(report.validity, report.fingerprint.as_ref())
}
pub fn reproducible_verdict(
    validity: Validity,
    fingerprint: Option<&Fingerprint>,
) -> Result<Fingerprint, String> {
    match (&validity, fingerprint) {
        (Validity::Invalid, Some(f)) if f.family != types::ClassFamily::Harness => Ok(f.clone()),
        (Validity::Invalid, Some(f)) => Err(format!(
            "the recording failed with {f}, Tahqiq's own failure: there is no failure of the \
             target to reproduce"
        )),
        (Validity::Invalid, None) => {
            Err("the recording failed with no fingerprint: there is no failure to match"
                .to_string())
        }
        (v, _) => Err(format!("the recording is {v:?}: there is no failure to reproduce")),
    }
}
fn wrong_answer(a: &Attempt) -> Option<Fingerprint> {
    use types::ClassFamily::{Cycle, Direct, Linearizability, Survival, Value};
    if a.harness_error.is_some() {
        return None;
    }
    let r = a.run.result.as_ref()?;
    let f = r.fingerprint.as_ref()?;
    (r.validity == Validity::Invalid
        && matches!(f.family, Value | Survival | Cycle | Direct | Linearizability))
    .then(|| f.clone())
}
fn attribute(made: &[Attempt], stopped: Option<String>) -> Attribution {
    let replays = u32::try_from(made.len()).unwrap_or(u32::MAX);
    for a in made {
        if let Some(e) = &a.harness_error {
            return Attribution::Stopped { replays, why: format!("a harness error: {e}") };
        }
        if let Some(fingerprint) = wrong_answer(a) {
            return Attribution::Persists { replays, fingerprint };
        }
    }
    if let Some(why) = stopped {
        return Attribution::Stopped { replays, why };
    }
    let passed = |a: &Attempt| a.run.result.as_ref().is_some_and(|r| r.validity == Validity::Valid);
    if !made.is_empty() && made.iter().all(passed) {
        Attribution::Confirmed { replays }
    } else {
        Attribution::Undecided { replays }
    }
}
#[must_use]
pub fn matches(
    want: Validity,
    want_fp: Option<&Fingerprint>,
    got: Validity,
    got_fp: Option<&Fingerprint>,
) -> bool {
    match (want, want_fp, got_fp) {
        (Validity::Valid, _, _) => got == Validity::Valid,
        (_, Some(a), Some(b)) => got == want && a.same_failure(b),
        _ => false,
    }
}
#[must_use]
pub fn diverge(plan: &Plan, entries: &[Entry]) -> Divergence {
    let replay = Plan::from_history(entries);
    let replayed = replay.outcomes.len().min(plan.outcomes.len());
    let outcomes_differ = (0..replayed).filter(|&i| plan.outcomes[i] != replay.outcomes[i]).count();
    let kills_fired = entries
        .iter()
        .filter(|e| {
            matches!(
                & e.event, HEvent::FaultOp { op, .. } if op.step == FaultStep::Invoke &&
                op.detail.decode::< KillDetail > ().is_ok_and(| d | d.why ==
                KillWhy::Replay)
            )
        })
        .count();
    let matches = entries.iter().rev().find_map(|e| match &e.event {
        HEvent::Note { kind, detail, .. } if kind == FAULT_MATCHES => {
            detail.decode::<Matches>().ok()
        }
        _ => None,
    });
    let damage_matches = entries.iter().rev().find_map(|e| match &e.event {
        HEvent::Note { kind, detail, .. } if kind == DAMAGE_MATCHES => {
            detail.decode::<Matches>().ok()
        }
        _ => None,
    });
    let planned: Vec<disk::model::Planning> = entries
        .iter()
        .filter_map(|e| match &e.event {
            HEvent::PowerLoss { image, .. } => image.decode::<CrashRecord>().ok()?.planning,
            _ => None,
        })
        .collect();
    Divergence {
        transactions: plan.outcomes.len(),
        replayed,
        outcomes_differ,
        kills: plan.kills(),
        kills_fired,
        anchored_kills: plan.anchored_kills,
        faults: plan.faults(),
        matches,
        power_losses: plan.recorded.crashes.len(),
        power_exact: planned.iter().filter(|p| **p == disk::model::Planning::Exact).count(),
        power_replanned: planned.iter().filter(|p| p.replanned()).count(),
        damage: plan.recorded.damage.len(),
        damage_matches,
        incarnations: (plan.incarnations, replay.incarnations),
        acts: plan.acts(),
        acts_done: replay.acts(),
    }
}
pub(crate) struct Bench {
    p: Prepared,
    builds: BTreeSet<String>,
    entries: Vec<Entry>,
    manifest: crate::manifest::Manifest,
}
impl Bench {
    pub(crate) fn new(dir: &Path) -> Result<Bench, String> {
        Bench::open(dir, false)
    }
    pub(crate) fn open(dir: &Path, across_builds: bool) -> Result<Bench, String> {
        Bench::open_with(dir, across_builds, false)
    }
    pub(crate) fn as_recorded(dir: &Path, across_builds: bool) -> Result<Bench, String> {
        Bench::open_with(dir, across_builds, true)
    }
    fn open_with(dir: &Path, across_builds: bool, children: bool) -> Result<Bench, String> {
        let p = Prepared::new(dir)?;
        if p.replayer.child.is_some() && !children {
            return Err(format!(
                "{}: a fan-out or enumeration child, which replays as a child (its parent's \
                 prefix and image): look for causes in the run it branched from",
                dir.display()
            ));
        }
        reproducible(&p.replayer.report)?;
        let builds = p.builds(Options { across_builds, ..Options::default() })?;
        let entries =
            history::file::read_path(dir.join("history.wh")).map_err(|e| e.to_string())?.entries;
        let manifest = crate::manifest::Manifest::read(dir)?;
        Ok(Bench { p, builds, entries, manifest })
    }
    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }
    pub(crate) fn manifest(&self) -> &crate::manifest::Manifest {
        &self.manifest
    }
    pub(crate) fn report(&self) -> &crate::checker::Report {
        &self.p.replayer.report
    }
    pub(crate) fn config(&self) -> &RunConfig {
        &self.p.replayer.cfg
    }
    pub(crate) fn binary(&self) -> &str {
        &self.p.binary
    }
    pub(crate) fn guard(&self) -> proc::ShutdownGuard {
        let _ = self.p.replayer.launcher.shutdown_on_signals();
        self.p.replayer.launcher.guard()
    }
    pub(crate) fn replay(&self, plan: &Plan, runs: &Path) -> Attempt {
        self.p.replayer.attempt(plan, runs, &self.builds)
    }
    pub(crate) fn cut(
        &self,
        point: crate::cut::Point,
        dir: &Path,
    ) -> Result<crate::cut::Cut, String> {
        let s = &self.p.replayer.cfg.schedule;
        let mut c = crate::cut::cut(&self.entries, point, s.drive, s.drive_txns)?;
        c.record.recording = dir.display().to_string();
        c.record.draw.clone_from(&self.manifest.swarm);
        Ok(c)
    }
    pub(crate) fn regenerate(
        &self,
        regen: crate::runlevel::regen::Regenerate,
        runs: &Path,
    ) -> Attempt {
        let r = &self.p.replayer;
        let mut cfg = r.cfg.clone();
        cfg.regenerate = Some(regen);
        let run = r.rt.block_on(one(&cfg, r.seed, runs, &r.launcher, Drive::Workload));
        let entries = run
            .dir
            .as_ref()
            .ok_or_else(|| "the regenerated run left no directory".to_string())
            .and_then(|d| {
                history::file::read_path(d.join("history.wh"))
                    .map(|h| h.entries)
                    .map_err(|e| e.to_string())
            });
        let plan = entries.as_deref().map(Plan::from_history).unwrap_or_default();
        judge(&r.report, &self.builds, &plan, run, entries.as_deref().map_err(String::as_str))
    }
    pub(crate) fn cut_run(&self, c: crate::cut::Cut, runs: &Path) -> Attempt {
        let r = &self.p.replayer;
        let plan = c.plan.clone();
        let run = r.rt.block_on(one(&r.cfg, r.seed, runs, &r.launcher, Drive::Cut(Box::new(c))));
        let entries =
            run.dir.as_ref().ok_or_else(|| "the cut run left no directory".to_string()).and_then(
                |d| {
                    history::file::read_path(d.join("history.wh"))
                        .map(|h| h.entries)
                        .map_err(|e| e.to_string())
                },
            );
        judge(&r.report, &self.builds, &plan, run, entries.as_deref().map_err(String::as_str))
    }
}
