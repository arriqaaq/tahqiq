use crate::composer::{
    Composer, KillGen, KillWhy, NodeCall, NodeCallGen, RunCall, Settings, TxnResult, lift,
};
use crate::config::{RunConfig, WorkloadConfig};
use crate::manifest::{Manifest, json_to_toml, seed_name};
use crate::power::{FANOUT, FanOut, Power, PowerPackage, RecordedPower};
use crate::replay::Recorded;
use crate::rot::{Between, DrawnRot, RecordedBetween, RecordedRot};
use crate::session::{PoolSession, Record, WireLog, cut};
use faults::rot::RotPackage;
use generators::interp::{Completion as Done, Poll};
use generators::{
    Body, CallId, Cause, Deadline, GenExt, Input, Interpreter, NodeChange, Received, Topology,
    time_limit,
};
use history::{
    BinaryId, Bytes, Completion, DecisionValue, Entry, Event, FaultKind, FaultOp, FaultStep,
    KillCause, Observed, Outcome, Payload, StreamName, Writer,
};
use proc::{Killer, Launcher, Status};
use random::{Choices, Stream};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use target::{ClientPool, Ending, EventKind, LaunchPlan, Node, Stage};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use types::{FaultClass, Incarnation, NodeId, Phase, Scope, TxnId, WorkerId};
use wire::{Answer, Capabilities, Control, Hello};
use workloads::register::Register;
use workloads::{Execution, ListAppend, Workload};
const NODE: NodeId = NodeId(0);
pub(crate) const NODE_DIED: &str = "node-died";
const DEATH_GRACE: Duration = Duration::from_secs(5);
#[derive(Debug, Clone, Default)]
pub struct Ran {
    pub stopped: Option<String>,
    pub boundaries: Vec<(u64, disk::serve::Boundary)>,
    pub node_boundaries: BTreeMap<NodeId, Vec<(u64, disk::serve::Boundary)>>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Stop {
    Target(String),
    Harness(String),
}
impl Stop {
    pub(crate) fn ran(stopped: Option<Stop>) -> Result<Ran, String> {
        match stopped {
            None => Ok(Ran { stopped: None, ..Ran::default() }),
            Some(Stop::Target(why)) => Ok(Ran { stopped: Some(why), ..Ran::default() }),
            Some(Stop::Harness(why)) => Err(format!("the harness failed: {why}")),
        }
    }
}
pub(crate) struct Recorder {
    pub(crate) w: Writer<std::fs::File>,
    pub(crate) t0: Instant,
    pub(crate) phase: Option<Phase>,
    pub(crate) error: Option<String>,
}
impl faults::Recorder for Recorder {
    fn record(&mut self, event: Event) -> u64 {
        self.append(event)
    }
}
impl Recorder {
    pub(crate) fn append(&mut self, event: Event) -> u64 {
        let index = self.w.next_index();
        let time_ns = nanos(self.t0.elapsed());
        if let Err(e) = self.w.append(&Entry { index, time_ns, event }) {
            self.error.get_or_insert(e.to_string());
        }
        index
    }
    pub(crate) fn phase(&mut self, p: Phase) {
        if self.phase != Some(p) {
            self.sync();
            self.phase = Some(p);
            self.append(Event::Phase { phase: p });
        }
    }
    pub(crate) fn sync(&mut self) {
        if let Err(e) = self.w.sync() {
            self.error.get_or_insert(e.to_string());
        }
    }
}
pub(crate) fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}
struct Job<I> {
    call: CallId,
    txn: TxnId,
    intent: I,
    deadline: Option<Instant>,
    cancel: oneshot::Receiver<()>,
    record: Record,
}
enum Report<V> {
    Txn { call: CallId, exec: Execution<V> },
    Fault { call: CallId, detail: Payload },
}
struct Call<I> {
    invoke: u64,
    value: RunCall<I>,
    client: bool,
    abandoned: bool,
    record: Record,
}
struct Shell<W: Workload + Clone> {
    w: W,
    t0: Instant,
    rec: Recorder,
    interp: Interpreter<Composer<W>>,
    pool: ClientPool,
    binary: BinaryId,
    upgrade: Option<Upgrade>,
    deadline_ns: u64,
    calls: BTreeMap<CallId, Call<W::Intent>>,
    cancels: BTreeMap<CallId, oneshot::Sender<()>>,
    details: BTreeMap<CallId, Payload>,
    workers: Vec<mpsc::UnboundedSender<Job<W::Intent>>>,
    reports: mpsc::UnboundedSender<Report<W::Value>>,
    launches: mpsc::UnboundedSender<Result<(), target::LaunchError>>,
    causes: Arc<Mutex<BTreeMap<Incarnation, KillCause>>>,
    dying: Option<Dying>,
    stopped: Option<Stop>,
    done: bool,
    hellos: Vec<Hello>,
    power: Option<Box<dyn PowerPackage>>,
    disk: Option<Arc<disk::serve::Disk>>,
    disk_notes: Option<mpsc::UnboundedReceiver<DiskNote>>,
    disk_kill: Option<Arc<Mutex<faults::disk_kill::DiskKill>>>,
    replayed_scores: BTreeMap<(u64, types::FaultKey), u32>,
    replayed: Option<Arc<Mutex<disk::policy::ByIncarnation>>>,
    between: Option<Box<dyn Between>>,
    active_damage: std::collections::BTreeSet<u64>,
    damage_refusals: (u32, u32),
    failing: std::collections::BTreeSet<Incarnation>,
    window: FaultWindow,
    storage: Arc<dyn target::storage::Storage>,
    wiped: bool,
    fresh: Option<Incarnation>,
    ballast: Option<crate::ballast::Hub>,
    recovered: bool,
    pending_cut: Option<CutPackages>,
    at_point: tokio::sync::watch::Sender<bool>,
    cut: Option<crate::cut::Record>,
}
pub(crate) fn kill_record(
    end: &target::End,
    requested: Option<KillCause>,
    last_op: Option<types::FaultKey>,
    disk_anchor: Option<types::FaultKey>,
) -> Option<(KillCause, Option<types::FaultKey>)> {
    match end.exit.killed_by? {
        Killer::Disk => Some((KillCause::DiskOp, disk_anchor)),
        Killer::Harness => {
            let cause = match &end.ending {
                Ending::Hung { .. } => KillCause::ReadyTimeout,
                Ending::Rejected(_) => KillCause::Other("rejected".into()),
                Ending::Violation { .. } => KillCause::Other("violation".into()),
                _ => requested.unwrap_or(KillCause::Other("harness".into())),
            };
            let anchor = if cause == KillCause::Timer { last_op } else { None };
            Some((cause, anchor))
        }
    }
}
struct Dying {
    since: Instant,
    waiting: std::collections::BTreeSet<CallId>,
    ended: Incarnation,
    explained: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FaultWindow {
    Setup,
    Drive,
    Healed,
}
pub(crate) enum DiskNote {
    Fault(u64, types::FaultKey, disk::policy::Action),
    Damaged(disk::rot::Damaged),
    Cleared(u64, u64),
}
pub(crate) struct FaultChannel(pub(crate) mpsc::UnboundedSender<DiskNote>);
impl disk::serve::Observer for FaultChannel {
    fn fault(&self, incarnation: u64, key: &types::FaultKey, action: disk::policy::Action) {
        let _ = self.0.send(DiskNote::Fault(incarnation, key.clone(), action));
    }
    fn damaged(&self, damaged: &disk::rot::Damaged) {
        let _ = self.0.send(DiskNote::Damaged(damaged.clone()));
    }
    fn cleared(&self, incarnation: u64, id: u64) {
        let _ = self.0.send(DiskNote::Cleared(incarnation, id));
    }
}
pub(crate) fn damage_event(node: NodeId, d: disk::rot::Damaged, intact: Option<u32>) -> Event {
    let (anchor, read) = match d.when {
        disk::rot::When::Live { at } | disk::rot::When::Write { at, .. } => (Some(at), None),
        disk::rot::When::Read { at, read, .. } => (Some(at), Some(read)),
        disk::rot::When::Down => (None, None),
    };
    Event::Damage {
        node,
        incarnation: Incarnation(u32::try_from(d.incarnation).unwrap_or(u32::MAX)),
        id: d.id,
        how: d.how,
        path: d.path,
        class: d.class,
        offset: d.offset,
        len: d.len,
        before: Bytes(d.before),
        after: Bytes(d.after),
        anchor,
        read,
        intended: d.intended,
        intact,
    }
}
pub(crate) fn fault_event(
    node: NodeId,
    incarnation: u64,
    key: types::FaultKey,
    action: disk::policy::Action,
    score: Option<u32>,
) -> Event {
    Event::Fault {
        node,
        incarnation: Incarnation(u32::try_from(incarnation).unwrap_or(u32::MAX)),
        key,
        action: encode(&disk::policy::FaultRecord { action, score }),
        failed: action.fails(),
        class: action.class(),
    }
}
async fn next_note(rx: &mut Option<mpsc::UnboundedReceiver<DiskNote>>) -> Option<DiskNote> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}
fn kill_cause(why: KillWhy) -> KillCause {
    match why {
        KillWhy::Heal => KillCause::Heal,
        KillWhy::Timer | KillWhy::Recovery | KillWhy::AfterAck | KillWhy::Replay => {
            KillCause::Timer
        }
    }
}
pub(crate) fn encode<T: serde::Serialize + ?Sized>(v: &T) -> Payload {
    Payload::encode(v).unwrap_or_default()
}
pub(crate) fn outcome(o: Outcome) -> generators::Outcome {
    match o {
        Outcome::Ok => generators::Outcome::Ok,
        Outcome::Fail => generators::Outcome::Fail,
        Outcome::Info => generators::Outcome::Info,
    }
}
impl<W: Workload + Clone> Shell<W> {
    fn now(&self) -> u64 {
        nanos(self.t0.elapsed())
    }
    fn launch(&mut self, ended: Incarnation) {
        self.upgrade_before(Incarnation(ended.0 + 1));
        let pool = self.pool.clone();
        let tx = self.launches.clone();
        tokio::spawn(async move {
            let r = pool.launch_after(NODE, ended).await.map(|_| ());
            let _ = tx.send(r);
        });
    }
    fn stop(&mut self, why: String) {
        self.stopped.get_or_insert(Stop::Target(why));
    }
    fn broke(&mut self, why: String) {
        self.stopped.get_or_insert(Stop::Harness(why));
    }
    fn upgrade_before(&mut self, next: Incarnation) {
        let drive = self.window == FaultWindow::Drive && !self.done;
        let Some(u) = self.upgrade.as_mut().filter(|_| drive) else { return };
        let to = match &u.replayed {
            Some(r) => r.get(&next.0).copied().unwrap_or(u.on),
            None if u.rng.chance(u.chance) => 1 - u.on,
            None => u.on,
        };
        if to == u.on {
            return;
        }
        let detail = UpgradeDetail {
            incarnation: next.0,
            build: to,
            from: u.ids[u.on].0.clone(),
            to: u.ids[to].0.clone(),
        };
        u.on = to;
        self.pool.set_driver((to == 1).then(|| u.builds[1].clone()));
        self.binary = u.ids[to].clone();
        let invoke = self.rec.append(Event::FaultOp {
            op: FaultOp {
                kind: FaultKind(faults::act::UPGRADE.into()),
                step: FaultStep::Invoke,
                nodes: vec![NODE],
                detail: encode(&detail),
            },
            scope: Scope::One,
        });
        if let Some(u) = &mut self.upgrade {
            u.open = Some(invoke);
        }
    }
    fn ballast_open(&mut self, open: bool) {
        let open = open && self.recovered && self.dying.is_none() && !self.done;
        if let Some(h) = &mut self.ballast {
            h.set_open(&mut self.rec, open);
        }
    }
    fn on_pool(&mut self, ev: target::Event) {
        let now = self.now();
        let Some(node) = ev.who.node() else {
            self.broke(format!("an event of {} in an embedded run", ev.who));
            return;
        };
        let inc = ev.incarnation;
        match ev.kind {
            EventKind::Launched { .. } => {
                if std::mem::take(&mut self.wiped) {
                    self.fresh = Some(inc);
                }
                self.rec.append(Event::Launch {
                    node,
                    incarnation: inc,
                    binary: self.binary.clone(),
                });
                self.interp.on_event(now, Input::Node { node, change: NodeChange::Launched });
            }
            EventKind::Hello(h) => {
                let mut h = *h;
                h.pid = 0;
                if !self.hellos.contains(&h) {
                    self.hellos.push(h);
                }
            }
            EventKind::Ready { .. } => {
                if let Some(invoke) = self.upgrade.as_mut().and_then(|u| u.open.take()) {
                    self.rec.append(Event::FaultOp {
                        op: FaultOp {
                            kind: FaultKind(faults::act::UPGRADE.into()),
                            step: FaultStep::Complete { invoke },
                            nodes: vec![node],
                            detail: encode(&inc.0),
                        },
                        scope: Scope::One,
                    });
                }
                self.damage_refusals.0 = 0;
                self.rec.append(Event::Ready { node, incarnation: inc });
                self.interp.on_event(now, Input::Node { node, change: NodeChange::Ready });
            }
            EventKind::Note { kind, detail } => {
                self.rec.append(Event::Note { node: Some(node), kind, detail: Payload(detail) });
            }
            EventKind::Restart { reason } => {
                self.rec.append(Event::Restart { node, incarnation: inc, reason });
            }
            EventKind::Late { session, id, outcome } => {
                let detail = encode(&(inc.0, session.0, id, cut(&outcome)));
                self.rec.append(Event::Note {
                    node: Some(node),
                    kind: "late-reply".into(),
                    detail,
                });
            }
            EventKind::Ended(end) => self.ended(node, inc, &end),
        }
    }
    fn power_loss(&mut self, node: NodeId, inc: Incarnation) {
        let Some(power) = &mut self.power else { return };
        match power.after_kill(inc) {
            None => {}
            Some(Ok((seed, p))) => {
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
            Some(Err(e)) => self.broke(format!("a power loss failed: {e}")),
        }
    }
    fn disk_note(&mut self, note: DiskNote) {
        let inc = |i: u64| Incarnation(u32::try_from(i).unwrap_or(u32::MAX));
        match note {
            DiskNote::Fault(incarnation, key, action) => {
                self.disk_fault(incarnation, key, action);
            }
            DiskNote::Damaged(d) => {
                self.active_damage.insert(d.id);
                self.rec.append(damage_event(NODE, d, None));
            }
            DiskNote::Cleared(incarnation, id) => {
                self.active_damage.remove(&id);
                self.rec.append(Event::DamageCleared {
                    node: NODE,
                    incarnation: inc(incarnation),
                    id,
                });
            }
        }
    }
    fn disk_fault(&mut self, incarnation: u64, key: types::FaultKey, action: disk::policy::Action) {
        use disk::policy::Action;
        let score = match action {
            Action::KillBefore | Action::KillAfter | Action::TornWrite(_) => self
                .disk_kill
                .as_ref()
                .and_then(|k| k.lock().unwrap_or_else(PoisonError::into_inner).score_of(&key))
                .or_else(|| self.replayed_scores.get(&(incarnation, key.clone())).copied()),
            _ => None,
        };
        if action.fails() {
            self.failing.insert(Incarnation(u32::try_from(incarnation).unwrap_or(u32::MAX)));
        }
        self.rec.append(fault_event(NODE, incarnation, key, action, score));
    }
    fn drain_disk_notes(&mut self) {
        while let Some(n) = self.disk_notes.as_mut().and_then(|rx| rx.try_recv().ok()) {
            self.disk_note(n);
        }
    }
    fn damage_between(&mut self, inc: Incarnation) {
        let (Some(b), Some(d)) = (&mut self.between, &self.disk) else { return };
        if !b.after_kill(inc) {
            return;
        }
        d.killed();
        if let Err(e) = d.damage_at_rest() {
            self.broke(format!("damage at rest failed: {e}"));
        }
        self.drain_disk_notes();
    }
    fn ended(&mut self, node: NodeId, inc: Incarnation, end: &target::End) {
        self.recovered = false;
        self.ballast_open(false);
        let last_op = self.disk.as_ref().and_then(|d| d.killed_at());
        self.drain_disk_notes();
        let failure = |rec: &mut Recorder, what: String| {
            rec.append(Event::Note {
                node: Some(node),
                kind: "driver-failure".into(),
                detail: encode(&what),
            });
        };
        let requested = self.causes.lock().unwrap_or_else(PoisonError::into_inner).remove(&inc);
        let disk_anchor = self.disk.as_ref().and_then(|d| d.kill_anchor());
        if let Some((cause, anchor)) = kill_record(end, requested, last_op, disk_anchor) {
            self.rec.append(Event::Kill { node, incarnation: inc, cause, anchor });
        }
        if end.exit.killed_by.is_some() && !self.done && self.window == FaultWindow::Drive {
            self.power_loss(node, inc);
            self.damage_between(inc);
        }
        let mut wipe = false;
        let mut explained = false;
        match &end.ending {
            Ending::Killed { .. } => {}
            Ending::Hung { stage, waited } => {
                let what = if *stage == Stage::Open { "recover" } else { "say hello" };
                self.stop(format!("incarnation {inc} did not {what} within {waited:?}"));
            }
            Ending::Refused { name, .. } => {
                self.rec.append(Event::Refused { node, incarnation: inc, refusal: name.clone() });
                explained = self.failing.contains(&inc) || !self.active_damage.is_empty();
                wipe = self.after_refusal(inc, name);
            }
            Ending::Failed { msg } => {
                failure(&mut self.rec, format!("failed: {msg}"));
                self.stop(format!("the driver failed: {msg}"));
            }
            Ending::Rejected(r) => {
                let what = r.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ");
                failure(&mut self.rec, format!("rejected: {what}"));
                self.stop(format!("the handshake failed: {what}"));
            }
            Ending::Violation { rule, detail } => {
                failure(&mut self.rec, format!("{rule}: {detail}"));
                self.stop(format!("the driver broke {rule}: {detail}"));
            }
            Ending::Crashed { .. } | Ending::Restart { .. } | Ending::Shutdown => {}
        }
        self.rec.append(Event::Note {
            node: Some(node),
            kind: "ending".into(),
            detail: encode(&format!("{:?}", end.ending)),
        });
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
            self.broke(format!("a kill could not be verified: {why}"));
        } else if wipe && !self.done {
            self.wipe(node, inc);
        }
        if !self.done {
            let waiting = self
                .calls
                .iter()
                .filter(|(_, c)| c.client && !c.abandoned)
                .map(|(&id, _)| id)
                .collect();
            self.dying = Some(Dying { since: Instant::now(), waiting, ended: inc, explained });
        }
    }
    fn after_refusal(&mut self, inc: Incarnation, name: &str) -> bool {
        let failing = self.failing.contains(&inc);
        let damaged = !self.active_damage.is_empty();
        if damaged && !failing {
            self.damage_refusals.0 += 1;
        }
        let state = RefusalState {
            failing,
            damaged,
            fresh: self.fresh == Some(inc),
            refused: self.damage_refusals.0,
            allowed: self.damage_refusals.1,
        };
        match after_refusal(state) {
            AfterRefusal::Relaunch => false,
            AfterRefusal::Wipe => true,
            AfterRefusal::Stop => {
                self.stop(format!(
                    "incarnation {inc} refused to open the empty data it was given: {name}"
                ));
                false
            }
        }
    }
    fn wipe(&mut self, node: NodeId, inc: Incarnation) {
        if let Err(e) = self.storage.wipe() {
            self.broke(format!("wiping the node after incarnation {inc} failed: {e}"));
            return;
        }
        self.rec.append(Event::Wipe { node, incarnation: inc });
        self.drain_disk_notes();
        self.damage_refusals.0 = 0;
        self.wiped = true;
    }
    fn maybe_died(&mut self) {
        let Some(d) = &mut self.dying else { return };
        let calls = &self.calls;
        d.waiting.retain(|id| calls.get(id).is_some_and(|c| !c.abandoned));
        if !d.waiting.is_empty() && d.since.elapsed() < DEATH_GRACE {
            return;
        }
        let (ended, explained) = (d.ended, d.explained);
        self.dying = None;
        let now = self.now();
        self.interp
            .on_event(now, Input::Node { node: NODE, change: NodeChange::Died { explained } });
        if self.stopped.is_none() && !self.done {
            self.launch(ended);
        }
    }
    fn fault_window(&mut self, call: &RunCall<W::Intent>) {
        let next = match (self.window, call) {
            (_, RunCall::Kill { why: KillWhy::Heal, .. }) => FaultWindow::Healed,
            (
                FaultWindow::Setup,
                RunCall::Txn { phase: Phase::Drive, .. } | RunCall::Kill { .. },
            ) => FaultWindow::Drive,
            _ => return,
        };
        self.window = next;
        if let Some(d) = &self.disk {
            d.arm(next == FaultWindow::Drive);
        }
    }
    fn dispatch(&mut self, inv: &generators::interp::Invocation<RunCall<W::Intent>>) {
        self.fault_window(&inv.value);
        match &inv.value {
            RunCall::Txn { intent, phase, .. } => {
                self.rec.phase(*phase);
                if *phase == Phase::Recovery {
                    self.recovered = true;
                }
                self.ballast_open(*phase == Phase::Drive);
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
                if *phase == Phase::Drive
                    && let Some(d) = &self.disk
                {
                    d.mark_call(invoke, false);
                }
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
                self.calls.insert(
                    inv.call,
                    Call {
                        invoke,
                        value: inv.value.clone(),
                        client: true,
                        abandoned: false,
                        record: job.record.clone(),
                    },
                );
                if let Some(w) = self.workers.get(inv.worker.0 as usize) {
                    let _ = w.send(job);
                }
            }
            RunCall::Kill { node, why, delay_ns } => {
                if *why == KillWhy::Heal {
                    if let Some(d) = &self.disk {
                        d.take_boundary_now();
                    }
                    self.rec.phase(Phase::Heal);
                    self.ballast_open(false);
                }
                let invoke = self.rec.append(Event::FaultOp {
                    op: FaultOp {
                        kind: FaultKind("kill".into()),
                        step: FaultStep::Invoke,
                        nodes: vec![*node],
                        detail: encode(&KillDetail { why: *why, delay_ns: *delay_ns }),
                    },
                    scope: Scope::One,
                });
                self.calls.insert(
                    inv.call,
                    Call {
                        invoke,
                        value: inv.value.clone(),
                        client: false,
                        abandoned: false,
                        record: Record::default(),
                    },
                );
                let (pool, causes, tx, call, node, why) = (
                    self.pool.clone(),
                    Arc::clone(&self.causes),
                    self.reports.clone(),
                    inv.call,
                    *node,
                    *why,
                );
                tokio::spawn(async move {
                    let detail = match pool.driver(node) {
                        Some(d) if d.ended().is_none() => {
                            causes
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .insert(d.incarnation(), kill_cause(why));
                            let r = d.kill().await;
                            let killed =
                                r.as_ref().is_ok_and(|e| e.exit.killed_by == Some(Killer::Harness));
                            encode(&KillDone {
                                incarnation: Some(d.incarnation().0),
                                pid: Some(d.pid()),
                                killed,
                                error: r.err().map(|e| e.to_string()),
                            })
                        }
                        _ => encode(&KillDone {
                            incarnation: None,
                            pid: None,
                            killed: false,
                            error: None,
                        }),
                    };
                    let _ = tx.send(Report::Fault { call, detail });
                });
            }
            RunCall::Lifecycle { node, call, kill_ns } => {
                let invoke = self.rec.append(Event::FaultOp {
                    op: FaultOp {
                        kind: FaultKind(call.package().into()),
                        step: FaultStep::Invoke,
                        nodes: vec![*node],
                        detail: encode(&LifecycleDetail { call: call.clone(), kill_ns: *kill_ns }),
                    },
                    scope: Scope::One,
                });
                self.calls.insert(
                    inv.call,
                    Call {
                        invoke,
                        value: inv.value.clone(),
                        client: false,
                        abandoned: false,
                        record: Record::default(),
                    },
                );
                if let Some(d) = &self.disk {
                    d.set_phase(match call {
                        NodeCall::Maintain { .. } => types::NodePhase::Maintaining,
                        NodeCall::Shutdown => types::NodePhase::ShuttingDown,
                    });
                }
                let (pool, causes, tx) =
                    (self.pool.clone(), Arc::clone(&self.causes), self.reports.clone());
                let (id, node, call, kill_ns) = (inv.call, *node, call.clone(), *kill_ns);
                tokio::spawn(async move {
                    let detail = lifecycle(&pool, &causes, node, &call, kill_ns).await;
                    let _ = tx.send(Report::Fault { call: id, detail: encode(&detail) });
                });
            }
            RunCall::Verify { node } => {
                let invoke = self.rec.w.next_index();
                self.calls.insert(
                    inv.call,
                    Call {
                        invoke,
                        value: inv.value.clone(),
                        client: false,
                        abandoned: false,
                        record: Record::default(),
                    },
                );
                let (pool, tx, call, node) =
                    (self.pool.clone(), self.reports.clone(), inv.call, *node);
                tokio::spawn(async move {
                    let detail = verify(&pool, node).await;
                    let _ = tx.send(Report::Fault { call, detail: encode(&detail) });
                });
            }
            RunCall::Cut => self.cut_reached(inv),
            RunCall::Fault { .. } | RunCall::HealAll | RunCall::Act { .. } => {
                self.broke("a cluster's fault call in an embedded run".into());
            }
        }
    }
    fn cut_reached(&mut self, inv: &generators::interp::Invocation<RunCall<W::Intent>>) {
        let invoke = self.rec.append(Event::Note {
            node: Some(NODE),
            kind: crate::cut::NOTE.into(),
            detail: encode(&self.cut),
        });
        self.at_point.send_replace(true);
        self.calls.insert(
            inv.call,
            Call {
                invoke,
                value: inv.value.clone(),
                client: false,
                abandoned: false,
                record: Record::default(),
            },
        );
        if let Some(p) = self.pending_cut.take() {
            match (p.disk, &self.disk) {
                (Some(d), Some(disk)) => {
                    let rot = d.rot.is_some();
                    let installed = d.install(disk);
                    if !rot {
                        disk.set_damager(Box::new(NoDamage));
                    }
                    self.disk_kill = installed.disk_kill;
                    self.between = installed.between;
                }
                _ => self.between = None,
            }
            self.power = p.power;
            if let Some(u) = &mut self.upgrade {
                u.replayed = None;
                u.rng = p.upgrade;
            }
        }
        let _ = self.reports.send(Report::Fault { call: inv.call, detail: Payload::default() });
    }
    fn complete(&mut self, c: &Done<RunCall<W::Intent>>) {
        let Some(info) = self.calls.get_mut(&c.call) else { return };
        let invoke = info.invoke;
        if matches!(info.value, RunCall::Txn { phase: Phase::Drive, .. })
            && matches!(c.value, RunCall::Txn { .. })
            && let Some(d) = &self.disk
        {
            d.mark_call(invoke, true);
        }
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
                    error: Some(NODE_DIED.into()),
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
            RunCall::Kill { node, .. } => {
                let detail = self.details.remove(&c.call).unwrap_or_default();
                self.rec.append(Event::FaultOp {
                    op: FaultOp {
                        kind: FaultKind("kill".into()),
                        step: FaultStep::Complete { invoke },
                        nodes: vec![*node],
                        detail,
                    },
                    scope: Scope::One,
                });
                self.calls.remove(&c.call);
            }
            RunCall::Lifecycle { node, call, .. } => {
                let detail = self.details.remove(&c.call).unwrap_or_default();
                self.rec.append(Event::FaultOp {
                    op: FaultOp {
                        kind: FaultKind(call.package().into()),
                        step: FaultStep::Complete { invoke },
                        nodes: vec![*node],
                        detail,
                    },
                    scope: Scope::One,
                });
                self.calls.remove(&c.call);
            }
            RunCall::Verify { node } => {
                let outcome = self.details.remove(&c.call).unwrap_or_default();
                let incarnation =
                    self.pool.driver(*node).map_or(Incarnation(0), |d| d.incarnation());
                self.rec.append(Event::Verify { node: *node, incarnation, outcome });
                self.calls.remove(&c.call);
            }
            RunCall::Cut | RunCall::Fault { .. } | RunCall::HealAll | RunCall::Act { .. } => {
                self.details.remove(&c.call);
                self.calls.remove(&c.call);
            }
        }
    }
    fn on_report(&mut self, r: Report<W::Value>) {
        let now = self.now();
        match r {
            Report::Txn { call, exec } => {
                let Some(info) = self.calls.get(&call) else { return };
                let RunCall::Txn { intent, phase, .. } = &info.value else { return };
                let result = TxnResult { completion: exec.completion(), observed: exec.observed };
                let value = RunCall::Txn {
                    intent: self.w.completed(intent, &exec.value),
                    phase: *phase,
                    result: Some(Arc::new(result.clone())),
                };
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
            }
            Report::Fault { call, detail } => {
                let Some(info) = self.calls.get(&call) else { return };
                let value = info.value.clone();
                let outcome = if took_nothing_down(&value, &detail) {
                    generators::Outcome::Fail
                } else {
                    generators::Outcome::Ok
                };
                self.details.insert(call, detail);
                self.interp.on_event(now, Input::Completed { call, outcome, value });
            }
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
#[derive(serde::Serialize, serde::Deserialize)]
struct KillDetail {
    why: KillWhy,
    delay_ns: u64,
}
struct Upgrade {
    builds: [PathBuf; 2],
    ids: [BinaryId; 2],
    on: usize,
    chance: f64,
    rng: Choices,
    replayed: Option<BTreeMap<u32, usize>>,
    open: Option<u64>,
}
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct UpgradeDetail {
    pub(crate) incarnation: u32,
    pub(crate) build: usize,
    pub(crate) from: String,
    pub(crate) to: String,
}
pub(crate) fn target_binary(spec: &target::TargetSpec) -> BinaryId {
    match &spec.cluster {
        Some(c) => binary_id(&c.server.command),
        None => binary_id(&spec.client.driver),
    }
}
pub(crate) fn binary_id(path: &Path) -> BinaryId {
    use std::hash::{Hash, Hasher};
    let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    match std::fs::read(path) {
        Ok(bytes) => {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            bytes.hash(&mut h);
            BinaryId(format!("{name}@{:016x}", h.finish()))
        }
        Err(_) => BinaryId(name),
    }
}
const LIFECYCLE_DEADLINE: Duration = Duration::from_secs(30);
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct LifecycleDetail {
    pub(crate) call: NodeCall,
    pub(crate) kill_ns: Option<u64>,
}
fn took_nothing_down<I>(call: &RunCall<I>, detail: &Payload) -> bool {
    match call {
        RunCall::Kill { why, .. } if *why != KillWhy::Heal => {
            detail.decode::<KillDone>().is_ok_and(|d| !d.killed)
        }
        RunCall::Lifecycle { call, kill_ns, .. }
            if *call == NodeCall::Shutdown || kill_ns.is_some() =>
        {
            detail
                .decode::<LifecycleDone>()
                .is_ok_and(|d| !(d.killed || (*call == NodeCall::Shutdown && d.ok)))
        }
        _ => false,
    }
}
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct LifecycleDone {
    pub(crate) incarnation: Option<u32>,
    pub(crate) ok: bool,
    pub(crate) killed: bool,
    pub(crate) error: Option<String>,
}
async fn lifecycle(
    pool: &ClientPool,
    causes: &Mutex<BTreeMap<Incarnation, KillCause>>,
    node: NodeId,
    call: &NodeCall,
    kill_ns: Option<u64>,
) -> LifecycleDone {
    let Some(d) = pool.driver(node).filter(|d| d.ended().is_none()) else {
        return LifecycleDone {
            error: Some("no incarnation serving".into()),
            ..Default::default()
        };
    };
    let incarnation = Some(d.incarnation().0);
    let work = async {
        match call {
            NodeCall::Maintain { action } => {
                let c = wire::Control::Maintain { name: action.clone() };
                match d.control(c, LIFECYCLE_DEADLINE).await {
                    Ok(wire::Outcome::Ok { .. }) => Ok(()),
                    Ok(o) => Err(format!("{o:?}")),
                    Err(e) => Err(e.to_string()),
                }
            }
            NodeCall::Shutdown => {
                d.shutdown(LIFECYCLE_DEADLINE).await.map(|_| ()).map_err(|e| e.to_string())
            }
        }
    };
    let (_cancel, cancelled) = std::sync::mpsc::channel::<()>();
    let timer = async move {
        let fired = match kill_ns {
            Some(ns) => tokio::task::spawn_blocking(move || {
                elapsed_uncancelled(&cancelled, Duration::from_nanos(ns))
            })
            .await
            .unwrap_or(false),
            None => false,
        };
        if !fired {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        r = work => LifecycleDone { incarnation, ok : r.is_ok(), killed : false, error :
        r.err() }, () = timer => { causes.lock().unwrap_or_else(PoisonError::into_inner)
        .insert(d.incarnation(), call.cause()); let r = d.kill(). await; let killed = r
        .as_ref().is_ok_and(| e | e.exit.killed_by == Some(Killer::Harness));
        LifecycleDone { incarnation, ok : false, killed, error : r.err().map(| e | e
        .to_string()) } }
    }
}
fn elapsed_uncancelled(cancelled: &std::sync::mpsc::Receiver<()>, d: Duration) -> bool {
    matches!(cancelled.recv_timeout(d), Err(std::sync::mpsc::RecvTimeoutError::Timeout))
}
#[derive(serde::Serialize, serde::Deserialize)]
struct KillDone {
    incarnation: Option<u32>,
    pid: Option<u32>,
    killed: bool,
    error: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VerifyDetail {
    pub rows: u64,
    pub outcome: String,
}
pub(crate) async fn verify(pool: &ClientPool, node: NodeId) -> VerifyDetail {
    let mut rows = 0u64;
    let mut after = None;
    loop {
        let r = pool
            .control(
                node,
                Control::Verify { page: 256, after: after.clone() },
                Duration::from_secs(60),
            )
            .await;
        match r {
            Ok(wire::Outcome::Ok { answer: Answer::Page { rows: got, next } }) => {
                rows += got.len() as u64;
                match next {
                    Some(n) => after = Some(n),
                    None => {
                        return VerifyDetail { rows, outcome: "ok".into() };
                    }
                }
            }
            Ok(wire::Outcome::Ok { .. }) => {
                return VerifyDetail { rows, outcome: "bad-answer".into() };
            }
            Ok(wire::Outcome::Err(refusal)) => {
                return VerifyDetail { rows, outcome: refusal.name };
            }
            Err(e) => {
                return VerifyDetail { rows, outcome: format!("error: {e}") };
            }
        }
    }
}
async fn worker<W: Workload>(
    w: W,
    pool: ClientPool,
    me: WorkerId,
    mut jobs: mpsc::UnboundedReceiver<Job<W::Intent>>,
    reports: mpsc::UnboundedSender<Report<W::Value>>,
    log: WireLog,
) {
    while let Some(job) = jobs.recv().await {
        let mut session =
            PoolSession::new(pool.clone(), me, job.deadline, log.clone(), job.record.clone());
        let mut cancel = job.cancel;
        tokio::select! {
            exec = w.execute(& mut session, job.txn, & job.intent) => { let _ = reports
            .send(Report::Txn { call : job.call, exec }); } Ok(()) = & mut cancel => {}
        }
    }
}
pub enum Drive {
    Workload,
    Given { plan: Box<crate::replay::Plan> },
    Child(Box<Child>),
    Cut(Box<crate::cut::Cut>),
}
#[derive(Debug, Clone)]
pub struct Child {
    pub prefix: Vec<Entry>,
    pub image: PathBuf,
    pub parent: crate::manifest::Parent,
    pub sweep: Option<Sweep>,
    pub own: Option<Own>,
}
#[derive(Debug, Clone)]
pub enum Own {
    Drawn { made: Vec<history::Bytes>, drive_ns: generators::Nanos },
    Recorded(Box<crate::replay::Plan>),
}
pub fn child_packages(cfg: &RunConfig) -> RunConfig {
    let mut own = cfg.clone();
    own.power = None;
    own.rot = None;
    own.maintain = None;
    own.shutdown = None;
    own.upgrade = None;
    own
}
#[derive(Debug, Clone)]
pub enum Sweep {
    Damage,
    Recorded(Box<crate::replay::Recorded>),
}
impl Child {
    fn next_incarnation(&self) -> Incarnation {
        let last = self
            .prefix
            .iter()
            .filter_map(|e| match &e.event {
                Event::Launch { incarnation, .. } => Some(incarnation.0),
                _ => None,
            })
            .max();
        Incarnation(last.map_or(0, |l| l + 1))
    }
}
pub async fn run(
    cfg: &RunConfig,
    seed: u64,
    dir: &Path,
    launcher: &Launcher,
    drive: Drive,
) -> Result<Ran, String> {
    match &cfg.workload {
        WorkloadConfig::ListAppend(c) => {
            run_as::<ListAppend>(c.clone(), cfg, seed, dir, launcher, drive).await
        }
        WorkloadConfig::Register(c) => {
            run_as::<Register>(c.clone(), cfg, seed, dir, launcher, drive).await
        }
        WorkloadConfig::Timestamps(c) => {
            run_as::<workloads::Timestamps>(c.clone(), cfg, seed, dir, launcher, drive).await
        }
        WorkloadConfig::Ranges(c) => {
            run_as::<workloads::Ranges>(c.clone(), cfg, seed, dir, launcher, drive).await
        }
        WorkloadConfig::Bank(c) => {
            run_as::<workloads::Bank>(c.clone(), cfg, seed, dir, launcher, drive).await
        }
        WorkloadConfig::Internal(c) => {
            run_as::<workloads::Internal>(c.clone(), cfg, seed, dir, launcher, drive).await
        }
        WorkloadConfig::Model(c) => {
            run_as::<workloads::ModelWorkload>(c.clone(), cfg, seed, dir, launcher, drive).await
        }
        WorkloadConfig::Probes(c) => {
            run_as::<workloads::Probes>(c.clone(), cfg, seed, dir, launcher, drive).await
        }
        WorkloadConfig::Acks(c) => {
            run_as::<workloads::Acks>(c.clone(), cfg, seed, dir, launcher, drive).await
        }
    }
}
async fn run_as<W: Workload + Clone>(
    wcfg: W::Config,
    cfg: &RunConfig,
    seed: u64,
    dir: &Path,
    launcher: &Launcher,
    drive: Drive,
) -> Result<Ran, String> {
    if cfg.spec.cluster.is_some() {
        #[cfg(target_os = "linux")]
        return crate::cluster::run_as::<W>(wcfg, cfg, seed, dir, launcher, drive).await;
        #[cfg(not(target_os = "linux"))]
        return Err("cluster runs need Linux (the lab and the servers' namespaces)".into());
    }
    embedded::<W>(wcfg, cfg, seed, dir, launcher, drive).await
}
async fn embedded<W: Workload + Clone>(
    wcfg: W::Config,
    cfg: &RunConfig,
    seed: u64,
    dir: &Path,
    launcher: &Launcher,
    drive: Drive,
) -> Result<Ran, String> {
    let io = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(dir.join("nodes/0")).map_err(io)?;
    std::fs::create_dir_all(dir.join("clients/0")).map_err(io)?;
    let child = match &drive {
        Drive::Child(c) => Some((**c).clone()),
        _ => None,
    };
    let after = child.as_ref().and_then(|c| c.prefix.last()).map_or(0, |e| e.time_ns + 1);
    let t0 = Instant::now().checked_sub(Duration::from_nanos(after)).unwrap_or_else(Instant::now);
    let mut w = Writer::create(dir.join("history.wh")).map_err(|e| e.to_string())?;
    if let Some(c) = &child {
        for e in &c.prefix {
            w.append(e).map_err(|e| format!("the child's prefix: {e}"))?;
        }
    }
    let mut rec = Recorder { w, t0, phase: None, error: None };
    let drawn_run = matches!(drive, Drive::Workload);
    let (root, regeneration) = run_root(cfg, drawn_run, seed);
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
        workers: cfg.workers(),
        mode: String::new(),
        analysis: None,
        contract: None,
        hello: Vec::new(),
        swarm: None,
        parent: child.as_ref().map(|c| c.parent.clone()),
        guided: None,
        regenerated: regenerate_note(regeneration.as_ref()),
        pruned: None,
        cut: match &drive {
            Drive::Cut(c) => Some(c.record.clone()),
            _ => None,
        },
    };
    if let Drive::Cut(c) = &drive {
        rec.append(Event::Decision {
            stream: StreamName(crate::cut::STREAM.into()),
            value: DecisionValue::Data(encode(&c.record)),
        });
    }
    manifest.write(dir)?;
    let plan =
        LaunchPlan::new(&cfg.spec, engine, Capabilities::default(), cfg.buggify.clone(), seed);
    let binary = binary_id(&plan.driver);
    let plan_driver = plan.driver.clone();
    if let Some(c) = &child {
        if cfg.disk.is_none() {
            return Err("a child run needs a [disk]: its image is a crashed disk's".into());
        }
        disk::serve::copy_tree(&c.image, &dir.join("nodes/0/backing"))
            .map_err(|e| format!("the child's image: {e}"))?;
    }
    let (storage, disk) = storage(cfg, dir, &root)?;
    if cfg.boundaries {
        let Some(d) = &disk else {
            return Err("a segment's sync boundaries need a [disk]".into());
        };
        d.take_boundaries(dir.join("boundaries"));
    }
    let mut node = Node::with_storage(NODE, storage.clone(), dir.join("nodes/0/incarnations"));
    if let Some(c) = &child {
        node = node.starting_at(c.next_incarnation());
        if let Some(d) = &disk {
            d.continue_at(u64::from(c.next_incarnation().0));
        }
    }
    let mut swept: Option<Packages> = None;
    let drawn_own = child.as_ref().is_some_and(|c| matches!(c.own, Some(Own::Drawn { .. })));
    if let Some(c) = child.as_ref().filter(|c| c.sweep.is_some() || drawn_own) {
        let Some(d) = disk.as_deref() else {
            return Err("a sweep's child needs a [disk]".into());
        };
        let Some(contract) = cfg.spec.contract.clone() else {
            return Err("a sweep's child needs its contract given (the segment's)".into());
        };
        swept = Some(match &c.sweep {
            None => {
                let own = gated(&child_packages(cfg), &contract);
                let stream = root.fork(&crate::fanout::child_stream(c.parent.child));
                drawn_packages(&own, &contract, Some(d), &storage, &stream, dir)
            }
            Some(sweep) => sweep_packages(cfg, &contract, sweep, d, &storage, &root, dir)?,
        });
        d.arm(true);
    }
    let pool = ClientPool::new(launcher.clone(), plan, vec![node]);
    let mut events = pool.take_events().ok_or("the pool's events were taken")?;
    let (launch_tx, mut launch_rx) = mpsc::unbounded_channel();
    {
        let (pool, tx) = (pool.clone(), launch_tx.clone());
        tokio::spawn(async move {
            let _ = tx.send(pool.launch(NODE).await.map(|_| ()));
        });
    }
    let mut early = Vec::new();
    let hello = loop {
        tokio::select! {
            ev = events.recv() => { let ev = ev.ok_or("the pool closed") ?; match & ev
            .kind { EventKind::Hello(h) => { let h = (** h).clone(); early.push(ev);
            break h; } EventKind::Ended(end) => { return
            Err(format!("the driver ended before its hello: {:?}", end.ending)); } _ =>
            early.push(ev), } } Some(Err(e)) = launch_rx.recv() => return Err(e
            .to_string()),
        }
    };
    if let Err(e) = target::within_declared(&pool.plan().engine, &hello.option_ranges) {
        pool.close().await;
        return Err(e);
    }
    let w = W::new(wcfg, &hello.capabilities).map_err(|e| e.to_string())?;
    let lacks = hello.capabilities.lacks(&w.needs());
    if !lacks.is_empty() {
        pool.close().await;
        return Err(format!("the driver lacks what {} needs: {lacks:?}", W::NAME));
    }
    let contract = cfg.spec.contract.clone().unwrap_or_else(|| hello.contract.clone());
    if !judged(&contract, FaultClass::Kill) {
        pool.close().await;
        return Err(
            "the contract has no kill clause for one node: the harness kills the store at the \
             heal, so no window of the run could be judged"
                .into(),
        );
    }
    manifest.mode = w.contract_mode();
    manifest.analysis = Some(w.analysis());
    manifest.contract = Some(contract.clone());
    let clients = cfg.workers();
    let replaying = match &drive {
        Drive::Given { .. } => true,
        Drive::Child(c) => matches!(c.own, Some(Own::Recorded(_))),
        Drive::Workload | Drive::Cut(_) => false,
    };
    if child.is_some() && !w.setup().is_empty() {
        pool.close().await;
        return Err(format!(
            "a child run of {} is not served yet: its setup is its parent's, and the composer \
             would run it again",
            W::NAME
        ));
    }
    let replayed_builds = match &drive {
        Drive::Given { plan } => Some(plan.builds.clone()),
        Drive::Cut(c) => Some(c.plan.builds.clone()),
        Drive::Workload | Drive::Child(_) => None,
    };
    let recorded_ballast = match &drive {
        Drive::Given { plan } => Some(plan.ballast.clone()),
        Drive::Cut(c) => Some(c.plan.ballast.clone()),
        Drive::Workload | Drive::Child(_) => None,
    };
    let fresh = match &drive {
        Drive::Cut(c) => Some(root.fork(&c.record.stream)),
        _ => None,
    };
    let cut_draw = match &drive {
        Drive::Cut(c) => Some(c.record.draw.clone()),
        _ => None,
    };
    let swarmed = match cut_draw {
        Some(d) => d.map(|d| (crate::swarm::apply(cfg, &d), d)),
        None => (cfg.swarm && !replaying).then(|| match &cfg.guided {
            Some(g) => (crate::swarm::apply(cfg, &g.draw), g.draw.clone()),
            None => crate::swarm::draw(cfg, &mut Choices::live(root.fork(crate::swarm::STREAM))),
        }),
    };
    manifest.guided = cfg.guided.clone().filter(|_| !replaying && fresh.is_none());
    if let Some((_, d)) = &swarmed {
        rec.append(Event::Decision {
            stream: history::StreamName(crate::swarm::STREAM.into()),
            value: DecisionValue::Data(encode(d)),
        });
        manifest.swarm = Some(d.clone());
    }
    let gated_cfg = gated(swarmed.as_ref().map_or(cfg, |(c, _)| c), &contract);
    let run_cfg = &gated_cfg;
    let mut dormant: Option<(Option<KillGen>, Vec<NodeCallGen>)> = None;
    let mut pending_cut: Option<CutPackages> = None;
    let (drive, kills, calls, packages) = match drive {
        Drive::Cut(c) => {
            let c = *c;
            let Some(fresh) = fresh.clone() else {
                pool.close().await;
                return Err("a cut run with no stream of its own".into());
            };
            let refusals = cfg.rot.as_ref().map_or(0, |r| r.refusals);
            let wr = w.clone();
            let rebase: crate::replay::Rebase<W::Intent> =
                Arc::new(move |i: &W::Intent, last: Option<&W::Intent>| wr.replayed(i, last));
            let made: Result<Vec<W::Intent>, String> = c
                .made
                .iter()
                .map(|b| {
                    ciborium::from_reader::<W::Intent, _>(b.as_slice())
                        .map_err(|e| format!("a kept intent is not this workload's: {e}"))
                })
                .collect();
            let made = match made {
                Ok(m) => m,
                Err(e) => {
                    pool.close().await;
                    return Err(e);
                }
            };
            let suffix = if c.record.has_suffix() {
                let Some(g) = w.resumed(clients, &made) else {
                    pool.close().await;
                    return Err(format!(
                        "{} cannot carry its generator's state across a cut (or the kept intents \
                         are not a sequence its generator draws): a cut of it is not served",
                        W::NAME
                    ));
                };
                let g = lift(g);
                let rem = c.record.remaining_ns;
                Some(match c.record.remaining_txns {
                    Some(n) => time_limit(rem, generators::limit(n, g)).boxed(),
                    None => time_limit(rem, g).boxed(),
                })
            } else {
                None
            };
            let prefix = match crate::replay::ReplayGen::<W::Intent>::new(&c.plan) {
                Ok(g) => g.rebased(rebase),
                Err(e) => {
                    pool.close().await;
                    return Err(e);
                }
            };
            let drive = crate::cut::CutGen::new(prefix, c.marker, suffix).boxed();
            let kills = run_cfg.kill.map(|k| KillGen::new(k, fresh.fork("faults")));
            let calls = match lifecycle_calls(run_cfg, &hello, &fresh) {
                Ok(c) => c,
                Err(why) => {
                    pool.close().await;
                    return Err(why);
                }
            };
            dormant = Some((kills, calls));
            pending_cut = Some(CutPackages {
                disk: disk.as_ref().map(|_| drawn_disk(run_cfg, &contract, &fresh)),
                power: drawn_power(run_cfg, &storage, &fresh, dir),
                upgrade: Choices::live(fresh.fork("faults/upgrade")),
            });
            match recorded_packages(c.plan.recorded, disk.as_deref(), &storage, refusals) {
                Ok(p) => (drive, None, Vec::new(), p),
                Err(e) => {
                    pool.close().await;
                    return Err(e);
                }
            }
        }
        Drive::Given { plan } => {
            let plan = *plan;
            let refusals = cfg.rot.as_ref().map_or(0, |r| r.refusals);
            let wr = w.clone();
            let rebase: crate::replay::Rebase<W::Intent> =
                Arc::new(move |i: &W::Intent, last: Option<&W::Intent>| wr.replayed(i, last));
            let drive = match crate::replay::ReplayGen::<W::Intent>::new(&plan) {
                Ok(g) => g.rebased(rebase).boxed(),
                Err(e) => {
                    pool.close().await;
                    return Err(e);
                }
            };
            match recorded_packages(plan.recorded, disk.as_deref(), &storage, refusals) {
                Ok(p) => (drive, None, Vec::new(), p),
                Err(e) => {
                    pool.close().await;
                    return Err(e);
                }
            }
        }
        Drive::Child(c) if c.own.is_some() => {
            let Some(packages) = swept.take() else {
                pool.close().await;
                return Err("a child's own drive with no packages installed".into());
            };
            let wr = w.clone();
            let rebase: crate::replay::Rebase<W::Intent> =
                Arc::new(move |i: &W::Intent, last: Option<&W::Intent>| wr.replayed(i, last));
            match c.own.clone() {
                Some(Own::Drawn { made, drive_ns }) => {
                    let made: Result<Vec<W::Intent>, String> = made
                        .iter()
                        .map(|b| {
                            ciborium::from_reader::<W::Intent, _>(b.0.as_slice()).map_err(|e| {
                                format!("a parent's intent is not this workload's: {e}")
                            })
                        })
                        .collect();
                    let resumed = made.map(|m| w.resumed(clients, &m));
                    let g = match resumed {
                        Ok(Some(g)) => time_limit(drive_ns, lift(g)).boxed(),
                        Ok(None) => {
                            pool.close().await;
                            return Err(format!(
                                "{} cannot carry its generator's state across a crash: a child \
                                 drive of it is not served",
                                W::NAME
                            ));
                        }
                        Err(e) => {
                            pool.close().await;
                            return Err(e);
                        }
                    };
                    let stream = root.fork(&crate::fanout::child_stream(c.parent.child));
                    let kills = run_cfg.kill.map(|k| KillGen::new(k, stream.fork("faults")));
                    (g, kills, Vec::new(), packages)
                }
                Some(Own::Recorded(plan)) => {
                    let g = match crate::replay::ReplayGen::<W::Intent>::new(&plan) {
                        Ok(g) => g.rebased(rebase).boxed(),
                        Err(e) => {
                            pool.close().await;
                            return Err(e);
                        }
                    };
                    (g, None, Vec::new(), packages)
                }
                None => {
                    pool.close().await;
                    return Err("a child's own drive went missing".into());
                }
            }
        }
        Drive::Child(_) => {
            let mut own = run_cfg.clone();
            own.kill = None;
            own.power = None;
            own.disk_kill = None;
            own.io_error = None;
            own.disk_full = None;
            own.rot = None;
            own.maintain = None;
            own.shutdown = None;
            own.upgrade = None;
            if let Some(d) = &mut own.disk {
                d.capacity = None;
            }
            let packages = match swept.take() {
                Some(p) => p,
                None => drawn_packages(&own, &contract, disk.as_deref(), &storage, &root, dir),
            };
            let g = generators::limit(0, lift(w.generator(clients))).boxed();
            (g, None, Vec::new(), packages)
        }
        Drive::Workload => {
            let packages =
                drawn_packages(run_cfg, &contract, disk.as_deref(), &storage, &root, dir);
            let g = match cfg.schedule.drive_txns {
                Some(n) => {
                    time_limit(cfg.schedule.drive, generators::limit(n, lift(w.generator(clients))))
                        .boxed()
                }
                None => time_limit(cfg.schedule.drive, lift(w.generator(clients))).boxed(),
            };
            let kills = run_cfg.kill.map(|k| KillGen::new(k, root.fork("faults")));
            let calls = match lifecycle_calls(run_cfg, &hello, &root) {
                Ok(c) => c,
                Err(why) => {
                    pool.close().await;
                    return Err(why);
                }
            };
            (g, kills, calls, packages)
        }
    };
    let Packages {
        power,
        disk_notes,
        disk_kill,
        replayed,
        between,
        refusals,
        replayed_damage,
        replayed_scores,
    } = packages;
    let settings = Settings {
        incarnations: if replaying { u32::MAX } else { cfg.schedule.incarnations },
        max_events: if replaying { u64::MAX } else { cfg.schedule.max_events },
        max_vacuous: cfg.schedule.max_vacuous,
        progress: contract.progress.map(nanos),
        verify: cfg.schedule.verify
            && hello.capabilities.controls.contains(&wire::ControlKind::Verify),
        defer: cfg.defer,
    };
    let mut composer = Composer::new(w.clone(), settings, drive, kills, calls);
    if let Some((k, c)) = dormant {
        composer = composer.cut(k, c);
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
    let own_stream = child
        .as_ref()
        .filter(|c| matches!(c.own, Some(Own::Drawn { .. })))
        .map(|c| root.fork(&crate::fanout::child_stream(c.parent.child)));
    let interp = Interpreter::new(
        composer,
        Topology::embedded(1),
        clients,
        generator_choices(fresh.as_ref().or(own_stream.as_ref()).unwrap_or(&root)),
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
    let log = WireLog::create(&dir.join("clients/0/wire.log"), t0).map_err(io)?;
    let (reports, mut reports_rx) = mpsc::unbounded_channel();
    let mut workers = Vec::new();
    for i in 0..clients {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(worker(
            w.clone(),
            pool.clone(),
            WorkerId(i),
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
            recorded: recorded_ballast.as_deref(),
            fresh: fresh.as_ref(),
            at_point: Some(at_point_rx.clone()),
            root: &root,
            first: clients,
            pool: pool.clone(),
            log: log.clone(),
            deadline: Duration::from_nanos(within),
        };
        crate::ballast::start(b, &w, &at, &ballast_tx, |_| None)
    });
    let mut sh = Shell {
        w: w.clone(),
        t0,
        rec,
        interp,
        pool: pool.clone(),
        binary: binary.clone(),
        upgrade: run_cfg.upgrade.as_ref().map(|u| Upgrade {
            builds: [plan_driver.clone(), u.driver.clone()],
            ids: [binary.clone(), binary_id(&u.driver)],
            on: 0,
            chance: u.chance,
            rng: Choices::live(root.fork("faults/upgrade")),
            replayed: replayed_builds.clone(),
            open: None,
        }),
        deadline_ns: within,
        calls: BTreeMap::new(),
        cancels: BTreeMap::new(),
        details: BTreeMap::new(),
        workers,
        reports,
        launches: launch_tx,
        causes: Arc::new(Mutex::new(BTreeMap::new())),
        dying: None,
        stopped: None,
        done: false,
        hellos: Vec::new(),
        power,
        disk: disk.clone(),
        disk_notes,
        disk_kill,
        replayed_scores,
        replayed,
        between,
        active_damage: std::collections::BTreeSet::new(),
        damage_refusals: (0, refusals),
        failing: std::collections::BTreeSet::new(),
        window: FaultWindow::Setup,
        storage: storage.clone(),
        wiped: false,
        fresh: None,
        ballast: hub,
        recovered: false,
        pending_cut,
        at_point,
        cut: manifest.cut.clone(),
    };
    for ev in early {
        sh.on_pool(ev);
    }
    let far = Instant::now() + Duration::from_secs(365 * 24 * 3600);
    while let Some(wake) = sh.drain() {
        if sh.dying.is_some() {
            sh.maybe_died();
            if sh.dying.is_none() {
                continue;
            }
        }
        if sh.stopped.is_some() || sh.rec.error.is_some() {
            break;
        }
        let at = wake.map_or(far, |t| t0 + Duration::from_nanos(t));
        let grace = sh.dying.as_ref().map_or(far, |d| d.since + DEATH_GRACE);
        tokio::select! {
            ev = events.recv() => match ev { Some(ev) => sh.on_pool(ev), None => { sh
            .broke("the pool closed".into()); } }, Some(r) = reports_rx.recv() => sh
            .on_report(r), Some(m) = ballast_rx.recv() => { if let Some(h) = & mut sh
            .ballast { h.on_msg(& mut sh.rec, m); } } Some(n) = next_note(& mut sh
            .disk_notes) => sh.disk_note(n), Some(r) = launch_rx.recv() => { if let Err(e
            @ (target::LaunchError::Spawn(_) | target::LaunchError::Running { .. })) = r
            { sh.stop(e.to_string()); } } () = tokio::time::sleep_until(at) => {} () =
            tokio::time::sleep_until(grace) => {}
        }
    }
    sh.ballast_open(false);
    sh.done = true;
    drop(ballast_tx);
    if let Some(d) = pool.driver(NODE)
        && d.ended().is_none()
    {
        sh.causes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(d.incarnation(), KillCause::Other("end-of-run".into()));
        let _ = d.kill().await;
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(10), events.recv()).await
        {
            let last = matches!(ev.kind, EventKind::Ended(_)) && ev.incarnation == d.incarnation();
            sh.on_pool(ev);
            if last {
                break;
            }
        }
    }
    while let Ok(ev) = events.try_recv() {
        sh.on_pool(ev);
    }
    sh.drain_disk_notes();
    let storage = sh.storage.clone();
    let ended = tokio::task::spawn_blocking(move || storage.end()).await;
    if let Some(p) = &sh.replayed {
        let matches = p.lock().unwrap_or_else(PoisonError::into_inner).matches();
        sh.rec.append(Event::Note {
            node: Some(NODE),
            kind: crate::replay::FAULT_MATCHES.into(),
            detail: encode(&matches),
        });
    }
    if let Some(r) = &replayed_damage {
        let matches = r.lock().unwrap_or_else(PoisonError::into_inner).matches();
        sh.rec.append(Event::Note {
            node: Some(NODE),
            kind: crate::replay::DAMAGE_MATCHES.into(),
            detail: encode(&matches),
        });
    }
    log.flush();
    if let Some(e) = write_regenerated(regeneration.as_ref(), manifest.regenerated.as_mut(), dir) {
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
    match ended {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(format!("the disk failed: {e}")),
        Err(e) => return Err(format!("the disk's end: {e}")),
    }
    let mut ran = Stop::ran(sh.stopped)?;
    if let Some(d) = disk.as_ref().filter(|_| cfg.boundaries) {
        let t0 = sh.rec.t0.into_std();
        let ns = |at: std::time::Instant| {
            u64::try_from(at.saturating_duration_since(t0).as_nanos()).unwrap_or(u64::MAX)
        };
        ran.boundaries = d.boundaries().into_iter().map(|b| (ns(b.at), b)).collect();
    }
    Ok(ran)
}
fn disk_policies(
    cfg: &RunConfig,
    contract: &types::Contract,
    disk: &disk::serve::Disk,
    root: &Stream,
) -> DiskPackages {
    let drawn = drawn_disk(cfg, contract, root);
    if drawn.is_empty() {
        disk.set_capacity(drawn.capacity);
        return DiskPackages::default();
    }
    let (tx, rx) = mpsc::unbounded_channel();
    disk.set_observer(Box::new(FaultChannel(tx)));
    let mut d = drawn.install(disk);
    d.notes = Some(rx);
    d
}
struct DrawnDisk {
    stack: disk::policy::Stack,
    kill: Option<Arc<Mutex<faults::disk_kill::DiskKill>>>,
    rot: Option<(Arc<Mutex<RotPackage>>, u32)>,
    capacity: Option<u64>,
    any: bool,
}
impl DrawnDisk {
    fn is_empty(&self) -> bool {
        !self.any && self.capacity.is_none()
    }
    fn install(self, disk: &disk::serve::Disk) -> DiskPackages {
        disk.set_capacity(self.capacity);
        if let Some((r, _)) = &self.rot {
            disk.set_damager(Box::new(disk::rot::SharedDamager(r.clone())));
        }
        disk.set_policy(Box::new(self.stack));
        let (between, refusals) = match self.rot {
            Some((r, refusals)) => (Some(Box::new(DrawnRot(r)) as Box<dyn Between>), refusals),
            None => (None, 0),
        };
        DiskPackages { notes: None, disk_kill: self.kill, between, refusals }
    }
}
fn drawn_disk(cfg: &RunConfig, contract: &types::Contract, root: &Stream) -> DrawnDisk {
    let mut stack = disk::policy::Stack::new();
    let kill = cfg.disk_kill.clone().map(|k| {
        Arc::new(Mutex::new(faults::disk_kill::DiskKill::new(k, root.fork("faults/disk-kill"))))
    });
    if let Some(k) = &kill {
        stack = stack.with(disk::policy::Shared(k.clone()));
    }
    let io = cfg.io_error;
    if let Some(io) = io {
        stack = stack.with(faults::io_error::IoError::new(io, root.fork("faults/io-error")));
    }
    let rot = cfg.rot.as_ref().and_then(|r| {
        let p = RotPackage::new(r.package.clone(), contract, root.fork("faults/rot"));
        (!p.kinds().is_empty()).then(|| (Arc::new(Mutex::new(p)), r.refusals))
    });
    if let Some((r, _)) = &rot {
        stack = stack.with(disk::policy::Shared(r.clone()));
    }
    let full = cfg.disk_full;
    if let Some(f) = full {
        stack = stack.with(faults::disk_full::DiskFull::new(f, root.fork("faults/disk-full")));
    }
    let capacity = cfg.disk.and_then(|d| d.capacity);
    let any = kill.is_some() || io.is_some() || rot.is_some() || full.is_some();
    DrawnDisk { stack, kill, rot, capacity, any }
}
fn judged(contract: &types::Contract, class: FaultClass) -> bool {
    contract.combined(&[class], 1, 1).is_some()
}
fn gated(cfg: &RunConfig, contract: &types::Contract) -> RunConfig {
    let mut c = cfg.clone();
    if !judged(contract, FaultClass::Kill) {
        c.kill = None;
        c.disk_kill = None;
        if let Some(m) = &mut c.maintain {
            m.schedule.kill = 0.0;
        }
        if let Some(s) = &mut c.shutdown {
            s.kill = 0.0;
        }
    }
    if !judged(contract, FaultClass::PowerLoss) {
        c.power = None;
    }
    if !judged(contract, FaultClass::IoError) {
        c.io_error = None;
    }
    if !judged(contract, FaultClass::DiskFull) {
        c.disk_full = None;
        if let Some(d) = &mut c.disk {
            d.capacity = None;
        }
    }
    c
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RefusalState {
    failing: bool,
    damaged: bool,
    fresh: bool,
    refused: u32,
    allowed: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterRefusal {
    Relaunch,
    Wipe,
    Stop,
}
fn after_refusal(s: RefusalState) -> AfterRefusal {
    if s.failing {
        AfterRefusal::Relaunch
    } else if s.damaged {
        if s.refused >= s.allowed { AfterRefusal::Wipe } else { AfterRefusal::Relaunch }
    } else if s.fresh {
        AfterRefusal::Stop
    } else {
        AfterRefusal::Wipe
    }
}
#[derive(Default)]
struct DiskPackages {
    notes: Option<mpsc::UnboundedReceiver<DiskNote>>,
    disk_kill: Option<Arc<Mutex<faults::disk_kill::DiskKill>>>,
    between: Option<Box<dyn Between>>,
    refusals: u32,
}
#[derive(Default)]
pub(crate) struct Packages {
    power: Option<Box<dyn PowerPackage>>,
    disk_notes: Option<mpsc::UnboundedReceiver<DiskNote>>,
    disk_kill: Option<Arc<Mutex<faults::disk_kill::DiskKill>>>,
    replayed: Option<Arc<Mutex<disk::policy::ByIncarnation>>>,
    between: Option<Box<dyn Between>>,
    refusals: u32,
    replayed_damage: Option<Arc<Mutex<RecordedRot>>>,
    replayed_scores: BTreeMap<(u64, types::FaultKey), u32>,
}
pub(crate) fn sweep_packages(
    cfg: &RunConfig,
    contract: &types::Contract,
    sweep: &Sweep,
    d: &disk::serve::Disk,
    storage: &Arc<dyn target::storage::Storage>,
    root: &Stream,
    dir: &Path,
) -> Result<Packages, String> {
    match sweep {
        Sweep::Recorded(recorded) => {
            let refusals = cfg.rot.as_ref().map_or(0, |r| r.refusals);
            recorded_packages((**recorded).clone(), Some(d), storage, refusals)
        }
        Sweep::Damage => {
            let mut own = cfg.clone();
            own.kill = None;
            own.power = None;
            own.disk_kill = None;
            own.io_error = None;
            own.disk_full = None;
            own.maintain = None;
            own.shutdown = None;
            own.upgrade = None;
            let stream = sweep_stream(root, cfg.rot.as_ref().map(|r| &r.package));
            Ok(drawn_packages(&own, contract, Some(d), storage, &stream, dir))
        }
    }
}
#[must_use]
pub fn sweep_stream(root: &Stream, package: Option<&faults::rot::RotConfig>) -> Stream {
    let what = package.map_or_else(String::new, |p| serde_json::to_string(p).unwrap_or_default());
    root.fork("sweep-damage").fork(&what)
}
fn drawn_packages(
    cfg: &RunConfig,
    contract: &types::Contract,
    disk: Option<&disk::serve::Disk>,
    storage: &Arc<dyn target::storage::Storage>,
    root: &Stream,
    dir: &Path,
) -> Packages {
    let power = drawn_power(cfg, storage, root, dir);
    let d = disk.map(|d| disk_policies(cfg, contract, d, root)).unwrap_or_default();
    Packages {
        power,
        disk_notes: d.notes,
        disk_kill: d.disk_kill,
        replayed: None,
        between: d.between,
        refusals: d.refusals,
        replayed_damage: None,
        replayed_scores: BTreeMap::new(),
    }
}
fn drawn_power(
    cfg: &RunConfig,
    storage: &Arc<dyn target::storage::Storage>,
    root: &Stream,
    dir: &Path,
) -> Option<Box<dyn PowerPackage>> {
    cfg.power.map(|p| -> Box<dyn PowerPackage> {
        let power = Power::new(p, root.fork("faults/power"), storage.clone());
        if p.fanout == 0 {
            return Box::new(power);
        }
        let fanout = FanOut::new(p.fanout, dir.to_path_buf(), root.fork(FANOUT));
        Box::new(power.with_fanout(fanout))
    })
}
fn lifecycle_calls(
    run_cfg: &RunConfig,
    hello: &Hello,
    root: &Stream,
) -> Result<Vec<NodeCallGen>, String> {
    let mut calls = Vec::new();
    if let Some(m) = &run_cfg.maintain {
        let served = hello.capabilities.controls.contains(&wire::ControlKind::Maintain);
        let unknown = m.actions.iter().find(|a| !hello.maintenance.contains(a));
        let why = if !served || hello.maintenance.is_empty() {
            Some("the maintain package: the driver declares no maintenance".to_string())
        } else {
            unknown.map(|a| format!("the maintain package: the driver declares no {a:?}"))
        };
        if let Some(why) = why {
            return Err(why);
        }
        let rng = root.fork("faults/maintain");
        calls.push(NodeCallGen::maintain(m, &hello.maintenance, rng));
    }
    if let Some(c) = run_cfg.shutdown {
        let rng = root.fork("faults/shutdown");
        calls.push(NodeCallGen::shutdown(c, rng));
    }
    Ok(calls)
}
struct CutPackages {
    disk: Option<DrawnDisk>,
    power: Option<Box<dyn PowerPackage>>,
    upgrade: Choices,
}
struct NoDamage;
impl disk::rot::Damager for NoDamage {
    fn choose(&mut self, _: &disk::rot::Rest<'_>) -> Option<disk::rot::Choice> {
        None
    }
}
fn recorded_packages(
    recorded: Recorded,
    disk: Option<&disk::serve::Disk>,
    storage: &Arc<dyn target::storage::Storage>,
    refusals: u32,
) -> Result<Packages, String> {
    let replayed_scores = recorded.scores.clone();
    let power = (!recorded.crashes.is_empty()).then(|| -> Box<dyn PowerPackage> {
        Box::new(RecordedPower::new(recorded.crashes, storage.clone()))
    });
    let (disk_notes, replayed) = match disk {
        Some(d) => {
            let (rx, policy) = replay_policy(d, &recorded.faults);
            (Some(rx), Some(policy))
        }
        None if !recorded.faults.is_empty() || !recorded.damage.is_empty() => {
            return Err("the recording's disk faults and damage need a [disk]".into());
        }
        None => (None, None),
    };
    let (between, replayed_damage) = match disk {
        Some(d) if !recorded.damage.is_empty() => {
            let rot = Arc::new(Mutex::new(RecordedRot::new(&recorded.damage)));
            d.set_damager(Box::new(disk::rot::SharedDamager(rot.clone())));
            let down: std::collections::BTreeSet<u64> = recorded
                .damage
                .iter()
                .filter(|x| x.anchor.is_none())
                .map(|x| x.incarnation)
                .collect();
            (Some(Box::new(RecordedBetween(down)) as Box<dyn Between>), Some(rot))
        }
        _ => (None, None),
    };
    Ok(Packages {
        power,
        disk_notes,
        disk_kill: None,
        replayed,
        between,
        refusals,
        replayed_damage,
        replayed_scores,
    })
}
fn replay_policy(
    disk: &disk::serve::Disk,
    faults: &[(u64, types::FaultKey, disk::policy::Action)],
) -> (mpsc::UnboundedReceiver<DiskNote>, Arc<Mutex<disk::policy::ByIncarnation>>) {
    let script = faults
        .iter()
        .fold(disk::policy::ByIncarnation::new(), |p, (inc, key, action)| p.at(*inc, key, *action));
    let shared = Arc::new(Mutex::new(script));
    let (tx, rx) = mpsc::unbounded_channel();
    disk.set_observer(Box::new(FaultChannel(tx)));
    disk.set_policy(Box::new(disk::policy::Shared(shared.clone())));
    (rx, shared)
}
#[allow(clippy::type_complexity)]
fn storage(
    cfg: &RunConfig,
    dir: &Path,
    root: &Stream,
) -> Result<(Arc<dyn target::storage::Storage>, Option<Arc<disk::serve::Disk>>), String> {
    let data = dir.join("nodes/0/data");
    let Some(d) = cfg.disk else {
        return Ok((Arc::new(target::storage::Directory::new(data)), None));
    };
    fuse_storage(d, dir, &data, root)
}
#[cfg(target_os = "linux")]
#[allow(clippy::type_complexity)]
fn fuse_storage(
    d: crate::config::DiskConfig,
    dir: &Path,
    data: &Path,
    root: &Stream,
) -> Result<(Arc<dyn target::storage::Storage>, Option<Arc<disk::serve::Disk>>), String> {
    use disk::serve::{Config, Disk, latency};
    let io = |what: &str, e: std::io::Error| format!("the disk's {what}: {e}");
    let backing = dir.join("nodes/0/backing");
    std::fs::create_dir_all(&backing).map_err(|e| io("backing directory", e))?;
    std::fs::create_dir_all(data).map_err(|e| io("mountpoint", e))?;
    let latency: Box<dyn latency::Latency> = match d.latency {
        Some((chance, max)) => Box::new(latency::Sometimes::new(
            chance,
            Duration::from_nanos(max),
            Choices::live(root.fork("disk/latency")),
        )),
        None => Box::new(latency::Instant),
    };
    let config = Config {
        journal: Some(dir.join("nodes/0/journal.wj")),
        writeback: d.writeback,
        ..Config::default()
    };
    let disk = Arc::new(
        Disk::new(&backing, config, Box::new(disk::policy::Honest), latency)
            .map_err(|e| io("model", e))?,
    );
    disk.arm(false);
    let threads = usize::try_from(d.threads).unwrap_or(1);
    let fuse = target::storage::FuseDisk::new(disk.clone(), data, threads, d.fs, d.sector)
        .map_err(|e| io("mount", e))?;
    Ok((Arc::new(fuse), Some(disk)))
}
#[cfg(not(target_os = "linux"))]
#[allow(clippy::type_complexity)]
fn fuse_storage(
    _: crate::config::DiskConfig,
    _: &Path,
    _: &Path,
    _: &Stream,
) -> Result<(Arc<dyn target::storage::Storage>, Option<Arc<disk::serve::Disk>>), String> {
    Err("a [disk] needs Linux (FUSE and user namespaces)".into())
}
#[must_use]
pub fn run_dir(runs: &Path, seed: u64) -> PathBuf {
    runs.join(seed_name(seed))
}
pub(crate) fn run_root(
    cfg: &RunConfig,
    drawn: bool,
    seed: u64,
) -> (random::Stream, Option<std::sync::Arc<random::Regeneration>>) {
    let root = random::Stream::root(seed);
    match (&cfg.regenerate, drawn) {
        (Some(r), true) => {
            let regeneration = r.regeneration();
            (root.regenerating(regeneration.clone()), Some(regeneration))
        }
        _ => (root, None),
    }
}
pub(crate) fn generator_choices(base: &random::Stream) -> Choices {
    Choices::live(base.fork(crate::runlevel::regen::GENERATOR))
}
pub(crate) fn regenerate_note(
    regeneration: Option<&std::sync::Arc<random::Regeneration>>,
) -> Option<crate::runlevel::regen::Note> {
    regeneration.map(|r| crate::runlevel::regen::Note {
        given: r.names().map(str::to_string).collect(),
        file: crate::runlevel::regen::FILE.into(),
        conflicted: Vec::new(),
    })
}
pub(crate) fn write_regenerated(
    regeneration: Option<&std::sync::Arc<random::Regeneration>>,
    note: Option<&mut crate::runlevel::regen::Note>,
    dir: &Path,
) -> Option<String> {
    let used = regeneration?.used();
    if let Some(n) = note {
        n.conflicted = used.conflicted;
    }
    crate::runlevel::regen::write(dir, &used.logs).err()
}
