use crate::session::{Session, SessionError};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;
use wire::{Answer, Bytes, Capabilities, Op, OpKind, Outcome, Refusal};
type Map = BTreeMap<Vec<u8>, Vec<u8>>;
#[derive(Debug, Clone, Default)]
pub struct FakeStore {
    data: Arc<Mutex<Map>>,
    clock: Arc<Mutex<u64>>,
}
impl FakeStore {
    #[must_use]
    pub fn new() -> FakeStore {
        FakeStore::default()
    }
    fn lock(&self) -> MutexGuard<'_, Map> {
        self.data.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    #[must_use]
    pub fn session(&self) -> FakeSession {
        self.session_with(FakeStore::capabilities())
    }
    #[must_use]
    pub fn session_with(&self, caps: Capabilities) -> FakeSession {
        FakeSession {
            store: self.clone(),
            caps,
            txn: None,
            lost: false,
            faults: Vec::new(),
            seen: BTreeMap::new(),
            calls: Vec::new(),
            timer: DEFAULT_TIMER_POLLS,
            published: 0,
        }
    }
    #[must_use]
    pub fn capabilities() -> Capabilities {
        use OpKind::*;
        Capabilities {
            ops: [Begin, Commit, Abort, Get, GetLocked, Put, Delete, Scan].into_iter().collect(),
            autocommit: [Get, Put, Delete, Scan].into_iter().collect(),
            modes: ["serializable".to_string()].into_iter().collect(),
            controls: Default::default(),
        }
    }
    #[must_use]
    pub fn ranges_capabilities() -> Capabilities {
        use OpKind::*;
        Capabilities {
            ops: [Begin, Commit, Abort, Get, Put, Insert, Delete, DeleteRange, Scan, Count]
                .into_iter()
                .collect(),
            autocommit: Default::default(),
            modes: ["serializable".to_string()].into_iter().collect(),
            controls: Default::default(),
        }
    }
    #[must_use]
    pub fn acks_capabilities() -> Capabilities {
        use OpKind::*;
        Capabilities {
            ops: [Begin, Commit, Abort, Publish, AwaitAck, Get, Put, Scan].into_iter().collect(),
            autocommit: Default::default(),
            modes: ["serializable".to_string()].into_iter().collect(),
            controls: Default::default(),
        }
    }
    #[must_use]
    pub fn autocommit_capabilities() -> Capabilities {
        use OpKind::*;
        Capabilities {
            ops: Default::default(),
            autocommit: [Get, Put, Cas, Delete].into_iter().collect(),
            modes: Default::default(),
            controls: Default::default(),
        }
    }
    pub fn set_clock(&self, last: u64) {
        *self.clock.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = last;
    }
    #[must_use]
    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.lock().get(key).cloned()
    }
    pub fn put(&self, key: &[u8], value: &[u8]) {
        self.lock().insert(key.to_vec(), value.to_vec());
    }
    pub fn delete(&self, key: &[u8]) {
        self.lock().remove(key);
    }
    #[must_use]
    pub fn contents(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.lock().iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum Fault {
    Refuse(Refusal),
    RefuseAfter(Refusal),
    Answer(Answer),
    Session(SessionError),
}
#[derive(Debug, Default)]
struct Txn {
    snapshot: Map,
    writes: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    saves: Vec<BTreeMap<Vec<u8>, Option<Vec<u8>>>>,
}
impl Txn {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        match self.writes.get(key) {
            Some(w) => w.clone(),
            None => self.snapshot.get(key).cloned(),
        }
    }
    fn view(&self) -> Map {
        let mut m = self.snapshot.clone();
        for (k, w) in &self.writes {
            match w {
                Some(v) => m.insert(k.clone(), v.clone()),
                None => m.remove(k),
            };
        }
        m
    }
}
#[derive(Debug)]
pub struct FakeSession {
    store: FakeStore,
    caps: Capabilities,
    txn: Option<Txn>,
    lost: bool,
    faults: Vec<(OpKind, usize, Fault)>,
    seen: BTreeMap<OpKind, usize>,
    calls: Vec<Op>,
    timer: u32,
    published: u64,
}
pub const DEFAULT_TIMER_POLLS: u32 = 8;
impl FakeSession {
    #[must_use]
    pub fn fault(mut self, kind: OpKind, nth: usize, fault: Fault) -> FakeSession {
        self.faults.push((kind, nth, fault));
        self
    }
    #[must_use]
    pub fn timer(mut self, polls: u32) -> FakeSession {
        self.timer = polls;
        self
    }
    #[must_use]
    pub fn calls(&self) -> &[Op] {
        &self.calls
    }
    #[must_use]
    pub fn kinds(&self) -> Vec<OpKind> {
        self.calls.iter().map(Op::kind).collect()
    }
    #[must_use]
    pub fn in_txn(&self) -> bool {
        self.txn.is_some()
    }
    fn serve(&mut self, op: Op) -> Result<Outcome, SessionError> {
        let kind = op.kind();
        self.calls.push(op.clone());
        if self.lost {
            return Err(SessionError::Lost { detail: "lost earlier".into() });
        }
        let n = self.seen.entry(kind).or_insert(0);
        let nth = *n;
        *n += 1;
        let fault =
            self.faults.iter().find(|(k, i, _)| *k == kind && *i == nth).map(|f| f.2.clone());
        match fault {
            Some(Fault::Refuse(r)) => {
                if matches!(kind, OpKind::Commit | OpKind::Abort) {
                    self.txn = None;
                }
                return Ok(Outcome::Err(r));
            }
            Some(Fault::Session(e)) => {
                self.txn = None;
                self.lost = matches!(e, SessionError::Lost { .. });
                return Err(e);
            }
            Some(Fault::Answer(a)) => return Ok(Outcome::Ok { answer: a }),
            Some(Fault::RefuseAfter(r)) => {
                let _ = self.apply(op);
                return Ok(Outcome::Err(r));
            }
            None => {}
        }
        Ok(self.apply(op))
    }
    fn apply(&mut self, op: Op) -> Outcome {
        if let Err(r) = self.caps.admits(&op, self.txn.is_some()) {
            return Outcome::Err(r);
        }
        let ok = |answer| Outcome::Ok { answer };
        let in_txn = self.txn.is_some();
        match op {
            Op::Begin { .. } => {
                self.txn = Some(Txn {
                    snapshot: self.store.lock().clone(),
                    writes: BTreeMap::new(),
                    saves: Vec::new(),
                });
                ok(Answer::Done)
            }
            Op::Savepoint => match &mut self.txn {
                Some(t) => {
                    t.saves.push(t.writes.clone());
                    ok(Answer::Done)
                }
                None => Outcome::Err(Refusal::bad_call("no transaction")),
            },
            Op::RollbackTo => {
                match self.txn.as_mut().and_then(|t| t.saves.last().cloned().map(|s| (t, s))) {
                    Some((t, saved)) => {
                        t.writes = saved;
                        ok(Answer::Done)
                    }
                    None => Outcome::Err(Refusal::bad_call("no savepoint")),
                }
            }
            Op::Release => match self.txn.as_mut().and_then(|t| t.saves.pop()) {
                Some(_) => ok(Answer::Done),
                None => Outcome::Err(Refusal::bad_call("no savepoint")),
            },
            Op::Commit => {
                if let Some(t) = self.txn.take() {
                    let mut data = self.store.lock();
                    for (k, w) in t.writes {
                        match w {
                            Some(v) => data.insert(k, v),
                            None => data.remove(&k),
                        };
                    }
                }
                ok(Answer::Committed { commit_version: None })
            }
            Op::Publish => {
                let Some(t) = self.txn.take() else {
                    return Outcome::Err(Refusal::bad_call("no transaction"));
                };
                let mut data = self.store.lock();
                for (k, w) in t.writes {
                    match w {
                        Some(v) => data.insert(k, v),
                        None => data.remove(&k),
                    };
                }
                let ticket = self.published;
                self.published += 1;
                ok(Answer::Ticket { ticket })
            }
            Op::AwaitAck { .. } => ok(Answer::Committed { commit_version: None }),
            Op::Abort => {
                self.txn = None;
                ok(Answer::Done)
            }
            Op::Get { key } | Op::GetLocked { key } => {
                let value = match &self.txn {
                    Some(t) => t.get(&key),
                    None => self.store.get(&key),
                };
                ok(Answer::Value { value: value.map(Bytes) })
            }
            Op::GetMany { keys } => {
                let values = keys
                    .iter()
                    .map(|key| {
                        match &self.txn {
                            Some(t) => t.get(key),
                            None => self.store.get(key),
                        }
                        .map(Bytes)
                    })
                    .collect();
                ok(Answer::Values { values })
            }
            Op::Put { key, value } => self.write(key.into_vec(), Some(value.into_vec())),
            Op::Cas { key, expected, value } => {
                let current = match &self.txn {
                    Some(t) => t.get(&key),
                    None => self.store.get(&key),
                };
                if current != expected.map(Bytes::into_vec) {
                    return Outcome::Err(Refusal::mismatch("fake"));
                }
                self.write(key.into_vec(), value.map(Bytes::into_vec))
            }
            Op::Delete { key } => self.write(key.into_vec(), None),
            Op::Insert { key, value } => {
                let current = match &self.txn {
                    Some(t) => t.get(&key),
                    None => self.store.get(&key),
                };
                if current.is_some() {
                    return Outcome::Err(Refusal::mismatch("fake"));
                }
                self.write(key.into_vec(), Some(value.into_vec()))
            }
            Op::DeleteRange { lo, hi } => {
                let view = match &self.txn {
                    Some(t) => t.view(),
                    None => self.store.lock().clone(),
                };
                for (k, _) in view.into_iter().filter(|(k, _)| *k >= lo.0 && *k < hi.0) {
                    self.write(k, None);
                }
                let answer =
                    if in_txn { Answer::Done } else { Answer::Committed { commit_version: None } };
                ok(answer)
            }
            Op::Count { lo, hi } => {
                let view = match &self.txn {
                    Some(t) => t.view(),
                    None => self.store.lock().clone(),
                };
                let count = view.keys().filter(|k| **k >= lo.0 && **k < hi.0).count() as u64;
                ok(Answer::Count { count })
            }
            Op::Scan { lo, hi, limit, reverse, page, after } => {
                let view = match &self.txn {
                    Some(t) => t.view(),
                    None => self.store.lock().clone(),
                };
                let mut rows: Vec<(Vec<u8>, Vec<u8>)> = view
                    .into_iter()
                    .filter(|(k, _)| *k >= lo.0 && *k < hi.0)
                    .filter(|(k, _)| match &after {
                        None => true,
                        Some(a) if reverse => k.as_slice() < a.as_slice(),
                        Some(a) => k.as_slice() > a.as_slice(),
                    })
                    .collect();
                if reverse {
                    rows.reverse();
                }
                let want = limit.map_or(usize::MAX, |l| l as usize);
                let page = (page.max(1) as usize).min(want);
                let more = rows.len() > page;
                rows.truncate(page);
                let next = if more { rows.last().map(|r| Bytes(r.0.clone())) } else { None };
                let rows = rows.into_iter().map(|(k, v)| (Bytes(k), Bytes(v))).collect();
                ok(Answer::Page { rows, next })
            }
            Op::Timestamp => {
                let mut c =
                    self.store.clock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                *c += 1;
                ok(Answer::Timestamp { value: *c })
            }
            _ if in_txn => ok(Answer::Done),
            _ => Outcome::Err(Refusal::not_supported("fake")),
        }
    }
    fn write(&mut self, key: Vec<u8>, value: Option<Vec<u8>>) -> Outcome {
        match &mut self.txn {
            Some(t) => {
                t.writes.insert(key, value);
                Outcome::Ok { answer: Answer::Done }
            }
            None => {
                let mut data = self.store.lock();
                match value {
                    Some(v) => data.insert(key, v),
                    None => data.remove(&key),
                };
                Outcome::Ok { answer: Answer::Committed { commit_version: None } }
            }
        }
    }
}
impl Session for FakeSession {
    fn call(&mut self, op: Op) -> impl Future<Output = Result<Outcome, SessionError>> + Send {
        let out = self.serve(op);
        async move { out }
    }
    fn after(&self, _: Duration) -> impl Future<Output = ()> + Send + 'static {
        Polls(self.timer)
    }
}
#[derive(Debug)]
struct Polls(u32);
impl Future for Polls {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 == 0 {
            return Poll::Ready(());
        }
        self.0 -= 1;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}
pub const MAX_ROUNDS: usize = 100_000;
pub fn join_all<'a, T>(futures: Vec<Pin<Box<dyn Future<Output = T> + 'a>>>) -> Vec<T> {
    let mut futures: Vec<Option<Pin<Box<dyn Future<Output = T> + 'a>>>> =
        futures.into_iter().map(Some).collect();
    let mut out: Vec<Option<T>> = futures.iter().map(|_| None).collect();
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..MAX_ROUNDS {
        for (f, o) in futures.iter_mut().zip(out.iter_mut()) {
            if let Some(fut) = f
                && let Poll::Ready(v) = fut.as_mut().poll(&mut cx)
            {
                *o = Some(v);
                *f = None;
            }
        }
        if futures.iter().all(Option::is_none) {
            return out.into_iter().flatten().collect();
        }
    }
    panic!("join_all: not every future ended in {MAX_ROUNDS} rounds");
}
pub fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    match f.as_mut().poll(&mut cx) {
        Poll::Ready(v) => v,
        Poll::Pending => panic!("block_on: the future waited, and nothing will wake it"),
    }
}
