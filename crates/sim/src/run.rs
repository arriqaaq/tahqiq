use crate::config::{Config, CrashMode, Kind, Shape};
use crate::engine::{Engine, Installed, Tx, Ver};
use crate::known::{Element, Fate, Intent, Known, ReadList, Reads, Sim, Step, Window};
use crate::oracle;
use history::{
    BinaryId, Bytes, CommitInfo, Completion, Entry, Event, Key, KillCause, Mop, Observed, Outcome,
    Payload, VersionRef,
};
use random::Choices;
use std::collections::{BTreeMap, BTreeSet};
use types::{
    FaultClass, FsProfile, Incarnation, NodeId, Phase, ProcessId, TxnId, Validity, WorkerId,
};
const NODE: NodeId = NodeId(0);
#[derive(Debug, Clone, Copy)]
pub(crate) enum PStep {
    Read(u32),
    Append(u32),
    Delete(u32),
}
#[derive(Debug, Clone, Copy)]
enum Micro {
    Read(u32),
    Write(u32),
    Delete(u32),
}
#[derive(Debug, Clone)]
struct Fact {
    era: u32,
    invoked_ns: u64,
    acked_ns: Option<u64>,
    outcome: Outcome,
    reads: Vec<(u32, Option<Ver>)>,
    writes: Vec<(u32, Ver)>,
    committed: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Running,
    Acking,
    InfoWait { deadline_ns: u64 },
    Abandoned,
}
#[derive(Debug)]
struct Active {
    id: TxnId,
    worker: usize,
    invoke: u64,
    tx: Option<Tx>,
    micro: Vec<Micro>,
    pc: usize,
    seq: u32,
    mops: Vec<Mop>,
    reads: Vec<ReadList>,
    last_read: BTreeMap<u32, Vec<Ver>>,
    state: State,
    published_ns: Option<u64>,
    calm: bool,
    applied: Option<bool>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Ack,
    Apply,
    Abandon,
    Late,
}
#[derive(Debug, Clone, Copy)]
struct Pending {
    at: u64,
    seq: u64,
    id: TxnId,
    what: What,
}
struct Worker {
    process: ProcessId,
    active: Option<TxnId>,
}
pub(crate) struct Run<'a> {
    cfg: Config,
    ch: &'a mut Choices,
    engine: Engine,
    entries: Vec<Entry>,
    now: u64,
    workers: Vec<Worker>,
    txns: BTreeMap<TxnId, Active>,
    facts: BTreeMap<TxnId, Fact>,
    elem_prev: BTreeMap<Ver, Option<Ver>>,
    pending: Vec<Pending>,
    pseq: u64,
    inc: u32,
    started: u32,
    keys_used: BTreeSet<u32>,
    windows: Vec<Window>,
}
pub(crate) fn generate(cfg: &Config, ch: &mut Choices) -> Sim {
    let mut cfg = cfg.clone();
    cfg.workers = cfg.workers.max(2);
    cfg.keys = cfg.keys.max(2);
    cfg.max_steps = cfg.max_steps.max(1);
    let mut run = Run::new(cfg, ch);
    run.drive();
    run.finish()
}
pub(crate) fn key_of(id: u32) -> Key {
    Key(format!("k{id:04}").into_bytes())
}
impl<'a> Run<'a> {
    pub(crate) fn new(cfg: Config, ch: &'a mut Choices) -> Run<'a> {
        let workers = (0..cfg.workers)
            .map(|w| Worker { process: ProcessId(u64::from(w)), active: None })
            .collect();
        let engine = Engine::new(cfg.kind);
        let mut run = Run {
            cfg,
            ch,
            engine,
            entries: Vec::new(),
            now: 1_000,
            workers,
            txns: BTreeMap::new(),
            facts: BTreeMap::new(),
            elem_prev: BTreeMap::new(),
            pending: Vec::new(),
            pseq: 0,
            inc: 0,
            started: 0,
            keys_used: BTreeSet::new(),
            windows: Vec::new(),
        };
        run.launch(false);
        run.emit(Event::Phase { phase: Phase::Drive });
        run
    }
    fn stamp(&mut self) -> u64 {
        self.now += 1;
        self.now
    }
    fn emit(&mut self, event: Event) -> u64 {
        let t = self.stamp();
        self.emit_at(t, event)
    }
    fn emit_at(&mut self, time_ns: u64, event: Event) -> u64 {
        let index = self.entries.len() as u64;
        self.entries.push(Entry { index, time_ns, event });
        index
    }
    fn advance(&mut self, lo: u64, hi: u64) {
        self.now += self.ch.range(lo, hi);
    }
    fn incarnation(&self) -> Incarnation {
        Incarnation(self.inc)
    }
    fn launch(&mut self, refuse: bool) {
        let incarnation = self.incarnation();
        self.emit(Event::Launch { node: NODE, incarnation, binary: BinaryId("sim".into()) });
        if refuse {
            self.emit(Event::Refused { node: NODE, incarnation, refusal: "corrupt-log".into() });
        } else {
            self.emit(Event::Ready { node: NODE, incarnation });
        }
    }
    fn random_key(&mut self) -> u32 {
        u32::try_from(self.ch.choose(u64::from(self.cfg.keys))).unwrap_or(0)
    }
    fn random_plan(&mut self) -> Vec<PStep> {
        let read_only = self.ch.chance(self.cfg.read_only_rate);
        let n = self.ch.range(1, u64::from(self.cfg.max_steps));
        let mut plan = Vec::new();
        for _ in 0..n {
            let read = self.ch.chance(self.cfg.read_rate) || read_only;
            let k = self.random_key();
            plan.push(if read { PStep::Read(k) } else { PStep::Append(k) });
        }
        plan
    }
    fn begin(&mut self, worker: usize, plan: &[PStep], phase: Phase, calm: bool) -> TxnId {
        let id = TxnId(self.entries.len() as u64);
        let steps = plan
            .iter()
            .map(|s| match *s {
                PStep::Read(k) => Step::Read { key: key_of(k) },
                PStep::Append(k) => Step::Append { key: key_of(k) },
                PStep::Delete(k) => Step::Delete { key: key_of(k) },
            })
            .collect();
        let intent = Bytes(crate::known::cbor(&Intent { steps }));
        let process = self.workers[worker].process;
        let invoke = self.emit(Event::Invoke {
            worker: WorkerId(u32::try_from(worker).unwrap_or(0)),
            process,
            node: Some(NODE),
            intent,
            phase,
            scheduled_ns: None,
        });
        let invoked_ns = self.entries[invoke as usize].time_ns;
        let read_only = plan.iter().all(|s| matches!(s, PStep::Read(_)));
        let mut tx = self.engine.begin();
        if !calm && read_only && self.cfg.kind == Kind::Serializable {
            let lag = self.ch.range(1, 6);
            if self.ch.chance(self.cfg.stale_read_rate) {
                self.engine.lag(&mut tx, lag);
            }
        }
        let mut micro = Vec::new();
        for s in plan {
            match *s {
                PStep::Read(k) => micro.push(Micro::Read(k)),
                PStep::Append(k) => micro.extend([Micro::Read(k), Micro::Write(k)]),
                PStep::Delete(k) => micro.extend([Micro::Read(k), Micro::Delete(k)]),
            }
            let (PStep::Read(k) | PStep::Append(k) | PStep::Delete(k)) = *s;
            self.keys_used.insert(k);
        }
        self.facts.insert(
            id,
            Fact {
                era: self.inc,
                invoked_ns,
                acked_ns: None,
                outcome: Outcome::Info,
                reads: Vec::new(),
                writes: Vec::new(),
                committed: false,
            },
        );
        self.txns.insert(
            id,
            Active {
                id,
                worker,
                invoke,
                tx: Some(tx),
                micro,
                pc: 0,
                seq: 0,
                mops: Vec::new(),
                reads: Vec::new(),
                last_read: BTreeMap::new(),
                state: State::Running,
                published_ns: None,
                calm,
                applied: None,
            },
        );
        self.workers[worker].active = Some(id);
        id
    }
    fn version_ref(&self, v: Ver) -> VersionRef {
        VersionRef { writer: v.0, seq: v.1, prev: self.elem_prev.get(&v).copied().flatten() }
    }
    fn step(&mut self, id: TxnId) {
        let Some(mut a) = self.txns.remove(&id) else { return };
        if a.pc >= a.micro.len() {
            self.commit(a);
            return;
        }
        let m = a.micro[a.pc];
        a.pc += 1;
        let mut tx = a.tx.take().expect("a running transaction holds its engine state");
        match m {
            Micro::Read(k) => {
                let lin = self.engine.read(&mut tx, k);
                let last = lin.as_ref().and_then(|l| l.last().copied());
                let version = last.map(|v| self.version_ref(v));
                let elements = match (self.cfg.shape, &lin) {
                    (Shape::ListAppend, Some(l)) => VersionRef::listed(l.iter().copied()),
                    _ => vec![],
                };
                a.mops.push(Mop::Read { key: key_of(k), version, elements });
                a.reads.push(ReadList {
                    key: key_of(k),
                    list: lin
                        .as_ref()
                        .map(|l| l.iter().map(|&(writer, seq)| Element { writer, seq }).collect()),
                });
                a.last_read.insert(k, lin.unwrap_or_default());
                if let Some(f) = self.facts.get_mut(&id) {
                    f.reads.push((k, last));
                }
            }
            Micro::Write(k) => {
                let base = a.last_read.get(&k).cloned().unwrap_or_default();
                let prev = base.last().copied();
                let elem = (id, a.seq);
                a.seq += 1;
                let mut lineage = base;
                lineage.push(elem);
                self.elem_prev.insert(elem, prev);
                a.mops.push(Mop::Write {
                    key: key_of(k),
                    version: VersionRef { writer: id, seq: elem.1, prev },
                });
                let w = Installed { txn: id, key: k, ts: 0, lineage, dead: false };
                self.engine.write(&mut tx, w);
                if let Some(f) = self.facts.get_mut(&id) {
                    f.writes.push((k, elem));
                }
            }
            Micro::Delete(k) => {
                a.mops.push(Mop::Delete { key: key_of(k) });
                let w = Installed { txn: id, key: k, ts: 0, lineage: Vec::new(), dead: true };
                self.engine.write(&mut tx, w);
            }
        }
        a.tx = Some(tx);
        self.txns.insert(id, a);
    }
    fn commit(&mut self, mut a: Active) {
        let id = a.id;
        let tx = a.tx.take().expect("a committing transaction holds its engine state");
        if !a.calm && self.ch.chance(self.cfg.info_rate) {
            if self.ch.chance(0.5) {
                let landed = self.ch.chance(0.5) && self.land(id, tx);
                self.set_committed(id, landed);
                self.complete(&a, Outcome::Info, Some("timeout".into()));
            } else {
                let deadline = self.ch.range(40_000, 150_000);
                let apply = self.ch.range(0, 2 * deadline);
                let deadline_ns = self.now + deadline;
                a.tx = Some(tx);
                a.state = State::InfoWait { deadline_ns };
                self.schedule(self.now + apply, id, What::Apply);
                self.schedule(deadline_ns, id, What::Abandon);
                self.txns.insert(id, a);
            }
            return;
        }
        if !a.calm && self.ch.chance(self.cfg.abort_rate) {
            self.complete(&a, Outcome::Fail, Some("aborted".into()));
            return;
        }
        match self.engine.commit(tx) {
            Err(conflict) => {
                self.complete(&a, Outcome::Fail, Some(conflict.name().into()));
            }
            Ok(()) => {
                self.set_committed(id, true);
                if self.cfg.two_step && !a.calm {
                    a.published_ns = Some(self.stamp());
                    let delay = self.ch.range(1_000, 40_000);
                    a.state = State::Acking;
                    self.schedule(self.now + delay, id, What::Ack);
                    self.txns.insert(id, a);
                } else {
                    self.complete(&a, Outcome::Ok, None);
                }
            }
        }
    }
    fn land(&mut self, _id: TxnId, tx: Tx) -> bool {
        self.engine.commit(tx).is_ok()
    }
    fn set_committed(&mut self, id: TxnId, committed: bool) {
        if let Some(f) = self.facts.get_mut(&id) {
            f.committed = committed;
        }
    }
    fn value_of(&self, a: &Active) -> Bytes {
        match self.cfg.shape {
            Shape::ListAppend => Reads { reads: a.reads.clone(), corrupt: None }.encode(),
            Shape::Register => Bytes::default(),
        }
    }
    fn complete(&mut self, a: &Active, outcome: Outcome, error: Option<String>) {
        let t = self.stamp();
        let acked = (outcome == Outcome::Ok).then_some(t);
        let commit = CommitInfo { outcome, published_ns: a.published_ns, acked_ns: acked };
        let completion = Completion { outcome, value: self.value_of(a), error };
        let observed = Observed { mops: a.mops.clone(), commit };
        self.emit_at(t, Event::Complete { invoke: a.invoke, completion, observed });
        if let Some(f) = self.facts.get_mut(&a.id) {
            f.outcome = outcome;
            f.acked_ns = acked;
        }
        self.release(a.worker, a.id, outcome == Outcome::Info);
    }
    fn release(&mut self, worker: usize, id: TxnId, retire_process: bool) {
        let w = &mut self.workers[worker];
        if w.active == Some(id) {
            w.active = None;
            if retire_process {
                w.process = w.process.renumbered(self.cfg.workers);
            }
        }
    }
    fn schedule(&mut self, at: u64, id: TxnId, what: What) {
        self.pseq += 1;
        self.pending.push(Pending { at, seq: self.pseq, id, what });
    }
    fn next_due(&self) -> Option<usize> {
        self.pending.iter().enumerate().min_by_key(|(_, p)| (p.at, p.seq)).map(|(i, _)| i)
    }
    fn fire_due(&mut self) {
        while let Some(i) = self.next_due() {
            if self.pending[i].at > self.now {
                break;
            }
            let p = self.pending.remove(i);
            self.fire(p);
        }
    }
    fn fire(&mut self, p: Pending) {
        let Some(mut a) = self.txns.remove(&p.id) else { return };
        match p.what {
            What::Ack => {
                self.complete(&a, Outcome::Ok, None);
            }
            What::Apply => {
                if let Some(tx) = a.tx.take() {
                    let landed = self.land(p.id, tx);
                    a.applied = Some(landed);
                    self.set_committed(p.id, landed);
                }
                if a.state == State::Abandoned {
                    self.after_abandon(a);
                } else {
                    self.txns.insert(p.id, a);
                }
            }
            What::Abandon => {
                let State::InfoWait { deadline_ns } = a.state else {
                    self.txns.insert(p.id, a);
                    return;
                };
                self.emit(Event::Abandon {
                    invoke: a.invoke,
                    deadline_ns,
                    recorded: a.mops.clone(),
                });
                if let Some(f) = self.facts.get_mut(&p.id) {
                    f.outcome = Outcome::Info;
                }
                self.release(a.worker, p.id, true);
                a.state = State::Abandoned;
                if a.applied.is_some() {
                    self.after_abandon(a);
                } else {
                    self.txns.insert(p.id, a);
                }
            }
            What::Late => {
                let outcome = if a.applied == Some(true) { Outcome::Ok } else { Outcome::Fail };
                let completion = Completion {
                    outcome,
                    value: self.value_of(&a),
                    error: (outcome == Outcome::Fail).then(|| "not-applied".into()),
                };
                let observed = Observed::new(a.mops.clone(), outcome);
                self.emit(Event::Late { invoke: a.invoke, completion, observed });
            }
        }
    }
    fn after_abandon(&mut self, a: Active) {
        if self.ch.chance(0.5) {
            let at = self.now + self.ch.range(1_000, 30_000);
            let id = a.id;
            self.txns.insert(id, a);
            self.schedule(at, id, What::Late);
        }
    }
    fn running(&self) -> Vec<TxnId> {
        self.workers
            .iter()
            .filter_map(|w| w.active)
            .filter(|id| self.txns.get(id).is_some_and(|a| a.state == State::Running))
            .collect()
    }
    fn idle_workers(&self) -> Vec<usize> {
        (0..self.workers.len()).filter(|&w| self.workers[w].active.is_none()).collect()
    }
    pub(crate) fn drive(&mut self) {
        let total = self.cfg.txns;
        let crashes = self.cfg.crashes.clone();
        let n = u32::try_from(crashes.len()).unwrap_or(0);
        let points: Vec<u32> = (1..=n).map(|i| i * total / (n + 1)).collect();
        let mut next = 0;
        loop {
            self.fire_due();
            if next < crashes.len() && self.started >= points[next] {
                self.crash(crashes[next]);
                next += 1;
                continue;
            }
            let idle = if self.started < total { self.idle_workers() } else { Vec::new() };
            let running = self.running();
            let choices = idle.len() + running.len();
            if choices == 0 {
                if let Some(i) = self.next_due() {
                    self.now = self.now.max(self.pending[i].at);
                    continue;
                }
                break;
            }
            let pick = usize::try_from(self.ch.choose(choices as u64)).unwrap_or(0);
            if pick < idle.len() {
                let plan = self.random_plan();
                self.begin(idle[pick], &plan, Phase::Drive, false);
                self.started += 1;
            } else {
                self.step(running[pick - idle.len()]);
            }
            self.advance(500, 8_000);
        }
    }
    fn drain(&mut self) {
        loop {
            let running = self.running();
            if running.is_empty() {
                return;
            }
            let id = running[usize::try_from(self.ch.choose(running.len() as u64)).unwrap_or(0)];
            self.step(id);
            self.advance(500, 8_000);
        }
    }
    fn serial(&mut self, worker: usize, plan: &[PStep], phase: Phase) -> TxnId {
        let id = self.begin(worker, plan, phase, true);
        while self.txns.contains_key(&id) {
            self.step(id);
            self.advance(500, 4_000);
        }
        id
    }
    fn read_everything(&mut self, worker: usize, phase: Phase) {
        let plan: Vec<PStep> = self.keys_used.iter().map(|&k| PStep::Read(k)).collect();
        if !plan.is_empty() {
            self.serial(worker, &plan, phase);
        }
    }
    pub(crate) fn finish(mut self) -> Sim {
        self.emit(Event::Phase { phase: Phase::Final });
        let w = self.idle_workers().first().copied().unwrap_or(0);
        self.read_everything(w, Phase::Final);
        let analysis = oracle::analyze(&self.entries);
        let survival = {
            let mut s: Vec<_> = self
                .windows
                .iter()
                .flat_map(|w| w.classes(self.cfg.survival, self.cfg.may_refuse_open))
                .collect();
            s.sort();
            s.dedup();
            s
        };
        let model = self.cfg.kind.intended();
        let isolation_ok = analysis.by_model.get(&model) == Some(&Validity::Valid);
        let validity =
            if isolation_ok && survival.is_empty() { Validity::Valid } else { Validity::Invalid };
        let mut info_took_effect = BTreeMap::new();
        for (&id, f) in &self.facts {
            if f.outcome == Outcome::Info && !f.writes.is_empty() {
                info_took_effect.insert(id, f.committed || self.cfg.kind == Kind::NoControl);
            }
        }
        let known = Known {
            model,
            validity,
            by_model: analysis.by_model,
            anomalies: analysis.anomalies,
            survival,
            windows: self.windows,
            info_took_effect,
        };
        Sim { config: self.cfg, entries: self.entries, known }
    }
    fn crash(&mut self, mode: CrashMode) {
        self.drain();
        while let Some(i) = self.pending.iter().position(|p| p.what == What::Apply) {
            let p = self.pending.remove(i);
            self.fire(p);
        }
        self.pending.clear();
        let abandoned: Vec<TxnId> = self
            .txns
            .iter()
            .filter(|(_, a)| a.state == State::Abandoned)
            .map(|(&i, _)| i)
            .collect();
        for id in abandoned {
            self.txns.remove(&id);
        }
        let idle = self.idle_workers();
        let anchor = idle.first().copied();
        for &w in idle.iter().skip(1) {
            if self.ch.chance(0.4) {
                let plan = self.random_plan();
                let id = self.begin(w, &plan, Phase::Drive, true);
                let steps = self.txns[&id].micro.len() as u64;
                let ran = if steps == 0 { 0 } else { self.ch.choose(steps) };
                for _ in 0..ran {
                    self.step(id);
                }
            }
        }
        let mut lose: BTreeSet<(TxnId, u32)> = BTreeSet::new();
        let mut resurrected = Vec::new();
        match mode {
            CrashMode::Clean | CrashMode::Refuse => {}
            CrashMode::LoseSuffix => lose = self.pick_suffix(),
            CrashMode::LoseMiddle => {
                let mut found = self.pick_middle();
                if found.is_none()
                    && let Some(w) = anchor
                {
                    self.anchor_middle(w);
                    found = self.pick_middle();
                }
                lose = found.unwrap_or_default();
            }
            CrashMode::Tear => {
                let mut found = self.pick_tear();
                if found.is_none()
                    && let Some(w) = anchor
                {
                    let (a, b) = self.two_keys();
                    self.serial(w, &[PStep::Append(a), PStep::Append(b)], Phase::Drive);
                    found = self.pick_tear();
                }
                lose = found.into_iter().collect();
            }
            CrashMode::Resurrect => {
                if let Some(w) = anchor {
                    let k = self.random_key();
                    self.serial(w, &[PStep::Append(k)], Phase::Drive);
                    let d = self.serial(w, &[PStep::Delete(k)], Phase::Drive);
                    lose.insert((d, k));
                    resurrected.push(d);
                }
            }
        }
        let incarnation = self.incarnation();
        self.emit(Event::Kill { node: NODE, incarnation, cause: KillCause::Timer, anchor: None });
        self.emit(Event::Exit {
            node: NODE,
            incarnation,
            by_disk: false,
            code: None,
            signal: Some(9),
        });
        if self.cfg.fault == FaultClass::PowerLoss {
            let seed = self.ch.bits();
            self.emit(Event::PowerLoss {
                node: NODE,
                incarnation,
                seed,
                sector: 512,
                fs: FsProfile::Ext4Ordered,
                image: Payload::null(),
            });
        }
        let in_flight: Vec<TxnId> = self.txns.keys().copied().collect();
        for id in in_flight {
            let Some(mut a) = self.txns.remove(&id) else { continue };
            let landed = match a.state {
                State::Acking => true,
                _ => self.cfg.kind == Kind::NoControl && !self.facts[&id].writes.is_empty(),
            };
            if landed {
                self.set_committed(id, true);
            }
            a.tx = None;
            self.complete(&a, Outcome::Info, Some("killed".into()));
        }
        let mut window = Window { incarnation: self.inc, ..Window::default() };
        if mode == CrashMode::Refuse {
            window.refused = true;
        } else {
            self.survey(&lose, &mut window);
        }
        window.resurrected = resurrected;
        self.windows.push(window);
        if mode == CrashMode::Refuse {
            self.inc += 1;
            self.launch(true);
            self.inc += 1;
            self.engine.wipe();
        } else {
            self.engine.recover(&lose);
            self.inc += 1;
        }
        let incarnation = self.incarnation();
        if mode == CrashMode::Refuse {
            self.emit(Event::Launch { node: NODE, incarnation, binary: BinaryId("sim".into()) });
            self.emit(Event::Ready { node: NODE, incarnation });
        } else {
            self.launch(false);
        }
        self.emit(Event::Phase { phase: Phase::Recovery });
        self.read_everything(0, Phase::Recovery);
        self.emit(Event::Phase { phase: Phase::Drive });
    }
    fn two_keys(&mut self) -> (u32, u32) {
        debug_assert!(self.cfg.keys >= 2, "generate keeps at least two keys");
        let a = self.random_key();
        let mut b = self.random_key();
        if b == a {
            b = (a + 1) % self.cfg.keys;
        }
        (a, b)
    }
    fn era_installs(&self) -> Vec<(usize, &Installed)> {
        self.engine
            .log
            .iter()
            .enumerate()
            .filter(|(_, i)| self.facts.get(&i.txn).is_some_and(|f| f.era == self.inc))
            .collect()
    }
    fn pick_suffix(&mut self) -> BTreeSet<(TxnId, u32)> {
        let mut order: Vec<TxnId> = Vec::new();
        for (_, i) in self.era_installs() {
            if !order.contains(&i.txn) {
                order.push(i.txn);
            }
        }
        if order.is_empty() {
            return BTreeSet::new();
        }
        let acked =
            |t: &TxnId| self.facts[t].outcome == Outcome::Ok && !self.facts[t].writes.is_empty();
        let min = order.iter().rposition(acked).map_or(1, |i| order.len() - i);
        let max = (min + 2).min(order.len());
        let k = usize::try_from(self.ch.range(min as u64, max as u64)).unwrap_or(1);
        let lost: BTreeSet<TxnId> = order[order.len() - k..].iter().copied().collect();
        self.engine.log.iter().filter(|i| lost.contains(&i.txn)).map(|i| (i.txn, i.key)).collect()
    }
    fn pick_middle(&mut self) -> Option<BTreeSet<(TxnId, u32)>> {
        let mut acked: Vec<TxnId> = self
            .facts
            .iter()
            .filter(|(_, f)| f.era == self.inc && f.outcome == Outcome::Ok && !f.writes.is_empty())
            .map(|(&id, _)| id)
            .collect();
        self.ch.shuffle(&mut acked);
        let log: Vec<(TxnId, u32)> = self.engine.log.iter().map(|i| (i.txn, i.key)).collect();
        for m in acked {
            let mut lost: BTreeSet<TxnId> = BTreeSet::from([m]);
            loop {
                let before = lost.len();
                let mut first: BTreeMap<u32, usize> = BTreeMap::new();
                for (pos, (t, k)) in log.iter().enumerate() {
                    if lost.contains(t) {
                        first.entry(*k).or_insert(pos);
                    }
                }
                for (pos, (t, k)) in log.iter().enumerate() {
                    if first.get(k).is_some_and(|&p| pos > p) {
                        lost.insert(*t);
                    }
                }
                for (&t, f) in &self.facts {
                    let reads_lost =
                        f.reads.iter().any(|(_, v)| v.is_some_and(|v| lost.contains(&v.0)));
                    if f.era == self.inc && !f.writes.is_empty() && reads_lost {
                        lost.insert(t);
                    }
                }
                if lost.len() == before {
                    break;
                }
            }
            let Some(m_acked) = self.facts[&m].acked_ns else { continue };
            let survivor = self.facts.iter().any(|(t, f)| {
                f.era == self.inc
                    && f.outcome == Outcome::Ok
                    && !f.writes.is_empty()
                    && !lost.contains(t)
                    && f.invoked_ns > m_acked
                    && f.reads.iter().all(|(_, v)| v.is_none_or(|v| !lost.contains(&v.0)))
            });
            if survivor {
                return Some(log.iter().filter(|(t, _)| lost.contains(t)).copied().collect());
            }
        }
        None
    }
    fn anchor_middle(&mut self, worker: usize) {
        let (a, b) = self.two_keys();
        self.serial(worker, &[PStep::Append(a)], Phase::Drive);
        self.serial(worker, &[PStep::Append(b)], Phase::Drive);
    }
    fn pick_tear(&mut self) -> Option<(TxnId, u32)> {
        let mut last: BTreeMap<u32, TxnId> = BTreeMap::new();
        for (_, i) in self.era_installs() {
            last.insert(i.key, i.txn);
        }
        let mut by_txn: BTreeMap<TxnId, Vec<u32>> = BTreeMap::new();
        for (&k, &t) in &last {
            by_txn.entry(t).or_default().push(k);
        }
        let candidates: Vec<(TxnId, Vec<u32>)> = by_txn
            .into_iter()
            .filter(|(t, ks)| {
                ks.len() >= 2
                    && self.facts[t].outcome == Outcome::Ok
                    && self.facts[t].writes.len() >= 2
            })
            .collect();
        if candidates.is_empty() {
            return None;
        }
        let (t, ks) =
            &candidates[usize::try_from(self.ch.choose(candidates.len() as u64)).unwrap_or(0)];
        let k = *self.ch.pick(ks);
        Some((*t, k))
    }
    fn survey(&self, lose: &BTreeSet<(TxnId, u32)>, window: &mut Window) {
        let mut recovered: BTreeMap<u32, Option<&[Ver]>> = BTreeMap::new();
        for i in &self.engine.log {
            if !lose.contains(&(i.txn, i.key)) {
                recovered.insert(i.key, (!i.dead).then_some(&i.lineage[..]));
            }
        }
        let before = |k: u32| self.engine.current(k).unwrap_or(&[]);
        let after = |k: u32| recovered.get(&k).copied().flatten().unwrap_or(&[]);
        let fate = |id: TxnId| {
            let f = &self.facts[&id];
            Fate { txn: id, invoked_ns: f.invoked_ns, acked_ns: f.acked_ns.unwrap_or(f.invoked_ns) }
        };
        for (&id, f) in self.facts.iter().filter(|(_, f)| f.era == self.inc) {
            if f.writes.is_empty() {
                continue;
            }
            let mut last: BTreeMap<u32, Ver> = BTreeMap::new();
            for &(k, e) in &f.writes {
                last.insert(k, e);
            }
            let (mut gone, mut kept) = (0, 0);
            for (&k, e) in &last {
                if after(k).contains(e) {
                    kept += 1;
                } else if before(k).contains(e) {
                    gone += 1;
                }
            }
            match f.outcome {
                Outcome::Ok if gone > 0 && kept == 0 => window.lost.push(fate(id)),
                Outcome::Ok if gone > 0 => window.torn.push(id),
                Outcome::Ok if kept > 0 => window.survived.push(fate(id)),
                Outcome::Fail if kept > 0 => window.aborted_survived.push(id),
                _ => {}
            }
        }
        for (&id, f) in self.facts.iter().filter(|(_, f)| f.era == self.inc) {
            if f.outcome != Outcome::Ok {
                continue;
            }
            let read_only = f.writes.is_empty();
            let reader_survives = read_only || window.survived.iter().any(|s| s.txn == id);
            if !reader_survives {
                continue;
            }
            for &(k, v) in &f.reads {
                if let Some(v) = v
                    && v.0 != id
                    && before(k).contains(&v)
                    && !after(k).contains(&v)
                {
                    window.lost_reads.push((id, v.0, read_only));
                }
            }
        }
        window.lost.sort();
        window.survived.sort();
    }
}
impl Run<'_> {
    pub(crate) fn script_begin(&mut self, worker: usize, plan: &[PStep]) -> TxnId {
        self.begin(worker, plan, Phase::Drive, true)
    }
    pub(crate) fn script_step(&mut self, id: TxnId, n: usize) {
        for _ in 0..n {
            self.step(id);
            self.advance(500, 4_000);
        }
    }
    pub(crate) fn script_serial(&mut self, worker: usize, plan: &[PStep]) -> TxnId {
        self.serial(worker, plan, Phase::Drive)
    }
    pub(crate) fn script_lag(&mut self, id: TxnId, lag: u64) {
        if let Some(a) = self.txns.get_mut(&id)
            && let Some(tx) = a.tx.as_mut()
        {
            self.engine.lag(tx, lag);
        }
    }
    pub(crate) fn script_crash(&mut self, mode: CrashMode) {
        self.crash(mode);
    }
}
