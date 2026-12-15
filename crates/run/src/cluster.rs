use crate::cluster_composer::ClusterComposer;
use crate::composer::{RunCall, TxnResult, lift};
use crate::config::{ClusterFaults, RunConfig};
use crate::manifest::{Manifest, json_to_toml, seed_name};
use crate::runner::{Drive, Ran, Recorder, Stop, encode, kill_record, nanos, outcome};
use crate::session::{PoolSession, Record, WireLog, cut};
use clockpage::{Mapped, Params, true_now};
use faults::act::{Act, Actuator, ClockState, FaultCall, InForce, NotRun, Resolved, carry_out};
use faults::anchor::{self, Seen, Watch};
use faults::members::Members;
use faults::partition::Partition;
use faults::phase::{Admit, Balance, Change, Phases};
use faults::schedule::{Package, PackageGen};
use generators::interp::{Completion as Done, Poll};
use generators::{
    Body, BoxGen, CallId, Cause, Deadline, Gen, GenExt, Input, Interpreter, NodeChange, Received,
    Topology, any, on_ready, time_limit,
};
use history::{
    BinaryId, Bytes, Completion, DecisionValue, Event, FaultKind, FaultOp, FaultStep, KillCause,
    Observed, Outcome, Payload, StreamName, Writer,
};
use net::{Endpoint, Netem};
use proc::{Killer, Launcher, Status};
use random::{Choices, Stream};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use target::cluster::{Cluster, Server, Storages};
use target::storage::{Directory, Storage};
use target::{ClockMode, Ending, EventKind, LaunchPlan};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use types::{ClientId, Contract, Incarnation, NodeId, Phase, Scope, TxnId, WorkerId};
use wire::{Capabilities, Hello};
use workloads::{Execution, Workload};
const PROBE: Duration = Duration::from_secs(30);
use crate::replay::REPLAYED_ACT;
struct Job<I> {
    call: CallId,
    txn: TxnId,
    intent: I,
    deadline: Option<Instant>,
    cancel: oneshot::Receiver<()>,
    record: Record,
}
struct Report<V> {
    call: CallId,
    exec: Execution<V>,
}
struct Call<I> {
    invoke: u64,
    worker: WorkerId,
    value: RunCall<I>,
    abandoned: bool,
    record: Record,
}
type Launched = (NodeId, Result<Option<Server>, String>);
enum Power {
    Drawn(Choices, Stream),
    Recorded(BTreeMap<(NodeId, Incarnation), (u64, disk::model::CrashRecord)>),
}
type Replaced = (NodeId, Result<(NodeId, Server), String>);
struct Real<'a> {
    cluster: &'a Cluster,
    servers: &'a BTreeMap<NodeId, Server>,
    pages: &'a BTreeMap<NodeId, Mapped>,
    causes: &'a mut BTreeMap<(NodeId, Incarnation), KillCause>,
    cause: KillCause,
    powered_off: &'a mut BTreeSet<(NodeId, Incarnation)>,
    disks: bool,
    retiring: &'a mut BTreeSet<NodeId>,
}
impl Real<'_> {
    fn server(&self, node: NodeId) -> Result<&Server, String> {
        self.servers.get(&node).ok_or_else(|| format!("node {node} has no server running"))
    }
}
impl Actuator for Real<'_> {
    fn partition(&mut self, p: &Partition) -> Result<(), String> {
        let mut lab = self.cluster.lab();
        lab.partition(&p.grudge, p.cut).map_err(|e| e.to_string())?;
        lab.probe_open(PROBE).map_err(|e| e.to_string())
    }
    fn heal_partition(&mut self) -> Result<(), String> {
        let mut lab = self.cluster.lab();
        lab.heal_partition().map_err(|e| e.to_string())?;
        lab.probe_open(PROBE).map_err(|e| e.to_string())
    }
    fn pause(&mut self, node: NodeId) -> Result<(), String> {
        self.server(node)?.pause().map_err(|e| e.to_string())
    }
    fn resume(&mut self, node: NodeId) -> Result<(), String> {
        self.server(node)?.resume().map_err(|e| e.to_string())
    }
    fn packet(&mut self, node: NodeId, spec: &Netem) -> Result<(), String> {
        self.cluster.lab().set_netem(Endpoint::Node(node), spec).map_err(|e| e.to_string())
    }
    fn clear_packet(&mut self, node: NodeId) -> Result<(), String> {
        self.cluster.lab().clear_netem(Endpoint::Node(node)).map_err(|e| e.to_string())
    }
    fn kill(&mut self, node: NodeId) -> Result<(), String> {
        let s = self.server(node)?.clone();
        self.causes.insert((node, s.incarnation()), self.cause.clone());
        s.kill_switch().kill(Killer::Harness).map_err(|e| e.to_string())
    }
    fn retire(&mut self, node: NodeId) -> Result<(), String> {
        self.retiring.insert(node);
        self.kill(node)
    }
    fn power_loss(&mut self, node: NodeId) -> Result<(), String> {
        if !self.disks {
            return Err(format!("node {node} has no disk to lose its power"));
        }
        let s = self.server(node)?.clone();
        self.powered_off.insert((node, s.incarnation()));
        self.causes.insert((node, s.incarnation()), self.cause.clone());
        s.kill_switch().kill(Killer::Harness).map_err(|e| e.to_string())
    }
    fn clock(&mut self, node: NodeId, from: ClockState, to: ClockState) -> Result<(), String> {
        let page = self.pages.get(&node).ok_or_else(|| format!("node {node} has no clock page"))?;
        let p = page.page();
        let new = if to.is_true() {
            let [r, m, b] = true_now();
            let id = Params::identity(r, m, b);
            p.write(&id);
            id
        } else {
            p.change(true_now, to.offset_ns.saturating_sub(from.offset_ns), to.rate_ppb)
        };
        let got = p.read();
        if got != new {
            return Err(format!("node {node}'s clock page reads back {got:?}, not {new:?}"));
        }
        Ok(())
    }
}
fn clock_preload(cfg: &RunConfig) -> Option<PathBuf> {
    if let Some(p) = &cfg.clock_preload {
        return Some(p.clone());
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [dir.join("libtahqiq_clock.so"), dir.parent()?.join("libtahqiq_clock.so")]
        .into_iter()
        .find(|p| p.exists())
}
fn fault_gen<I: generators::Payload>(
    f: &ClusterFaults,
    root: &Stream,
    healing: &[String],
) -> Option<BoxGen<RunCall<I>>> {
    let mut packages: Vec<Arc<dyn Package>> = Vec::new();
    if let Some(p) = &f.partition {
        packages.push(Arc::new(p.clone()));
    }
    if let Some(p) = &f.pause {
        packages.push(Arc::new(p.clone()));
    }
    if let Some(p) = &f.packet {
        packages.push(Arc::new(p.clone()));
    }
    if let Some(p) = &f.kill {
        packages.push(Arc::new(p.clone()));
    }
    if let Some(p) = &f.power {
        packages.push(Arc::new(p.clone()));
    }
    if let Some(p) = &f.membership {
        packages.push(Arc::new(p.clone()));
    }
    if let Some(p) = &f.clock {
        packages.push(Arc::new(p.clone()));
    }
    let mut gens = packages.into_iter().map(|p| {
        let rng = Choices::live(root.fork(&format!("faults/{}", p.name())));
        let heals = healing.iter().any(|h| h == p.name());
        let g = PackageGen::new(p, f.timing, rng);
        if heals { g.healing().boxed() } else { g.boxed() }
    });
    let first = gens.next()?;
    let all = gens.fold(first, |a, b| any(a, b).boxed());
    Some(FaultsAs::<I> { g: all, _i: std::marker::PhantomData }.boxed())
}
fn cut_drive<W: Workload + Clone>(
    w: &W,
    c: &crate::cut::Cut,
    cfg: &RunConfig,
    faults_cfg: &ClusterFaults,
    clients: u32,
    fresh: &Stream,
) -> Result<BoxGen<RunCall<W::Intent>>, String> {
    let wr = w.clone();
    let rebase: crate::replay::Rebase<W::Intent> =
        Arc::new(move |i: &W::Intent, last: Option<&W::Intent>| wr.replayed(i, last));
    let prefix = crate::replay::ReplayGen::<W::Intent>::new(&c.plan)?.rebased(rebase);
    let suffix = if c.record.has_suffix() {
        let made = c
            .made
            .iter()
            .map(|b| {
                ciborium::from_reader::<W::Intent, _>(b.as_slice())
                    .map_err(|e| format!("a kept intent is not this workload's: {e}"))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let resumed = w.resumed(clients, &made).ok_or_else(|| {
            format!(
                "{} cannot carry its generator's state across a cut (or the kept intents are \
                 not a sequence its generator draws): a cut of it is not served",
                W::NAME
            )
        })?;
        let workload: BoxGen<RunCall<W::Intent>> = match faults_cfg.aim {
            Some(a) => crate::aim::aimed(a, lift(on_ready(resumed))).boxed(),
            None => lift(on_ready(resumed)).boxed(),
        };
        let rem = c.record.remaining_ns.min(cfg.schedule.drive);
        let workload = match c.record.remaining_txns {
            Some(n) => time_limit(rem, generators::limit(n, workload)).boxed(),
            None => time_limit(rem, workload).boxed(),
        };
        Some(match fault_gen(faults_cfg, fresh, &c.record.in_force) {
            Some(f) => generators::lead(workload, f).boxed(),
            None => workload,
        })
    } else {
        None
    };
    Ok(crate::cut::CutGen::new(prefix, c.marker, suffix).boxed())
}
struct FaultsAs<I> {
    g: BoxGen<FaultCall>,
    _i: std::marker::PhantomData<fn() -> I>,
}
impl<I> Clone for FaultsAs<I> {
    fn clone(&self) -> Self {
        FaultsAs { g: self.g.clone(), _i: std::marker::PhantomData }
    }
}
impl<I> std::fmt::Debug for FaultsAs<I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FaultsAs")
    }
}
impl<I: generators::Payload> Gen for FaultsAs<I> {
    type Call = RunCall<I>;
    fn op(&self, ctx: &generators::Ctx, rng: &mut Choices) -> generators::Next<Self> {
        let wrap = |g| FaultsAs { g, _i: std::marker::PhantomData };
        match self.g.op(ctx, rng) {
            generators::Next::Done => generators::Next::Done,
            generators::Next::Pending(g) => generators::Next::Pending(wrap(g)),
            generators::Next::Op(op, g) => {
                let body = match op.body {
                    Body::Call(call) => Body::Call(RunCall::Fault { call, acted: None }),
                    Body::Sleep(d) => Body::Sleep(d),
                };
                generators::Next::Op(
                    generators::Op { time: op.time, worker: op.worker, body },
                    wrap(g),
                )
            }
        }
    }
    fn update(self, ctx: &generators::Ctx, event: &generators::Event<RunCall<I>>) -> Option<Self> {
        use generators::Event as E;
        let body = |b: &Body<RunCall<I>>| match b {
            Body::Call(RunCall::Fault { call, .. }) => Some(Body::Call(call.clone())),
            Body::Call(_) => None,
            Body::Sleep(d) => Some(Body::Sleep(*d)),
        };
        let ev = match event {
            E::Invoked { call, worker, process, body: b } => match body(b) {
                Some(b) => E::Invoked { call: *call, worker: *worker, process: *process, body: b },
                None => return Some(self),
            },
            E::Completed { call, worker, process, outcome, cause, body: b } => match body(b) {
                Some(b) => E::Completed {
                    call: *call,
                    worker: *worker,
                    process: *process,
                    outcome: *outcome,
                    cause: *cause,
                    body: b,
                },
                None => return Some(self),
            },
            E::Node { node, change } => E::Node { node: *node, change: *change },
        };
        self.g.update(ctx, &ev).map(|g| FaultsAs { g, _i: std::marker::PhantomData })
    }
}
struct Shell<W: Workload + Clone> {
    w: W,
    t0: Instant,
    rec: Recorder,
    interp: Interpreter<ClusterComposer<W>>,
    cluster: Cluster,
    binary: BinaryId,
    deadline_ns: u64,
    contract: Contract,
    calls: BTreeMap<CallId, Call<W::Intent>>,
    cancels: BTreeMap<CallId, oneshot::Sender<()>>,
    workers: Vec<mpsc::UnboundedSender<Job<W::Intent>>>,
    launches: mpsc::UnboundedSender<Launched>,
    relaunching: Vec<tokio::task::JoinHandle<()>>,
    client_failures: mpsc::UnboundedSender<(ClientId, String)>,
    replacements: mpsc::UnboundedSender<Replaced>,
    to_replace: std::collections::VecDeque<(NodeId, Incarnation)>,
    replacing: Option<(NodeId, Option<NodeId>)>,
    serving: BTreeMap<ClientId, watch::Sender<bool>>,
    servers: BTreeMap<NodeId, Server>,
    pages: BTreeMap<NodeId, Mapped>,
    causes: BTreeMap<(NodeId, Incarnation), KillCause>,
    disks: Arc<std::sync::Mutex<BTreeMap<NodeId, Arc<dyn Storage>>>>,
    powered_off: BTreeSet<(NodeId, Incarnation)>,
    retiring: BTreeSet<NodeId>,
    power: Power,
    power_shapes: disk::model::Shapes,
    fanout: Option<crate::power::FanOut>,
    bounds: Option<Bounds>,
    members: Members,
    in_force: InForce,
    watch: Watch,
    anchors: anchor::Anchors,
    anchor_rng: anchor::Draws,
    phases: Phases,
    cut: BTreeSet<NodeId>,
    balance: Balance,
    rng: faults::keyed::Calls,
    hellos: Vec<Hello>,
    stopped: Option<Stop>,
    done: bool,
    ballast: Option<crate::ballast::Hub>,
    damage: Option<Arc<std::sync::Mutex<crate::cluster_damage::ClusterDamage>>>,
    cut_record: Option<crate::cut::Record>,
    pending_cut: Option<(Stream, anchor::Anchors)>,
    at_point: tokio::sync::watch::Sender<bool>,
    swept: Option<Arc<disk::serve::Disk>>,
    held: Option<NodeId>,
}
impl<W: Workload + Clone> Shell<W> {
    fn now(&self) -> u64 {
        nanos(self.t0.elapsed())
    }
    fn stop(&mut self, why: String) {
        self.stopped.get_or_insert(Stop::Target(why));
    }
    fn broke(&mut self, why: String) {
        self.stopped.get_or_insert(Stop::Harness(why));
    }
    fn relaunch(&mut self, node: NodeId, ended: Incarnation) {
        self.launch_after(node, Some(ended));
    }
    fn launch_after(&mut self, node: NodeId, ended: Option<Incarnation>) {
        let (cluster, tx) = (self.cluster.clone(), self.launches.clone());
        self.track(async move {
            if let Some(ended) = ended
                && let Some(s) = cluster.server(node).await
                && s.incarnation() == ended
            {
                s.wait().await;
            }
            let r = match cluster.launch(node).await {
                Ok(s) => Ok(Some(s)),
                Err(target::cluster::ClusterError::Launch {
                    error: target::LaunchError::Refused { .. },
                    ..
                }) => Ok(None),
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send((node, r));
        });
    }
    fn release(&mut self) {
        if let Some(node) = self.held.take() {
            self.launch_after(node, None);
        }
    }
    fn relaunch_client(&mut self, c: ClientId, inc: Incarnation) {
        let (pool, tx) = (self.cluster.pool().clone(), self.client_failures.clone());
        self.track(async move {
            if let Err(e) = pool.launch_after(c, inc).await {
                let _ = tx.send((c, e.to_string()));
            }
        });
    }
    fn replace(&mut self, old: NodeId, refused: Incarnation) {
        self.to_replace.push_back((old, refused));
        self.next_replacement();
    }
    fn next_replacement(&mut self) {
        if self.replacing.is_some() || self.done || self.stopped.is_some() {
            return;
        }
        let Some((old, refused)) = self.to_replace.pop_front() else { return };
        self.replacing = Some((old, None));
        let (cluster, tx) = (self.cluster.clone(), self.replacements.clone());
        self.track(async move {
            let r = match cluster.replace_after(old, Some(refused)).await {
                Ok(new) => match cluster.server(new).await {
                    Some(s) => Ok((new, s)),
                    None => Err(format!("the fresh node {new} has no server")),
                },
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send((old, r));
        });
    }
    fn fresh(&mut self, node: NodeId) -> bool {
        match self.replacing {
            Some((old, None)) => {
                self.replacing = Some((old, Some(node)));
                self.members.replaced(old, node);
                let now = self.now();
                self.interp.on_event(
                    now,
                    Input::Node { node: old, change: NodeChange::Left { by: node } },
                );
                true
            }
            _ => {
                self.broke(format!("node {node}, which no replacement made, sent an event"));
                false
            }
        }
    }
    fn replaced(&mut self, old: NodeId, r: Result<(NodeId, Server), String>) {
        let expected = self.replacing.take();
        match r {
            Ok((new, s)) => {
                if expected != Some((old, Some(new))) {
                    return self.broke(format!(
                        "node {old} was replaced by {new}, and the events named {expected:?}"
                    ));
                }
                let ready = s.is_ready();
                if s.ended().is_none() {
                    self.servers.insert(new, s);
                    if ready {
                        self.members.unavailable.remove(&new);
                    }
                }
                if let Some(d) = &self.damage {
                    d.lock().unwrap_or_else(PoisonError::into_inner).replaced(&mut self.rec, old);
                }
                self.in_force.left(old);
                self.rec.append(Event::Replace { old, new });
                self.anchored(Seen::Joined(new));
                self.next_replacement();
            }
            Err(e) => {
                self.stop(format!("node {old} could not be replaced: {e}"));
            }
        }
    }
    fn track(&mut self, task: impl Future<Output = ()> + Send + 'static) {
        self.relaunching.retain(|h| !h.is_finished());
        self.relaunching.push(tokio::spawn(task));
    }
    fn disk_note(&mut self, node: NodeId, note: crate::runner::DiskNote) {
        match &self.damage {
            Some(d) => {
                d.lock().unwrap_or_else(PoisonError::into_inner).note(&mut self.rec, node, note);
            }
            None => crate::cluster_damage::record(&mut self.rec, node, note),
        }
    }
    fn note(&mut self, node: Option<NodeId>, kind: &str, detail: Payload) {
        self.rec.append(Event::Note { node, kind: kind.into(), detail });
    }
    fn on_pool(&mut self, ev: target::Event) {
        match ev.who {
            Endpoint::Node(n) => self.on_node(n, ev.incarnation, ev.kind),
            Endpoint::Client(c) => self.on_client(c, ev.incarnation, ev.kind),
        }
    }
    fn on_node(&mut self, node: NodeId, inc: Incarnation, kind: EventKind) {
        if !self.members.nodes.contains(&node) && !self.fresh(node) {
            return;
        }
        let now = self.now();
        match kind {
            EventKind::Launched { .. } => {
                self.members.unavailable.insert(node);
                self.rec.append(Event::Launch {
                    node,
                    incarnation: inc,
                    binary: self.binary.clone(),
                });
                self.interp.on_event(now, Input::Node { node, change: NodeChange::Launched });
                self.phases.on(&Change::Launched(node));
            }
            EventKind::Ready { .. } => {
                self.rec.append(Event::Ready { node, incarnation: inc });
                self.interp.on_event(now, Input::Node { node, change: NodeChange::Ready });
                self.phases.on(&Change::Ready(node));
                self.in_force.ready(node);
                if self.servers.get(&node).is_some_and(|s| s.incarnation() == inc) {
                    self.members.unavailable.remove(&node);
                }
                if self.pages.get(&node).is_some_and(Mapped::marked) {
                    self.members.clocked.insert(node);
                }
            }
            EventKind::Note { kind, detail } => {
                let detail = Payload(detail);
                self.note(Some(node), &kind, detail.clone());
                self.leader_note(&kind, &detail);
                if kind == "phase" {
                    let name = detail.decode::<Option<String>>().ok().flatten();
                    self.phases.on(&Change::Noted(node, name));
                }
                self.anchored(Seen::Note { node: Some(node), kind: &kind, detail: &detail });
            }
            EventKind::Restart { reason } => {
                self.rec.append(Event::Restart { node, incarnation: inc, reason });
            }
            EventKind::Late { session, id, outcome } => {
                self.note(Some(node), "late-reply", encode(&(inc.0, session.0, id, cut(&outcome))));
            }
            EventKind::Hello(_) => {}
            EventKind::Ended(end) => self.node_ended(node, inc, &end),
        }
    }
    fn node_ended(&mut self, node: NodeId, inc: Incarnation, end: &target::End) {
        let requested = self.causes.remove(&(node, inc));
        if let Some((cause, anchor)) = kill_record(end, requested, None, None) {
            self.rec.append(Event::Kill { node, incarnation: inc, cause, anchor });
        }
        match &end.ending {
            Ending::Refused { name, .. } => {
                self.rec.append(Event::Refused { node, incarnation: inc, refusal: name.clone() });
            }
            Ending::Hung { waited, .. } => {
                self.stop(format!("node {node}'s incarnation {inc} hung for {waited:?}"));
            }
            Ending::Failed { msg } => {
                self.stop(format!("node {node}'s server failed: {msg}"));
            }
            _ => {}
        }
        self.note(Some(node), "ending", encode(&format!("{:?}", end.ending)));
        let (code, signal) = match end.exit.status {
            Status::Code(c) => (Some(c), None),
            Status::Signal(s) => (None, Some(s)),
        };
        self.rec.append(Event::Exit {
            node,
            incarnation: inc,
            by_disk: end.exit.killed_by == Some(Killer::Disk),
            code,
            signal,
        });
        if let Err(why) = &end.verified {
            self.broke(format!("node {node}'s end could not be verified: {why}"));
        }
        if self.powered_off.remove(&(node, inc)) {
            self.crash(node, inc);
        }
        if let Some(d) = &self.damage {
            let done = d.lock().unwrap_or_else(PoisonError::into_inner).after_death(node, inc);
            if let Err(e) = done {
                self.broke(format!("damage at rest on node {node} failed: {e}"));
            }
        }
        self.servers.remove(&node);
        self.members.lost(node);
        self.phases.on(&Change::Lost(node));
        self.in_force.lost(node);
        let now = self.now();
        self.interp
            .on_event(now, Input::Node { node, change: NodeChange::Died { explained: false } });
        let retired = self.retiring.remove(&node);
        let refused = matches!(end.ending, Ending::Refused { .. }) || retired;
        if !self.done && self.stopped.is_none() {
            if refused { self.replace(node, inc) } else { self.relaunch(node, inc) }
        }
    }
    fn crash(&mut self, node: NodeId, inc: Incarnation) {
        let storage = self.disks.lock().unwrap_or_else(PoisonError::into_inner).get(&node).cloned();
        let Some(crash) = storage.as_ref().and_then(|s| s.crash()) else {
            return self.broke(format!("node {node}'s storage cannot lose its power"));
        };
        if let Some(f) = self.fanout.as_mut() {
            let role = if self.members.primaries.contains(&node) { "primary" } else { "follower" };
            let peers: Vec<(NodeId, Arc<dyn Storage>)> = self
                .disks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter(|(n, _)| **n != node && self.members.nodes.contains(n))
                .map(|(n, s)| (*n, Arc::clone(s)))
                .collect();
            let branched = f.branch_node(crash, Some(node), inc, role).and_then(|at| {
                let dir = at.join(crate::fanout::PEERS);
                std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                peers.iter().try_for_each(|(m, s)| {
                    let to = dir.join(m.0.to_string());
                    s.snapshot(&to).map_err(|e| format!("node {m}'s files: {e}"))
                })
            });
            if let Err(e) = branched {
                return self.broke(format!("the fan-out of node {node}'s crash: {e}"));
            }
        }
        let lost = match &mut self.power {
            Power::Drawn(rng, stream) => {
                let seed = rng.choose(u64::MAX);
                let mut choices = crate::power::drawn_crash(stream, node, inc, None);
                crash
                    .power_loss(&mut disk::model::Drawn::among(&mut choices, self.power_shapes))
                    .map(|p| (seed, p))
            }
            Power::Recorded(crashes) => match crashes.remove(&(node, inc)) {
                Some((seed, record)) => {
                    let mut planner =
                        disk::model::Replayed::new(record, crate::power::crash_choices(seed));
                    crash.power_loss(&mut planner).map(|p| (seed, p))
                }
                None => {
                    let mut choices = crate::power::crash_choices(u64::from(inc.0));
                    crash
                        .power_loss(&mut disk::model::Drawn::among(&mut choices, self.power_shapes))
                        .map(|p| (u64::from(inc.0), p))
                }
            },
        };
        match lost {
            Ok((seed, p)) => {
                let record = disk::model::CrashRecord {
                    plan: p.plan,
                    choices: p.choices,
                    planning: Some(p.planning),
                    report: p.report,
                };
                self.rec.append(Event::PowerLoss {
                    node,
                    incarnation: inc,
                    seed,
                    sector: u64::from(p.sector),
                    fs: p.fs,
                    image: encode(&record),
                });
            }
            Err(e) => self.broke(format!("node {node}'s power loss failed: {e}")),
        }
    }
    fn on_client(&mut self, c: ClientId, inc: Incarnation, kind: EventKind) {
        let detail = |what: &str| encode(&(c.0, inc.0, what));
        match kind {
            EventKind::Launched { .. } => {
                self.note(None, "client-launch", detail("launched"));
            }
            EventKind::Hello(h) => {
                let mut h = *h;
                h.pid = 0;
                if !self.hellos.contains(&h) {
                    self.hellos.push(h);
                }
            }
            EventKind::Ready { .. } => {
                self.note(None, "client-ready", detail("ready"));
                if let Some(s) = self.serving.get(&c) {
                    let _ = s.send(true);
                }
            }
            EventKind::Note { kind, detail } => {
                let detail = Payload(detail);
                self.note(None, &kind, detail.clone());
                self.leader_note(&kind, &detail);
                self.anchored(Seen::Note { node: None, kind: &kind, detail: &detail });
            }
            EventKind::Restart { reason } => {
                self.note(None, "client-restart", encode(&(c.0, inc.0, reason)));
            }
            EventKind::Late { session, id, outcome } => {
                self.note(None, "late-reply", encode(&(c.0, inc.0, session.0, id, cut(&outcome))));
            }
            EventKind::Ended(end) => {
                if let Some(s) = self.serving.get(&c) {
                    let _ = s.send(false);
                }
                self.note(None, "client-ended", encode(&(c.0, inc.0, format!("{:?}", end.ending))));
                if !self.done && self.stopped.is_none() {
                    self.relaunch_client(c, inc);
                }
            }
        }
    }
    fn leader_note(&mut self, kind: &str, detail: &Payload) {
        if kind == "leader"
            && let Some(n) = anchor::leader_of(detail)
        {
            self.members.leader(n);
            self.phases.on(&Change::Leader(n));
        }
    }
    fn anchored(&mut self, seen: Seen<'_>) {
        if self.done || self.stopped.is_some() {
            return;
        }
        let Some((node, why)) = self.anchors.decide(&mut self.watch, seen, &mut self.anchor_rng)
        else {
            return;
        };
        if self.changing() {
            return self.not_run("kill", &NotRun::ChangeUnderWay, Some(format!("{why:?}")));
        }
        let act = Act::Kill { nodes: vec![node] };
        let live = self.in_force.live(&self.members);
        if !live.contains(&node) {
            return self.not_run("kill", &NotRun::NotLive { node }, Some(format!("{why:?}")));
        }
        match faults::checked(act, Scope::One, &self.members, &self.in_force, &self.contract) {
            Ok(r) => self.act(&r, KillCause::Other(format!("anchored:{why:?}"))),
            Err(e) => self.not_run("kill", &e, None),
        }
    }
    fn not_run(&mut self, kind: &str, why: &NotRun, extra: Option<String>) {
        #[derive(serde::Serialize)]
        struct NotRunDetail<'a> {
            #[serde(rename = "not-run")]
            why: &'a NotRun,
            says: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            note: Option<String>,
        }
        let detail = encode(&NotRunDetail { why, says: why.to_string(), note: extra });
        let invoke = self.rec.append(Event::FaultOp {
            op: FaultOp {
                kind: FaultKind(kind.into()),
                step: FaultStep::Invoke,
                nodes: vec![],
                detail: detail.clone(),
            },
            scope: Scope::One,
        });
        self.rec.append(Event::FaultOp {
            op: FaultOp {
                kind: FaultKind(kind.into()),
                step: FaultStep::Complete { invoke },
                nodes: vec![],
                detail,
            },
            scope: Scope::One,
        });
    }
    fn act(&mut self, r: &Resolved, cause: KillCause) {
        let cause = match r.act {
            Act::Replace { .. } => KillCause::Other("membership".into()),
            _ => cause,
        };
        let disks = !self.disks.lock().unwrap_or_else(PoisonError::into_inner).is_empty();
        let mut real = Real {
            cluster: &self.cluster,
            servers: &self.servers,
            pages: &self.pages,
            causes: &mut self.causes,
            cause,
            powered_off: &mut self.powered_off,
            disks,
            retiring: &mut self.retiring,
        };
        if let Err(e) = carry_out(r, &mut real, &mut self.rec, &mut self.in_force) {
            self.broke(format!("a fault could not be carried out: {e}"));
        }
        if let (Some(d), Act::Pause { .. } | Act::Partition(_)) = (&self.damage, &r.act) {
            d.lock().unwrap_or_else(PoisonError::into_inner).faulted(r.act.nodes().iter().copied());
        }
        match &r.act {
            Act::Pause { nodes } => {
                nodes.iter().for_each(|n| self.phases.on(&Change::Lost(*n)));
            }
            Act::Resume { nodes } => {
                nodes.iter().for_each(|n| self.phases.on(&Change::Back(*n)));
            }
            Act::Partition(p) => {
                let members: BTreeSet<NodeId> = self.members.nodes.iter().copied().collect();
                self.cut = faults::phase::cut_off_by(&p.grudge, &members);
                for n in &self.cut {
                    self.phases.on(&Change::Lost(*n));
                }
            }
            Act::HealPartition { .. } => {
                for n in std::mem::take(&mut self.cut) {
                    self.phases.on(&Change::Back(n));
                }
            }
            _ => {}
        }
    }
    fn replay_act(&mut self, r: &faults::Resolved) -> bool {
        if self.done || self.stopped.is_some() {
            return false;
        }
        if r.act.waits_for_a_change() && self.changing() {
            self.not_run(r.act.kind(), &NotRun::ChangeUnderWay, Some(REPLAYED_ACT.into()));
            return false;
        }
        if let Err(e) = faults::admitted(&r.act, &self.members, &self.in_force) {
            self.not_run(r.act.kind(), &e, Some(REPLAYED_ACT.into()));
            return false;
        }
        let checked =
            faults::checked(r.act.clone(), r.scope, &self.members, &self.in_force, &self.contract);
        match checked {
            Ok(r) => {
                self.act(&r, KillCause::Timer);
                true
            }
            Err(e) => {
                self.not_run(r.act.kind(), &e, Some(REPLAYED_ACT.into()));
                false
            }
        }
    }
    fn changing(&self) -> bool {
        self.replacing.is_some() || !self.to_replace.is_empty() || !self.retiring.is_empty()
    }
    fn fault(&mut self, call: &FaultCall) -> Option<Resolved> {
        if call.waits_for_a_change() && self.changing() {
            self.not_run(call.kind(), &NotRun::ChangeUnderWay, None);
            return None;
        }
        let mut charge = None;
        if !call.is_heal() {
            let current = self.phases.current();
            match self.balance.admit(call.kind(), &current) {
                Admit::Defer => {
                    self.not_run(call.kind(), &NotRun::Deferred, None);
                    return None;
                }
                Admit::Run(phase) => charge = Some(phase),
            }
        }
        let mut draws = self.rng.next(call);
        match faults::resolve(call, &self.members, &self.in_force, &self.contract, &mut draws) {
            Ok(r) => {
                self.act(&r, KillCause::Timer);
                if let Some(p) = charge {
                    self.balance.charge(call.kind(), &p);
                }
                Some(r)
            }
            Err(e) => {
                self.not_run(call.kind(), &e, None);
                None
            }
        }
    }
    fn heal_all(&mut self) {
        for call in self.in_force.heals() {
            let mut draws = self.rng.next(&call);
            match faults::resolve(&call, &self.members, &self.in_force, &self.contract, &mut draws)
            {
                Ok(r) => self.act(&r, KillCause::Heal),
                Err(e) => self.not_run(call.kind(), &e, None),
            }
        }
        if !self.in_force.is_clear() {
            self.broke("the heal left faults in force".into());
        }
    }
    fn ballast_phase(&mut self, phase: Option<Phase>) {
        let Some(h) = &mut self.ballast else { return };
        match phase {
            Some(Phase::Drive) => {
                h.set_held(&mut self.rec, false);
                h.set_open(&mut self.rec, true);
            }
            Some(Phase::Recovery | Phase::Setup) => h.set_held(&mut self.rec, true),
            _ => h.set_open(&mut self.rec, false),
        }
    }
    fn dispatch(&mut self, inv: &generators::interp::Invocation<RunCall<W::Intent>>) {
        match &inv.value {
            RunCall::Txn { intent, phase, .. } => {
                self.rec.phase(*phase);
                self.ballast_phase(Some(*phase));
                let mut bytes = Vec::new();
                let _ = ciborium::into_writer(intent, &mut bytes);
                let invoke = self.rec.append(Event::Invoke {
                    worker: inv.worker,
                    process: inv.process,
                    node: inv.node,
                    intent: Bytes(bytes),
                    phase: *phase,
                    scheduled_ns: Some(inv.scheduled),
                });
                let (tx, rx) = oneshot::channel();
                self.cancels.insert(inv.call, tx);
                let job = Job {
                    call: inv.call,
                    txn: TxnId(invoke),
                    intent: intent.clone(),
                    deadline: inv.deadline.map(|d| self.t0 + Duration::from_nanos(d)),
                    cancel: rx,
                    record: Record::default(),
                };
                let record = job.record.clone();
                self.calls.insert(
                    inv.call,
                    Call {
                        invoke,
                        worker: inv.worker,
                        value: inv.value.clone(),
                        abandoned: false,
                        record,
                    },
                );
                if let Some(w) = self.workers.get(inv.worker.0 as usize) {
                    let _ = w.send(job);
                }
            }
            RunCall::Fault { call, .. } => {
                let acted = self.fault(call).map(Arc::new);
                self.fault_done(inv, RunCall::Fault { call: call.clone(), acted });
            }
            RunCall::HealAll => {
                self.release();
                if let Some(b) = &self.bounds {
                    b.now();
                }
                self.rec.phase(Phase::Heal);
                if let Some(d) = &self.swept {
                    d.arm(false);
                }
                self.ballast_phase(None);
                self.heal_all();
                self.fault_done(inv, RunCall::HealAll);
            }
            RunCall::Act { resolved } => {
                let outcome = if self.replay_act(resolved) {
                    generators::Outcome::Ok
                } else {
                    generators::Outcome::Fail
                };
                let now = self.now();
                let value = RunCall::Act { resolved: Arc::clone(resolved) };
                self.interp.on_event(now, Input::Completed { call: inv.call, outcome, value });
            }
            RunCall::Cut => {
                self.rec.append(Event::Note {
                    node: None,
                    kind: crate::cut::NOTE.into(),
                    detail: encode(&self.cut_record),
                });
                if let Some((power, anchors)) = self.pending_cut.take() {
                    self.power = Power::Drawn(Choices::live(power.clone()), power);
                    self.anchors = anchors;
                }
                self.at_point.send_replace(true);
                self.fault_done(inv, RunCall::Cut);
            }
            RunCall::Kill { .. } | RunCall::Verify { .. } | RunCall::Lifecycle { .. } => {
                self.broke("an embedded run's call in a cluster run".into());
            }
        }
    }
    fn fault_done(
        &mut self,
        inv: &generators::interp::Invocation<RunCall<W::Intent>>,
        value: RunCall<W::Intent>,
    ) {
        let now = self.now();
        self.interp.on_event(
            now,
            Input::Completed { call: inv.call, outcome: generators::Outcome::Ok, value },
        );
    }
    fn complete(&mut self, c: &Done<RunCall<W::Intent>>) {
        let Some(info) = self.calls.get_mut(&c.call) else { return };
        let invoke = info.invoke;
        match &c.value {
            RunCall::Txn { result: Some(r), .. } => {
                self.rec.append(Event::Complete {
                    invoke,
                    completion: r.completion.clone(),
                    observed: r.observed.clone(),
                });
                self.calls.remove(&c.call);
                self.cancels.remove(&c.call);
            }
            RunCall::Txn { result: None, .. } if c.cause == Cause::Deadline => {
                info.abandoned = true;
                let recorded = info.record.lock().unwrap_or_else(PoisonError::into_inner).clone();
                self.rec.append(Event::Abandon { invoke, deadline_ns: self.deadline_ns, recorded });
            }
            RunCall::Txn { result: None, .. } => {
                let completion = Completion {
                    outcome: Outcome::Info,
                    value: Bytes::default(),
                    error: Some(crate::runner::NODE_DIED.into()),
                };
                let mops = info.record.lock().unwrap_or_else(PoisonError::into_inner).clone();
                self.rec.append(Event::Complete {
                    invoke,
                    completion,
                    observed: Observed::new(mops, Outcome::Info),
                });
                self.calls.remove(&c.call);
                self.cancels.remove(&c.call);
            }
            _ => {
                self.calls.remove(&c.call);
            }
        }
    }
    fn on_report(&mut self, r: Report<W::Value>) {
        let now = self.now();
        let Report { call, exec } = r;
        let Some(info) = self.calls.get(&call) else { return };
        let RunCall::Txn { intent, phase, .. } = &info.value else { return };
        let writes = !self.w.read_only(intent);
        let phase = *phase;
        let worker = info.worker;
        let result = TxnResult { completion: exec.completion(), observed: exec.observed };
        let value = RunCall::Txn {
            intent: self.w.completed(intent, &exec.value),
            phase,
            result: Some(Arc::new(result.clone())),
        };
        let ok = exec.outcome == Outcome::Ok;
        if ok && phase == Phase::Settle {
            self.release();
        }
        let o = outcome(exec.outcome);
        let r = self.interp.on_event(now, Input::Completed { call, outcome: o, value });
        if let Received::Late { .. } = r
            && let Some(info) = self.calls.remove(&call)
            && info.abandoned
        {
            self.rec.append(Event::Late {
                invoke: info.invoke,
                completion: result.completion,
                observed: result.observed,
            });
        }
        if ok
            && writes
            && phase == Phase::Drive
            && let Some(n) = self.interp.ctx().node_of(worker)
        {
            self.anchored(Seen::Acked(n));
        }
    }
    fn drain(&mut self) -> Option<Option<u64>> {
        loop {
            let now = self.now();
            match self.interp.poll(now) {
                Poll::Dispatch(inv) => self.dispatch(&inv),
                Poll::Complete(c) => self.complete(&c),
                Poll::Abandon(a) => {
                    if let Some(tx) = self.cancels.remove(&a.call) {
                        let _ = tx.send(());
                    }
                }
                Poll::Wake(t) => return Some(Some(t)),
                Poll::Idle => return Some(None),
                Poll::Done => return None,
            }
        }
    }
}
async fn worker<W: Workload>(
    w: W,
    pool: target::ClientPool,
    me: WorkerId,
    mut serving: watch::Receiver<bool>,
    mut jobs: mpsc::UnboundedReceiver<Job<W::Intent>>,
    reports: mpsc::UnboundedSender<Report<W::Value>>,
    log: WireLog,
) {
    while let Some(job) = jobs.recv().await {
        let mut cancel = job.cancel;
        tokio::select! {
            r = serving.wait_for(| s | * s) => { if r.is_err() { return; } } Ok(()) = &
            mut cancel => continue,
        }
        let mut session =
            PoolSession::new(pool.clone(), me, job.deadline, log.clone(), job.record.clone());
        tokio::select! {
            exec = w.execute(& mut session, job.txn, & job.intent) => { let _ = reports
            .send(Report { call : job.call, exec }); } Ok(()) = & mut cancel => {}
        }
    }
}
pub(crate) async fn run_as<W: Workload + Clone>(
    wcfg: W::Config,
    cfg: &RunConfig,
    seed: u64,
    dir: &Path,
    launcher: &Launcher,
    drive: Drive,
) -> Result<Ran, String> {
    let drawn_run = matches!(drive, Drive::Workload);
    let (replay, cut, child) = match drive {
        Drive::Given { plan } => (Some(*plan), None, None),
        Drive::Workload => (None, None, None),
        Drive::Cut(c) => (None, Some(*c), None),
        Drive::Child(c) => {
            if c.own.is_some() {
                return Err("a cluster child's own drive is not served yet".into());
            }
            (None, None, Some(*c))
        }
    };
    let io = |e: std::io::Error| e.to_string();
    let spec = cfg.spec.cluster.clone().ok_or("not a cluster target")?;
    let mut faults_cfg = cfg.cluster_faults.clone().unwrap_or_default();
    std::fs::create_dir_all(dir.join("nodes")).map_err(io)?;
    std::fs::create_dir_all(dir.join("clients")).map_err(io)?;
    let after = child.as_ref().and_then(|c| c.prefix.last()).map_or(0, |e| e.time_ns + 1);
    let t0 = Instant::now().checked_sub(Duration::from_nanos(after)).unwrap_or_else(Instant::now);
    let mut w = Writer::create(dir.join("history.wh")).map_err(|e| e.to_string())?;
    if let Some(c) = &child {
        for e in &c.prefix {
            w.append(e).map_err(|e| format!("the child's prefix: {e}"))?;
        }
    }
    let mut rec = Recorder { w, t0, phase: None, error: None };
    let images = match &child {
        Some(c) => Some(child_images(c, spec.nodes)?),
        None => None,
    };
    if let Some(im) = &images {
        for (node, inc) in &im.stopped {
            rec.append(Event::Kill {
                node: *node,
                incarnation: *inc,
                cause: KillCause::Other(crate::fanout::PEER_STOPPED.into()),
                anchor: None,
            });
            rec.append(Event::Exit {
                node: *node,
                incarnation: *inc,
                by_disk: false,
                code: None,
                signal: Some(9),
            });
        }
    }
    let (root, regeneration) = crate::runner::run_root(cfg, drawn_run, seed);
    let swarm = match &cut {
        Some(c) => c.record.draw.clone().inspect(|d| {
            faults_cfg = crate::swarm::apply_cluster(&faults_cfg, d);
            rec.append(Event::Decision {
                stream: StreamName(crate::swarm::STREAM.into()),
                value: history::DecisionValue::Data(encode(d)),
            });
        }),
        None => (cfg.swarm && replay.is_none()).then(|| {
            let (f, d) = crate::swarm::draw_cluster(
                &faults_cfg,
                &mut Choices::live(root.fork(crate::swarm::STREAM)),
            );
            faults_cfg = f;
            rec.append(Event::Decision {
                stream: StreamName(crate::swarm::STREAM.into()),
                value: history::DecisionValue::Data(encode(&d)),
            });
            d
        }),
    };
    let fresh = cut.as_ref().map(|c| root.fork(&c.record.stream));
    if let Some(c) = &cut {
        if faults_cfg.rot.is_some() || !c.plan.recorded.damage.is_empty() {
            return Err("a cut of a cluster run with damage at rest is not served: its damage \
                        is recorded or drawn for the whole run"
                .into());
        }
        rec.append(Event::Decision {
            stream: StreamName(crate::cut::STREAM.into()),
            value: history::DecisionValue::Data(encode(&c.record)),
        });
    }
    let mut options = Choices::recording(root.fork("options"));
    let (engine, drawn) = cfg.draw_engine(&mut options)?;
    if child.is_none() {
        for d in options.take_recorded() {
            rec.append(Event::Decision {
                stream: StreamName("options".into()),
                value: DecisionValue::Draw(d),
            });
        }
        rec.append(Event::Decision {
            stream: StreamName("options".into()),
            value: DecisionValue::Data(encode(&drawn)),
        });
    }
    rec.phase(Phase::Setup);
    let mut manifest = Manifest {
        tahqiq: env!("CARGO_PKG_VERSION").into(),
        seed: format!("0x{}", seed_name(seed)),
        config_path: cfg.path.display().to_string(),
        config: cfg.doc.clone(),
        options: drawn,
        workers: 0,
        mode: String::new(),
        analysis: None,
        contract: None,
        hello: Vec::new(),
        swarm,
        parent: child.as_ref().map(|c| c.parent.clone()),
        guided: None,
        regenerated: crate::runner::regenerate_note(regeneration.as_ref()),
        pruned: None,
        cut: cut.as_ref().map(|c| c.record.clone()),
    };
    manifest.write(dir)?;
    let plan =
        LaunchPlan::new(&cfg.spec, engine, Capabilities::default(), cfg.buggify.clone(), seed);
    let binary = crate::runner::binary_id(&spec.server.command);
    let data = dir.join("nodes");
    let disks: Arc<std::sync::Mutex<BTreeMap<NodeId, Arc<dyn Storage>>>> = Arc::default();
    let kept = Arc::clone(&disks);
    let disk_cfg = cfg.disk;
    let (damage_tx, mut damage_rx) = mpsc::unbounded_channel();
    let damage_source = match (&replay, &faults_cfg.rot) {
        (Some(p), _) if !p.recorded.damage.is_empty() => {
            Some(crate::cluster_damage::Source::Recorded(p.recorded.damage.clone()))
        }
        (None, Some(r)) if child.is_none() => Some(crate::cluster_damage::Source::Drawn(r.clone())),
        _ => None,
    };
    if damage_source.is_some() && disk_cfg.is_none() {
        return Err("damage at rest on a cluster needs a [disk]".into());
    }
    let sweep_tx = damage_tx.clone();
    let damage = damage_source.map(|s| {
        Arc::new(std::sync::Mutex::new(crate::cluster_damage::ClusterDamage::new(
            s,
            &root,
            cfg.spec.nodes(),
            dir.join("nodes"),
            damage_tx,
        )))
    });
    let damage_disks = damage.clone();
    if images.is_some() && disk_cfg.is_none() {
        return Err("a cluster child needs a [disk]: its images are crashed disks'".into());
    }
    let child_images = images.clone();
    let sweep = match child.as_ref().and_then(|c| c.sweep.clone()) {
        Some(sweep) => {
            if let crate::runner::Sweep::Recorded(r) = &sweep
                && (!r.crashes.is_empty() || !r.node_crashes.is_empty())
            {
                return Err("a cluster sweep child's recording loses power: not a sweep's".into());
            }
            let contract = cfg
                .spec
                .contract
                .clone()
                .ok_or("a sweep's child needs its contract given (the segment's)")?;
            Some(Arc::new(std::sync::Mutex::new(Some((sweep, cfg.clone(), contract)))))
        }
        None => None,
    };
    let swept_disk: Arc<std::sync::Mutex<Option<Arc<disk::serve::Disk>>>> = Arc::default();
    let swept_slot = Arc::clone(&swept_disk);
    let sweep_root = root.clone();
    let sweep_dir = dir.to_path_buf();
    if cfg.boundaries && disk_cfg.is_none() {
        return Err("a segment's sync boundaries need a [disk]".into());
    }
    let bounds = cfg.boundaries.then(|| Bounds::new(dir.join("boundaries")));
    let node_bounds = bounds.clone();
    let storages: Storages = Box::new(move |node: NodeId, user| {
        let at = data.join(node.0.to_string());
        let Some(d) = disk_cfg else {
            return Ok(Arc::new(Directory::new(at.join("data"))) as Arc<dyn Storage>);
        };
        let (backing, mount) = (at.join("backing"), at.join("data"));
        let image = child_images.as_ref().and_then(|im| im.images.get(&node));
        if let Some(from) = image {
            std::fs::create_dir_all(&at)?;
            disk::serve::copy_tree(from, &backing)?;
        }
        std::fs::create_dir_all(&backing)?;
        std::fs::create_dir_all(&mount)?;
        let config = disk::serve::Config {
            journal: Some(at.join("journal.wj")),
            writeback: d.writeback,
            ..disk::serve::Config::default()
        };
        let model = Arc::new(
            disk::serve::Disk::new(
                &backing,
                config,
                Box::new(disk::policy::Honest),
                Box::new(disk::serve::latency::Instant),
            )
            .map_err(std::io::Error::other)?,
        );
        if let Some(dm) = &damage_disks {
            dm.lock().unwrap_or_else(PoisonError::into_inner).disk(node, Arc::clone(&model));
        }
        if let Some(next) = child_images.as_ref().and_then(|im| im.next.get(&node)) {
            model.continue_at(u64::from(next.0));
        }
        if let Some(b) = &node_bounds {
            b.take(node, &model);
        }
        let threads = usize::try_from(d.threads).unwrap_or(1);
        let fuse = target::storage::FuseDisk::new_in(
            Arc::clone(&model),
            &mount,
            threads,
            d.fs,
            d.sector,
            user,
        )?;
        let storage: Arc<dyn Storage> = Arc::new(fuse);
        let crashed = child_images.as_ref().map(|im| im.crashed);
        if crashed == Some(node)
            && let Some(classes) = child_images.as_ref().and_then(|im| im.classes.clone())
        {
            model.set_classes(classes);
        }
        if let Some(slot) = sweep.as_ref().filter(|_| crashed == Some(node)) {
            let taken = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some((sweep, own, contract)) = taken {
                crate::runner::sweep_packages(
                    &own,
                    &contract,
                    &sweep,
                    &model,
                    &storage,
                    &sweep_root,
                    &sweep_dir,
                )
                .map_err(std::io::Error::other)?;
                model.set_observer(Box::new(crate::cluster_damage::NodeChannel(
                    node,
                    sweep_tx.clone(),
                )));
                model.arm(true);
                *swept_slot.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(Arc::clone(&model));
            }
        }
        kept.lock().unwrap_or_else(PoisonError::into_inner).insert(node, Arc::clone(&storage));
        Ok(storage)
    });
    let cluster = Cluster::new(launcher.clone(), &cfg.spec, plan, dir, storages)
        .map_err(|e| e.to_string())?;
    if let Some(im) = &images {
        for (node, next) in &im.next {
            cluster.continue_at(*node, *next).await.map_err(|e| e.to_string())?;
        }
    }
    let mut events = cluster.pool().take_events().ok_or("the pool's events were taken")?;
    let mut pages = BTreeMap::new();
    if spec.server.clock == ClockMode::Preload {
        match clock_preload(cfg) {
            Some(so) => {
                for n in cluster.members() {
                    let path = dir.join("nodes").join(n.0.to_string()).join("clock.page");
                    std::fs::create_dir_all(path.parent().unwrap_or(dir)).map_err(io)?;
                    let [r, m, b] = true_now();
                    let page = Mapped::create(&path, &Params::identity(r, m, b)).map_err(io)?;
                    let env = vec![
                        ("LD_PRELOAD".to_string(), so.display().to_string()),
                        ("TAHQIQ_CLOCK_PAGE".to_string(), path.display().to_string()),
                    ];
                    cluster.set_env(n, env).await.map_err(|e| e.to_string())?;
                    pages.insert(n, page);
                }
            }
            None => {
                rec.append(Event::Note {
                    node: None,
                    kind: "clock".into(),
                    detail: encode(&"no clock preload found: the clock package will not run"),
                });
            }
        }
    }
    let held = images.as_ref().filter(|im| im.one_crashed).map(|im| im.crashed);
    let started = match (held, child.is_some()) {
        (Some(h), _) => cluster.start_recovered_holding(h).await,
        (None, true) => cluster.start_recovered().await,
        (None, false) => cluster.start().await,
    };
    if let Err(e) = started {
        let _ = cluster.close().await;
        return Err(format!("the cluster did not start: {e}"));
    }
    let hello = cluster
        .clients()
        .first()
        .and_then(|c| cluster.pool().driver(*c))
        .and_then(|d| d.hello())
        .ok_or("no client driver said hello")?;
    if let Err(e) = target::within_declared(&cluster.pool().plan().engine, &hello.option_ranges) {
        let _ = cluster.close().await;
        return Err(e);
    }
    let w = match W::new(wcfg, &hello.capabilities) {
        Ok(w) => w,
        Err(e) => {
            let _ = cluster.close().await;
            return Err(e.to_string());
        }
    };
    let lacks = hello.capabilities.lacks(&w.needs());
    if !lacks.is_empty() {
        let _ = cluster.close().await;
        return Err(format!("the client driver lacks what {} needs: {lacks:?}", W::NAME));
    }
    if child.is_some() && !w.setup().is_empty() {
        let _ = cluster.close().await;
        return Err(format!(
            "a child run of {} is not served yet: its setup is its parent's, and the composer \
             would run it again",
            W::NAME
        ));
    }
    let contract = cfg.spec.contract.clone().unwrap_or_else(|| hello.contract.clone());
    if let Some(dm) = &damage {
        let classes = disk::classes::FileClasses::new(&hello.file_classes);
        dm.lock().unwrap_or_else(PoisonError::into_inner).arm(&contract, &classes);
    }
    manifest.mode = w.contract_mode();
    manifest.analysis = Some(w.analysis());
    manifest.contract = Some(contract.clone());
    let pool = cluster.pool().clone();
    let ballast_workers = cfg.ballast.as_ref().map_or(0, |b| b.workers);
    let clients = pool.workers().saturating_sub(ballast_workers);
    manifest.workers = clients;
    let members = cluster.members();
    let client_node: BTreeMap<ClientId, NodeId> =
        cluster.clients().into_iter().map(|c| (c, NodeId(c.0 / spec.per_node.max(1)))).collect();
    let seat = |wk: u32| match pool.route(WorkerId(wk)).map(|r| r.who) {
        Some(Endpoint::Client(c)) => Some(c),
        _ => None,
    };
    let binding: Vec<NodeId> = (0..clients)
        .map(|wk| seat(wk).and_then(|c| client_node.get(&c).copied()).unwrap_or(NodeId(0)))
        .collect();
    let (g, faults) = match (&replay, &cut, &fresh) {
        _ if child.is_some() => {
            (generators::limit(0, lift(on_ready(w.generator(clients)))).boxed(), None)
        }
        (_, Some(c), Some(fresh)) => match cut_drive(&w, c, cfg, &faults_cfg, clients, fresh) {
            Ok(g) => (g, None),
            Err(e) => {
                let _ = cluster.close().await;
                return Err(e);
            }
        },
        (Some(given), _, _) => match crate::replay::ReplayGen::<W::Intent>::new(given) {
            Ok(g) => {
                let wr = w.clone();
                let rebase: crate::replay::Rebase<W::Intent> =
                    Arc::new(move |i: &W::Intent, last: Option<&W::Intent>| wr.replayed(i, last));
                (g.rebased(rebase).boxed(), None)
            }
            Err(e) => {
                let _ = cluster.close().await;
                return Err(e);
            }
        },
        _ => {
            let drivers = cfg.schedule.workers.map_or(clients, |k| k.min(clients));
            let workload: BoxGen<RunCall<W::Intent>> = match faults_cfg.aim {
                Some(a) => crate::aim::aimed(a, lift(on_ready(w.generator(drivers)))).boxed(),
                None => lift(on_ready(w.generator(drivers))).boxed(),
            };
            let workload = if drivers < clients {
                let idle = generators::limit(0, lift(on_ready(w.generator(clients))));
                generators::reserve(drivers as usize, workload, idle).boxed()
            } else {
                workload
            };
            let g = match cfg.schedule.drive_txns {
                Some(n) => time_limit(cfg.schedule.drive, generators::limit(n, workload)).boxed(),
                None => time_limit(cfg.schedule.drive, workload).boxed(),
            };
            (g, fault_gen(&faults_cfg, &root, &[]))
        }
    };
    let mut composer = ClusterComposer::new(
        w.clone(),
        members.iter().copied(),
        cfg.schedule.max_events,
        g,
        faults,
    );
    if let Some(without) = settle_plan(cfg.schedule.settle, child.is_some(), cut.is_some(), held) {
        let Some(intent) = w.settle() else {
            let _ = cluster.close().await;
            return Err(format!(
                "the run settles before its drive or its reads, and the {} workload has no \
                 settle read (`Workload::settle`)",
                cfg.workload.name()
            ));
        };
        composer = composer.settled_without(intent, cfg.schedule.drive, without);
    }
    if let Some(c) = &child {
        let keys: Vec<history::Key> = c
            .prefix
            .iter()
            .filter_map(|e| match &e.event {
                Event::Invoke { intent, .. } => {
                    ciborium::from_reader::<W::Intent, _>(&intent.0[..]).ok()
                }
                _ => None,
            })
            .flat_map(|i| w.keys(&i))
            .collect();
        composer = composer.warmed(keys);
    }
    let within = cfg.schedule.deadline;
    let wd = w.clone();
    let n = u32::try_from(members.len()).unwrap_or(u32::MAX);
    let interp = Interpreter::new(
        composer,
        Topology::cluster(n).with_binding(binding.clone()),
        clients,
        crate::runner::generator_choices(fresh.as_ref().unwrap_or(&root)),
    )
    .with_deadlines(move |op| match &op.body {
        Body::Call(RunCall::Txn { intent, .. }) => {
            Some(Deadline { within, idempotent: wd.read_only(intent) })
        }
        _ => None,
    });
    let used = child.as_ref().and_then(|c| {
        c.prefix
            .iter()
            .filter_map(|e| match &e.event {
                Event::Invoke { process, .. } => Some(*process),
                _ => None,
            })
            .max()
    });
    let interp = match used {
        Some(p) => interp.with_processes_past(p),
        None => interp,
    };
    let log = WireLog::create(&dir.join("clients/wire.log"), t0).map_err(io)?;
    let (reports, mut reports_rx) = mpsc::unbounded_channel();
    let (launch_tx, mut launch_rx) = mpsc::unbounded_channel::<Launched>();
    let (client_failures, mut client_failed) = mpsc::unbounded_channel::<(ClientId, String)>();
    let (replacements, mut replaced_rx) = mpsc::unbounded_channel::<Replaced>();
    let mut serving = BTreeMap::new();
    let mut flags: BTreeMap<ClientId, watch::Receiver<bool>> = BTreeMap::new();
    for c in cluster.clients() {
        let up = pool.driver(c).is_some_and(|d| d.is_serving());
        let (tx, rx) = watch::channel(up);
        serving.insert(c, tx);
        flags.insert(c, rx);
    }
    let mut workers = Vec::new();
    for i in 0..clients {
        let (tx, rx) = mpsc::unbounded_channel();
        let flag =
            seat(i).and_then(|c| flags.get(&c).cloned()).unwrap_or_else(|| watch::channel(true).1);
        tokio::spawn(worker(
            w.clone(),
            pool.clone(),
            WorkerId(i),
            flag,
            rx,
            reports.clone(),
            log.clone(),
        ));
        workers.push(tx);
    }
    let (ballast_tx, mut ballast_rx) = mpsc::unbounded_channel::<crate::ballast::Msg>();
    let (at_point, at_point_rx) = tokio::sync::watch::channel(false);
    let hub = cfg.ballast.as_ref().map(|b| {
        let at = crate::ballast::Start {
            offered: &hello.capabilities,
            recorded: replay
                .as_ref()
                .map(|p| p.ballast.as_slice())
                .or_else(|| cut.as_ref().map(|c| c.plan.ballast.as_slice())),
            fresh: fresh.as_ref(),
            at_point: Some(at_point_rx.clone()),
            root: &root,
            first: clients,
            pool: pool.clone(),
            log: log.clone(),
            deadline: Duration::from_nanos(within),
        };
        crate::ballast::start(b, &w, &at, &ballast_tx, |wk| {
            seat(wk.0).and_then(|c| flags.get(&c).cloned())
        })
    });
    let mut servers = BTreeMap::new();
    for &m in &members {
        if let Some(s) = cluster.server(m).await {
            servers.insert(m, s);
        }
    }
    let mut sh = Shell {
        w: w.clone(),
        t0,
        rec,
        interp,
        cluster: cluster.clone(),
        binary,
        deadline_ns: within,
        contract,
        calls: BTreeMap::new(),
        cancels: BTreeMap::new(),
        workers,
        launches: launch_tx,
        relaunching: Vec::new(),
        client_failures,
        replacements,
        to_replace: std::collections::VecDeque::new(),
        replacing: None,
        serving,
        servers,
        pages,
        causes: BTreeMap::new(),
        disks,
        powered_off: BTreeSet::new(),
        retiring: BTreeSet::new(),
        power: match (&replay, &cut) {
            (Some(p), _) => Power::Recorded(p.recorded.node_crashes.clone()),
            (_, Some(c)) => Power::Recorded(c.plan.recorded.node_crashes.clone()),
            _ => {
                let s = root.fork("faults/power-crash");
                Power::Drawn(Choices::live(s.clone()), s)
            }
        },
        power_shapes: faults_cfg.power_shapes,
        fanout: (faults_cfg.fanout > 0 && replay.is_none() && cut.is_none()).then(|| {
            crate::power::FanOut::new(
                faults_cfg.fanout,
                dir.to_path_buf(),
                root.fork(crate::power::FANOUT),
            )
        }),
        bounds: bounds.clone(),
        members: Members {
            nodes: members.clone(),
            clients: cluster.clients(),
            primaries: BTreeSet::new(),
            clocked: BTreeSet::new(),
            unavailable: members.iter().copied().collect(),
        },
        in_force: InForce::default(),
        watch: Watch::default(),
        anchors: if replay.is_some() || cut.is_some() {
            anchor::Anchors::default()
        } else {
            faults_cfg.anchors
        },
        phases: Phases::default(),
        cut: BTreeSet::new(),
        balance: Balance::new(faults_cfg.defer),
        rng: faults::keyed::Calls::new(fresh.as_ref().unwrap_or(&root).fork("faults")),
        anchor_rng: anchor::Draws::new(fresh.as_ref().unwrap_or(&root).fork("faults/anchors")),
        hellos: Vec::new(),
        stopped: None,
        done: false,
        ballast: hub,
        damage: damage.clone(),
        cut_record: cut.as_ref().map(|c| c.record.clone()),
        pending_cut: fresh.as_ref().map(|f| (f.fork("faults/power-crash"), faults_cfg.anchors)),
        at_point,
        swept: swept_disk.lock().unwrap_or_else(PoisonError::into_inner).clone(),
        held,
    };
    while let Ok(ev) = events.try_recv() {
        disk_notes_before(&mut sh, &mut damage_rx);
        sh.on_pool(ev);
    }
    if let Some(h) = sh.held {
        let now = sh.now();
        sh.interp
            .on_event(now, Input::Node { node: h, change: NodeChange::Died { explained: false } });
    }
    sh.rec.phase(Phase::Drive);
    let far = Instant::now() + Duration::from_secs(365 * 24 * 3600);
    while let Some(wake) = sh.drain() {
        if sh.stopped.is_some() || sh.rec.error.is_some() {
            break;
        }
        let at = wake.map_or(far, |t| t0 + Duration::from_nanos(t));
        tokio::select! {
            ev = events.recv() => match ev { Some(ev) => { disk_notes_before(& mut sh, &
            mut damage_rx); sh.on_pool(ev); } None => sh.broke("the pool closed".into()),
            }, Some(r) = reports_rx.recv() => sh.on_report(r), Some((node, r)) =
            launch_rx.recv() => match r { Ok(None) => {} Ok(Some(s)) if s.ended()
            .is_some() => {} Ok(Some(s)) => { let ready = s.is_ready(); sh.servers
            .insert(node, s); if ready { sh.members.unavailable.remove(& node); } }
            Err(e) => sh.stop(format!("node {node} could not be launched: {e}")), },
            Some((c, e)) = client_failed.recv() => { sh
            .stop(format!("client {c} could not be relaunched: {e}")); } Some((old, r)) =
            replaced_rx.recv() => sh.replaced(old, r), Some(m) = ballast_rx.recv() => {
            if let Some(h) = & mut sh.ballast { h.on_msg(& mut sh.rec, m); } }
            Some((node, note)) = damage_rx.recv() => sh.disk_note(node, note), () =
            tokio::time::sleep_until(at) => {}
        }
    }
    while let Ok((node, note)) = damage_rx.try_recv() {
        sh.disk_note(node, note);
    }
    if let Some(m) =
        sh.damage.as_ref().and_then(|d| d.lock().unwrap_or_else(PoisonError::into_inner).matches())
    {
        sh.rec.append(Event::Note {
            node: None,
            kind: crate::replay::DAMAGE_MATCHES.into(),
            detail: encode(&m),
        });
    }
    sh.ballast_phase(None);
    drop(ballast_tx);
    sh.done = true;
    for h in std::mem::take(&mut sh.relaunching) {
        let _ = h.await;
    }
    while let Ok((c, e)) = client_failed.try_recv() {
        sh.stop(format!("client {c} could not be relaunched: {e}"));
    }
    while let Ok((old, r)) = replaced_rx.try_recv() {
        sh.replaced(old, r);
    }
    while let Ok((node, r)) = launch_rx.try_recv() {
        if let Ok(Some(s)) = r
            && s.ended().is_none()
        {
            sh.servers.insert(node, s);
        }
    }
    for (&n, s) in &sh.servers {
        sh.causes.insert((n, s.incarnation()), KillCause::Other("end-of-run".into()));
    }
    for (who, r) in cluster.close().await {
        if let Err(e) = r {
            sh.broke(format!("{who} could not be stopped: {e}"));
        }
    }
    while let Ok(ev) = events.try_recv() {
        sh.on_pool(ev);
    }
    let storages: Vec<(NodeId, Arc<dyn Storage>)> = sh
        .disks
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|(n, s)| (*n, Arc::clone(s)))
        .collect();
    let mut ended = Vec::new();
    for (n, s) in storages {
        match tokio::task::spawn_blocking(move || s.end()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => ended.push(format!("node {n}'s disk failed: {e}")),
            Err(e) => ended.push(format!("node {n}'s disk's end: {e}")),
        }
    }
    log.flush();
    if let Some(e) =
        crate::runner::write_regenerated(regeneration.as_ref(), manifest.regenerated.as_mut(), dir)
    {
        sh.broke(e);
    }
    sh.rec.sync();
    manifest.hello = sh
        .hellos
        .iter()
        .filter_map(|h| serde_json::to_value(h).ok().as_ref().and_then(json_to_toml))
        .collect();
    manifest.write(dir)?;
    if let Some(e) = sh.rec.error {
        return Err(format!("the history could not be written: {e}"));
    }
    if !ended.is_empty() {
        return Err(ended.join("; "));
    }
    let mut ran = Stop::ran(sh.stopped)?;
    if let Some(b) = &bounds {
        ran.node_boundaries = b.taken(t0.into_std());
    }
    Ok(ran)
}
#[derive(Clone)]
struct Bounds {
    dir: PathBuf,
    group: Arc<std::sync::Mutex<()>>,
    disks: Arc<std::sync::Mutex<BTreeMap<NodeId, std::sync::Weak<disk::serve::Disk>>>>,
}
impl Bounds {
    fn new(dir: PathBuf) -> Bounds {
        Bounds { dir, group: Arc::default(), disks: Arc::default() }
    }
    fn peers(
        disks: &std::sync::Mutex<BTreeMap<NodeId, std::sync::Weak<disk::serve::Disk>>>,
        node: Option<NodeId>,
    ) -> Vec<(NodeId, Arc<disk::serve::Disk>)> {
        disks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(n, _)| Some(**n) != node)
            .filter_map(|(n, d)| d.upgrade().map(|d| (*n, d)))
            .collect()
    }
    fn take(&self, node: NodeId, d: &Arc<disk::serve::Disk>) {
        self.disks.lock().unwrap_or_else(PoisonError::into_inner).insert(node, Arc::downgrade(d));
        let disks = Arc::clone(&self.disks);
        let copy = Box::new(move |to: &Path| {
            std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
            for (m, peer) in Bounds::peers(&disks, Some(node)) {
                peer.snapshot(&to.join(m.0.to_string()))
                    .map_err(|e| format!("node {m}'s files: {e}"))?;
            }
            Ok(())
        });
        d.take_boundaries_with(self.dir.join(node.0.to_string()), Arc::clone(&self.group), copy);
    }
    fn now(&self) {
        for (_, d) in Bounds::peers(&self.disks, None) {
            d.take_boundary_now();
        }
    }
    fn taken(&self, t0: std::time::Instant) -> BTreeMap<NodeId, Vec<(u64, disk::serve::Boundary)>> {
        let ns = |at: std::time::Instant| {
            u64::try_from(at.saturating_duration_since(t0).as_nanos()).unwrap_or(u64::MAX)
        };
        Bounds::peers(&self.disks, None)
            .into_iter()
            .map(|(n, d)| (n, d.boundaries().into_iter().map(|b| (ns(b.at), b)).collect()))
            .collect()
    }
}
#[must_use]
pub(crate) fn settle_plan(
    settle: bool,
    child: bool,
    cut: bool,
    held: Option<NodeId>,
) -> Option<Option<NodeId>> {
    match (child, held) {
        (true, held) => Some(held),
        (false, _) => (settle && !cut).then_some(None),
    }
}
#[derive(Debug, Clone)]
struct ChildImages {
    crashed: NodeId,
    one_crashed: bool,
    classes: Option<disk::classes::FileClasses>,
    images: BTreeMap<NodeId, PathBuf>,
    next: BTreeMap<NodeId, Incarnation>,
    stopped: Vec<(NodeId, Incarnation)>,
}
fn disk_notes_before<W: Workload + Clone>(
    sh: &mut Shell<W>,
    notes: &mut mpsc::UnboundedReceiver<(NodeId, crate::runner::DiskNote)>,
) {
    while let Ok((node, note)) = notes.try_recv() {
        sh.disk_note(node, note);
    }
}
fn child_images(child: &crate::runner::Child, nodes: u32) -> Result<ChildImages, String> {
    let (crashed, classes) = child
        .prefix
        .iter()
        .rev()
        .find_map(|e| match &e.event {
            Event::PowerLoss { node, .. } => Some((*node, None)),
            Event::Note { node: Some(node), kind, detail } if kind == crate::enumerate::SWEPT => {
                Some((*node, Some(detail)))
            }
            _ => None,
        })
        .ok_or("a cluster child's prefix ends at no power loss and names no swept node")?;
    let classes = classes
        .map(|d| {
            d.decode::<Vec<wire::FileClassSpec>>()
                .map(|specs| disk::classes::FileClasses::new(&specs))
                .map_err(|e| format!("a sweep's note names no file classes: {e}"))
        })
        .transpose()?;
    let peers = child.image.parent().map(|d| d.join(crate::fanout::PEERS));
    let mut images = BTreeMap::new();
    let mut next = BTreeMap::new();
    let mut live: BTreeMap<NodeId, Incarnation> = BTreeMap::new();
    for e in &child.prefix {
        match &e.event {
            Event::Launch { node, incarnation, .. } => {
                live.insert(*node, *incarnation);
                next.insert(*node, Incarnation(incarnation.0 + 1));
            }
            Event::Exit { node, incarnation, .. } if live.get(node) == Some(incarnation) => {
                live.remove(node);
            }
            Event::Kill { node, incarnation, cause: KillCause::Other(c), .. }
                if c == crate::enumerate::PEER_STOPPED && live.get(node) == Some(incarnation) =>
            {
                live.remove(node);
            }
            _ => {}
        }
    }
    for n in 0..nodes {
        let node = NodeId(n);
        let image = if node == crashed {
            child.image.clone()
        } else {
            peers.as_ref().map(|p| p.join(n.to_string())).ok_or("a child with no directory")?
        };
        if !image.is_dir() {
            return Err(format!("node {node} of the child has no image at {}", image.display()));
        }
        images.insert(node, image);
        next.entry(node).or_insert(Incarnation(0));
    }
    let stopped = live.into_iter().filter(|(n, _)| *n != crashed).collect();
    let one_crashed = classes.is_none();
    Ok(ChildImages { crashed, one_crashed, classes, images, next, stopped })
}
