use crate::runner::{Recorder, encode};
use crate::session::{PoolSession, WireLog};
use check::ballast::{Found, Put, Record, STREAM};
use history::{DecisionValue, Event, Outcome, StreamName};
use random::Choices;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use target::ClientPool;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use types::{TxnId, WorkerId};
use wire::{Answer, Bytes, Capabilities, Certainty, Op, OpKind, Outcome as Reply};
use workloads::value::{self, Expect, Header, OVERHEAD, WorkloadCode};
use workloads::{Session, Workload};
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BallastConfig {
    pub workers: u32,
    pub batch: [u32; 2],
    pub value_bytes: [u32; 2],
    pub rewrite: f64,
    pub read: f64,
    pub cap: u64,
}
impl Default for BallastConfig {
    fn default() -> BallastConfig {
        BallastConfig {
            workers: 1,
            batch: [1, 4],
            value_bytes: [256, 4096],
            rewrite: 0.5,
            read: 0.3,
            cap: 256,
        }
    }
}
impl BallastConfig {
    pub fn from_value(v: &toml::Value) -> Result<BallastConfig, String> {
        let c: BallastConfig = v.clone().try_into().map_err(|e| format!("[ballast]: {e}"))?;
        let bad = |m: String| Err(format!("[ballast] {m}"));
        if c.workers == 0 {
            return bad("workers: at least 1".into());
        }
        let [lo, hi] = c.batch;
        if lo == 0 || lo > hi {
            return bad(format!("batch {:?}: need 1 <= min <= max", c.batch));
        }
        let [lo, hi] = c.value_bytes;
        let least = u32::try_from(OVERHEAD).unwrap_or(u32::MAX);
        if lo < least || lo > hi {
            return bad(format!("value_bytes {:?}: need {least} <= min <= max", c.value_bytes));
        }
        for (name, p) in [("rewrite", c.rewrite), ("read", c.read)] {
            if !(0.0..=1.0).contains(&p) {
                return bad(format!("{name} {p}: a chance in [0, 1]"));
            }
        }
        if c.cap < u64::from(c.workers) {
            return bad(format!("cap {}: at least one entry per worker", c.cap));
        }
        Ok(c)
    }
}
#[must_use]
pub fn default_key(n: u64) -> Vec<u8> {
    format!("ballast/{n:016x}").into_bytes()
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BallastOp {
    Write(Vec<Put>),
    Read(u64),
}
impl BallastOp {
    pub(crate) fn of(r: &Record) -> Option<(u32, BallastOp)> {
        match r {
            Record::Write { worker, entries, .. } => {
                Some((*worker, BallastOp::Write(entries.clone())))
            }
            Record::Read { worker, entry, .. } => Some((*worker, BallastOp::Read(*entry))),
            Record::Done { .. } => None,
        }
    }
}
pub(crate) enum Source {
    Drawn(Drawer),
    Recorded(VecDeque<BallastOp>, Option<Resumed>),
}
pub(crate) struct Resumed {
    drawer: Drawer,
    at_point: watch::Receiver<bool>,
}
impl Resumed {
    pub(crate) fn new(drawer: Drawer, at_point: watch::Receiver<bool>) -> Resumed {
        Resumed { drawer, at_point }
    }
}
impl Source {
    fn gate(&mut self) -> Option<&mut watch::Receiver<bool>> {
        match self {
            Source::Recorded(r, Some(after)) if r.is_empty() && !*after.at_point.borrow() => {
                Some(&mut after.at_point)
            }
            _ => None,
        }
    }
    fn next(&mut self) -> Option<BallastOp> {
        match self {
            Source::Drawn(d) => Some(d.next()),
            Source::Recorded(r, after) => {
                r.pop_front().or_else(|| after.as_mut().map(|a| a.drawer.next()))
            }
        }
    }
}
pub(crate) struct Drawer {
    cfg: BallastConfig,
    k: u32,
    batch: u32,
    rng: Choices,
    versions: BTreeMap<u64, u64>,
}
impl Drawer {
    pub(crate) fn new(cfg: &BallastConfig, k: u32, transactions: bool, rng: Choices) -> Drawer {
        let batch = if transactions { cfg.batch[1] } else { 1 };
        Drawer { cfg: cfg.clone(), k, batch, rng, versions: BTreeMap::new() }
    }
    pub(crate) fn resumed(
        cfg: &BallastConfig,
        k: u32,
        transactions: bool,
        rng: Choices,
        ops: &[BallastOp],
    ) -> Drawer {
        let mut d = Drawer::new(cfg, k, transactions, rng);
        for op in ops {
            if let BallastOp::Write(puts) = op {
                for p in puts {
                    let v = d.versions.entry(p.entry).or_insert(0);
                    *v = (*v).max(p.version);
                }
            }
        }
        d
    }
    fn share(&self) -> u64 {
        let w = u64::from(self.cfg.workers);
        let k = u64::from(self.k);
        self.cfg.cap.saturating_sub(k).div_ceil(w)
    }
    fn pick(&mut self) -> u64 {
        let i = self.rng.range(0, self.versions.len() as u64 - 1);
        self.versions.keys().nth(usize::try_from(i).unwrap_or(0)).copied().unwrap_or(0)
    }
    fn next(&mut self) -> BallastOp {
        if !self.versions.is_empty() && self.rng.chance(self.cfg.read) {
            return BallastOp::Read(self.pick());
        }
        let lo = self.cfg.batch[0].min(self.batch);
        let n = self.rng.range(u64::from(lo), u64::from(self.batch));
        let mut chosen = BTreeSet::new();
        let mut puts = Vec::new();
        for _ in 0..n {
            let made = self.versions.len() as u64;
            let fresh = made < self.share() && (made == 0 || !self.rng.chance(self.cfg.rewrite));
            let entry = if fresh {
                u64::from(self.k) + made * u64::from(self.cfg.workers)
            } else {
                self.pick()
            };
            if !chosen.insert(entry) {
                continue;
            }
            let v = self.versions.entry(entry).or_insert(0);
            *v += 1;
            let [lo, hi] = self.cfg.value_bytes;
            let bytes = u32::try_from(self.rng.range(u64::from(lo), u64::from(hi))).unwrap_or(hi);
            puts.push(Put { entry, version: *v, bytes });
        }
        BallastOp::Write(puts)
    }
}
#[derive(Debug)]
pub(crate) enum Msg {
    Ask { record: Record, reply: oneshot::Sender<Grant> },
    Done { op: u64, outcome: Outcome, found: Option<Found> },
}
#[derive(Debug)]
pub(crate) struct Grant {
    op: u64,
    cancel: oneshot::Receiver<()>,
}
#[derive(Debug, Default)]
pub(crate) struct Hub {
    asks: VecDeque<(Record, oneshot::Sender<Grant>)>,
    out: BTreeMap<u64, (oneshot::Sender<()>, bool)>,
    open: bool,
    held: bool,
}
fn decision(rec: &mut Recorder, r: &Record) -> u64 {
    rec.append(Event::Decision {
        stream: StreamName(STREAM.into()),
        value: DecisionValue::Data(encode(r)),
    })
}
impl Hub {
    pub(crate) fn on_msg(&mut self, rec: &mut Recorder, m: Msg) {
        match m {
            Msg::Ask { record, reply } => {
                self.asks.push_back((record, reply));
                self.grant(rec);
            }
            Msg::Done { op, outcome, found } => {
                if self.out.remove(&op).is_some() {
                    decision(rec, &Record::Done { op, outcome, found });
                }
            }
        }
    }
    pub(crate) fn set_open(&mut self, rec: &mut Recorder, open: bool) {
        if self.open == open {
            return;
        }
        self.open = open;
        if open {
            self.grant(rec);
        } else {
            for (op, (cancel, reads)) in std::mem::take(&mut self.out) {
                let _ = cancel.send(());
                let outcome = if reads { Outcome::Fail } else { Outcome::Info };
                decision(rec, &Record::Done { op, outcome, found: None });
            }
        }
    }
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn set_held(&mut self, rec: &mut Recorder, held: bool) {
        if self.held != held {
            self.held = held;
            self.grant(rec);
        }
    }
    fn grant(&mut self, rec: &mut Recorder) {
        if !self.open || self.held {
            return;
        }
        while let Some((record, reply)) = self.asks.pop_front() {
            let reads = matches!(record, Record::Read { .. });
            let op = decision(rec, &record);
            let (tx, rx) = oneshot::channel();
            if reply.send(Grant { op, cancel: rx }).is_ok() {
                self.out.insert(op, (tx, reads));
            } else {
                decision(rec, &Record::Done { op, outcome: Outcome::Fail, found: None });
            }
        }
    }
}
#[derive(Debug, Clone)]
pub(crate) struct Shape {
    mode: Option<String>,
    read_alone: bool,
}
impl Shape {
    pub(crate) fn new(offered: &Capabilities, mode: String) -> Shape {
        let txn = offered.ops.contains(&OpKind::Begin);
        Shape {
            mode: txn.then_some(mode),
            read_alone: offered.autocommit.contains(&OpKind::Get) || !txn,
        }
    }
    pub(crate) fn transactions(&self) -> bool {
        self.mode.is_some()
    }
    fn record(&self, k: u32, op: &BallastOp) -> Record {
        match op {
            BallastOp::Write(puts) => {
                Record::Write { worker: k, mode: self.mode.clone(), entries: puts.clone() }
            }
            BallastOp::Read(entry) => Record::Read {
                worker: k,
                mode: if self.read_alone { None } else { self.mode.clone() },
                entry: *entry,
            },
        }
    }
}
pub(crate) type Keys = Arc<dyn Fn(u64) -> Vec<u8> + Send + Sync>;
pub(crate) fn keys<W: Workload + Clone>(w: &W) -> Keys {
    let w = w.clone();
    Arc::new(move |n| w.ballast_key(n).unwrap_or_else(|| default_key(n)))
}
pub(crate) struct Task {
    pub(crate) k: u32,
    pub(crate) me: WorkerId,
    pub(crate) source: Source,
    pub(crate) hub: mpsc::UnboundedSender<Msg>,
    pub(crate) pool: ClientPool,
    pub(crate) log: WireLog,
    pub(crate) shape: Shape,
    pub(crate) keys: Keys,
    pub(crate) deadline: Duration,
    pub(crate) serving: Option<watch::Receiver<bool>>,
}
impl Task {
    pub(crate) async fn run(mut self) {
        loop {
            if let Some(gate) = self.source.gate()
                && gate.wait_for(|reached| *reached).await.is_err()
            {
                return;
            }
            let Some(op) = self.source.next() else { return };
            if let Some(s) = &mut self.serving
                && s.wait_for(|up| *up).await.is_err()
            {
                return;
            }
            let (tx, rx) = oneshot::channel();
            let record = self.shape.record(self.k, &op);
            if self.hub.send(Msg::Ask { record, reply: tx }).is_err() {
                return;
            }
            let Ok(grant) = rx.await else { return };
            let deadline = Some(Instant::now() + self.deadline);
            let mut session = PoolSession::new(
                self.pool.clone(),
                self.me,
                deadline,
                self.log.clone(),
                crate::session::Record::default(),
            );
            let mut cancel = grant.cancel;
            let (outcome, found) = tokio::select! {
                r = perform(& mut session, & self.shape, self.k, & op, & self.keys) => r,
                _ = & mut cancel => continue,
            };
            let _ = self.hub.send(Msg::Done { op: grant.op, outcome, found });
        }
    }
}
pub(crate) struct Start<'a> {
    pub(crate) offered: &'a Capabilities,
    pub(crate) recorded: Option<&'a [Record]>,
    pub(crate) fresh: Option<&'a random::Stream>,
    pub(crate) at_point: Option<watch::Receiver<bool>>,
    pub(crate) root: &'a random::Stream,
    pub(crate) first: u32,
    pub(crate) pool: ClientPool,
    pub(crate) log: WireLog,
    pub(crate) deadline: Duration,
}
pub(crate) fn start<W: Workload + Clone>(
    cfg: &BallastConfig,
    w: &W,
    at: &Start<'_>,
    hub: &mpsc::UnboundedSender<Msg>,
    serving: impl Fn(WorkerId) -> Option<watch::Receiver<bool>>,
) -> Hub {
    let shape = Shape::new(at.offered, w.contract_mode());
    let keys = keys(w);
    for k in 0..cfg.workers {
        let source = match at.recorded {
            Some(recorded) => {
                let ops: VecDeque<BallastOp> = recorded
                    .iter()
                    .filter_map(BallastOp::of)
                    .filter(|(worker, _)| *worker == k)
                    .map(|(_, op)| op)
                    .collect();
                let after = at.fresh.zip(at.at_point.clone()).map(|(f, gate)| {
                    let rng = Choices::live(f.fork(&format!("ballast/{k}")));
                    let prefix: Vec<BallastOp> = ops.iter().cloned().collect();
                    Resumed::new(Drawer::resumed(cfg, k, shape.transactions(), rng, &prefix), gate)
                });
                Source::Recorded(ops, after)
            }
            None => Source::Drawn(Drawer::new(
                cfg,
                k,
                shape.transactions(),
                Choices::live(at.root.fork(&format!("ballast/{k}"))),
            )),
        };
        let me = WorkerId(at.first + k);
        let task = Task {
            k,
            me,
            source,
            hub: hub.clone(),
            pool: at.pool.clone(),
            log: at.log.clone(),
            shape: shape.clone(),
            keys: keys.clone(),
            deadline: at.deadline,
            serving: serving(me),
        };
        tokio::spawn(task.run());
    }
    Hub::default()
}
fn ended(r: Result<Reply, workloads::SessionError>) -> Result<Answer, Outcome> {
    match r {
        Ok(Reply::Ok { answer }) => Ok(answer),
        Ok(Reply::Err(f)) if f.certainty == Certainty::Definite => Err(Outcome::Fail),
        _ => Err(Outcome::Info),
    }
}
async fn perform<S: Session>(
    s: &mut S,
    shape: &Shape,
    k: u32,
    op: &BallastOp,
    keys: &Keys,
) -> (Outcome, Option<Found>) {
    match op {
        BallastOp::Write(puts) => (write(s, shape, k, puts, keys).await, None),
        BallastOp::Read(entry) => match read(s, shape, *entry, keys).await {
            Ok(found) => (Outcome::Ok, Some(found)),
            Err(_) => (Outcome::Fail, None),
        },
    }
}
async fn write<S: Session>(s: &mut S, shape: &Shape, k: u32, puts: &[Put], keys: &Keys) -> Outcome {
    let value = |p: &Put| {
        let header = Header {
            workload: WorkloadCode::BALLAST,
            key: p.entry,
            writer: TxnId(u64::from(k)),
            seq: u32::try_from(p.version).unwrap_or(u32::MAX),
            prev: None,
        };
        let pad = p.bytes.saturating_sub(u32::try_from(OVERHEAD).unwrap_or(u32::MAX));
        value::encode(&header, &[], pad)
    };
    let Some(mode) = &shape.mode else {
        let Some(p) = puts.first() else { return Outcome::Ok };
        let put = Op::Put { key: Bytes(keys(p.entry)), value: Bytes(value(p)) };
        return match ended(s.call(put).await) {
            Ok(Answer::Committed { .. }) => Outcome::Ok,
            Ok(_) => Outcome::Info,
            Err(o) => o,
        };
    };
    if let Err(o) = ended(s.call(Op::Begin { write: true, mode: mode.clone() }).await) {
        return o;
    }
    for p in puts {
        let put = Op::Put { key: Bytes(keys(p.entry)), value: Bytes(value(p)) };
        match ended(s.call(put).await) {
            Ok(Answer::Done) => {}
            Ok(_) => return Outcome::Info,
            Err(o) => {
                if o == Outcome::Fail {
                    let _ = s.call(Op::Abort).await;
                }
                return o;
            }
        }
    }
    match ended(s.call(Op::Commit).await) {
        Ok(Answer::Committed { .. }) => Outcome::Ok,
        Ok(_) => Outcome::Info,
        Err(o) => o,
    }
}
async fn read<S: Session>(
    s: &mut S,
    shape: &Shape,
    entry: u64,
    keys: &Keys,
) -> Result<Found, Outcome> {
    let get = Op::Get { key: Bytes(keys(entry)) };
    let alone = shape.read_alone || shape.mode.is_none();
    let answer = if alone {
        ended(s.call(get).await)?
    } else {
        let mode = shape.mode.clone().unwrap_or_default();
        ended(s.call(Op::Begin { write: false, mode }).await)?;
        let a = ended(s.call(get).await)?;
        ended(s.call(Op::Commit).await)?;
        a
    };
    let Answer::Value { value } = answer else { return Err(Outcome::Info) };
    Ok(match value {
        None => Found::Absent,
        Some(b) => {
            match value::decode(&b.0, Expect { workload: WorkloadCode::BALLAST, key: Some(entry) })
            {
                Ok(d) => Found::Version { version: u64::from(d.header.seq) },
                Err(c) => Found::Damaged { why: format!("{c:?}") },
            }
        }
    })
}
