use super::{Intent, ModelWorkload, Step};
use crate::register::{ReadValue, Reads};
use crate::session::{Session, SessionError};
use crate::value::{self, Corrupt, CorruptRead, Header, Learnt, Prev, WorkloadCode};
use crate::workload::Execution;
use history::{Key, KeyRange, Mop, Observed, Outcome, VersionRef};
use types::TxnId;
use wire::{Answer, Bytes, Certainty, Op, OpKind, Outcome as Reply, Refusal};
enum Stop {
    Refused(Refusal),
    Session(SessionError),
    BadAnswer,
    Corrupt,
}
struct Run<'a, S> {
    w: &'a ModelWorkload,
    session: &'a mut S,
    txn: TxnId,
    seq: u32,
    mops: Vec<Mop>,
    marks: Vec<usize>,
    reads: Reads,
}
pub(super) async fn execute<S: Session>(
    w: &ModelWorkload,
    session: &mut S,
    txn: TxnId,
    intent: &Intent,
) -> Execution<Reads> {
    let read_only = intent.read_only();
    let mut r = Run {
        w,
        session,
        txn,
        seq: 0,
        mops: Vec::new(),
        marks: Vec::new(),
        reads: Reads::default(),
    };
    let (outcome, error) = match r.transaction(intent, read_only).await {
        Ok(()) => (Outcome::Ok, None),
        Err(Stop::Refused(f)) => {
            let o = if f.certainty == Certainty::Definite { Outcome::Fail } else { Outcome::Info };
            (o, Some(f.name))
        }
        Err(Stop::Session(e)) => (Outcome::Info, Some(e.name().to_string())),
        Err(Stop::BadAnswer) => (Outcome::Info, Some("bad-answer".to_string())),
        Err(Stop::Corrupt) => (Outcome::Fail, Some(Corrupt::CLASS.to_string())),
    };
    let outcome = if outcome == Outcome::Info && read_only { Outcome::Fail } else { outcome };
    Execution { outcome, value: r.reads, error, observed: Observed::new(r.mops, outcome) }
}
impl<S: Session> Run<'_, S> {
    async fn transaction(&mut self, intent: &Intent, read_only: bool) -> Result<(), Stop> {
        let mode = self.w.mode().to_string();
        self.call(Op::Begin { write: !read_only, mode }).await?;
        if let Err(stop) = self.steps(&intent.steps).await {
            if !matches!(stop, Stop::Session(_)) {
                let _ = self.session.call(Op::Abort).await;
            }
            return Err(stop);
        }
        match self.call(Op::Commit).await? {
            Answer::Committed { .. } => Ok(()),
            _ => Err(Stop::BadAnswer),
        }
    }
    async fn steps(&mut self, steps: &[Step]) -> Result<(), Stop> {
        for step in steps {
            match step {
                Step::Get { key } => {
                    self.read(*key, false).await?;
                }
                Step::GetLocked { key } => {
                    self.read(*key, true).await?;
                }
                Step::GetMany { keys } => self.read_many(keys).await?,
                Step::Put { key, pad } => {
                    let (found, _) = self.read(*key, false).await?;
                    let prev = found.map(|v| prev(v, Learnt::InTxn));
                    let header = self.header(*key, prev);
                    let k = self.w.key(*key);
                    let v = value::encode(&header, &[], *pad);
                    self.note(Mop::Write { key: Key(k.clone()), version: header.version() });
                    self.done(Op::Put { key: Bytes(k), value: Bytes(v) }).await?;
                }
                Step::Insert { key, pad } => {
                    if self.read(*key, false).await?.0.is_none() {
                        let header = self.header(*key, None);
                        let k = self.w.key(*key);
                        let v = value::encode(&header, &[], *pad);
                        let version = header.version();
                        self.note(Mop::Cas {
                            key: Key(k.clone()),
                            expected: None,
                            version,
                            applied: true,
                        });
                        self.done(Op::Insert { key: Bytes(k), value: Bytes(v) }).await?;
                    }
                }
                Step::Cas { key, pad } => {
                    let (found, bytes) = self.read(*key, false).await?;
                    let header = self.header(*key, found.map(|v| prev(v, Learnt::Cas)));
                    let k = self.w.key(*key);
                    let v = value::encode(&header, &[], *pad);
                    let version = header.version();
                    self.note(Mop::Cas {
                        key: Key(k.clone()),
                        expected: found,
                        version,
                        applied: true,
                    });
                    let op = Op::Cas {
                        key: Bytes(k),
                        expected: bytes.map(Bytes),
                        value: Some(Bytes(v)),
                    };
                    self.done(op).await?;
                }
                Step::Delete { key } => {
                    self.read(*key, false).await?;
                    let k = self.w.key(*key);
                    self.note(Mop::Delete { key: Key(k.clone()) });
                    self.done(Op::Delete { key: Bytes(k) }).await?;
                }
                Step::DeleteRange { lo, hi } => {
                    let found = self.scan(*lo, *hi, None, false).await?;
                    let (l, h) = (self.w.key(*lo), self.w.key(*hi));
                    if self.w.inner.serves(OpKind::DeleteRange) {
                        self.note(Mop::DeleteRange {
                            range: KeyRange::half_open(l.clone(), h.clone()),
                        });
                        self.done(Op::DeleteRange { lo: Bytes(l), hi: Bytes(h) }).await?;
                    } else {
                        for k in found {
                            self.note(Mop::Delete { key: Key(k.clone()) });
                            self.done(Op::Delete { key: Bytes(k) }).await?;
                        }
                    }
                }
                Step::Scan { lo, hi, limit, reverse } => {
                    self.scan(*lo, *hi, *limit, *reverse).await?;
                }
                Step::Count { lo, hi } => {
                    let (l, h) = (self.w.key(*lo), self.w.key(*hi));
                    let op = Op::Count { lo: Bytes(l.clone()), hi: Bytes(h.clone()) };
                    let Answer::Count { count } = self.call(op).await? else {
                        return Err(Stop::BadAnswer);
                    };
                    self.note(Mop::Count { range: KeyRange::half_open(l, h), count });
                }
                Step::Savepoint => {
                    self.done(Op::Savepoint).await?;
                    self.marks.push(self.mops.len());
                }
                Step::RollbackTo => {
                    self.done(Op::RollbackTo).await?;
                    let at = self.marks.last().copied().unwrap_or(self.mops.len());
                    self.mops.truncate(at);
                    self.session.truncate_record(at);
                }
                Step::Release => {
                    self.done(Op::Release).await?;
                    self.marks.pop();
                }
            }
        }
        Ok(())
    }
    async fn call(&mut self, op: Op) -> Result<Answer, Stop> {
        let kind = op.kind();
        match self.session.call(op).await {
            Ok(Reply::Ok { answer }) if answer.fits_op(kind, false) => Ok(answer),
            Ok(Reply::Ok { .. }) => Err(Stop::BadAnswer),
            Ok(Reply::Err(r)) => Err(Stop::Refused(r)),
            Err(e) => Err(Stop::Session(e)),
        }
    }
    async fn done(&mut self, op: Op) -> Result<(), Stop> {
        match self.call(op).await? {
            Answer::Done => Ok(()),
            _ => Err(Stop::BadAnswer),
        }
    }
    fn note(&mut self, m: Mop) {
        self.session.record(&m);
        self.mops.push(m);
    }
    fn decode(&mut self, key: &[u8], bytes: &[u8]) -> Result<VersionRef, Stop> {
        match self.w.decode(key, bytes) {
            Ok(h) => Ok(h.version()),
            Err(corrupt) => {
                let key = Key(key.to_vec());
                self.reads.corrupt = Some(CorruptRead { key, corrupt, len: bytes.len() as u64 });
                Err(Stop::Corrupt)
            }
        }
    }
    fn found(
        &mut self,
        key: Vec<u8>,
        value: Option<wire::Bytes>,
    ) -> Result<(Option<VersionRef>, Option<Vec<u8>>), Stop> {
        let version = match &value {
            None => None,
            Some(b) => Some(self.decode(&key, &b.0)?),
        };
        let bytes = value.map(|b| b.0);
        let kept = bytes.clone().map(history::Bytes);
        self.reads.reads.push(ReadValue { key: Key(key.clone()), value: kept });
        self.note(Mop::Read { key: Key(key), version, elements: Vec::new() });
        Ok((version, bytes))
    }
    async fn read(
        &mut self,
        id: u64,
        locked: bool,
    ) -> Result<(Option<VersionRef>, Option<Vec<u8>>), Stop> {
        let key = self.w.key(id);
        let op = if locked {
            Op::GetLocked { key: Bytes(key.clone()) }
        } else {
            Op::Get { key: Bytes(key.clone()) }
        };
        let Answer::Value { value } = self.call(op).await? else {
            return Err(Stop::BadAnswer);
        };
        self.found(key, value)
    }
    async fn read_many(&mut self, ids: &[u64]) -> Result<(), Stop> {
        let keys: Vec<Vec<u8>> = ids.iter().map(|id| self.w.key(*id)).collect();
        let op = Op::GetMany { keys: keys.iter().map(|k| Bytes(k.clone())).collect() };
        let Answer::Values { values } = self.call(op).await? else {
            return Err(Stop::BadAnswer);
        };
        if values.len() != keys.len() {
            return Err(Stop::BadAnswer);
        }
        for (k, v) in keys.into_iter().zip(values) {
            self.found(k, v)?;
        }
        Ok(())
    }
    async fn scan(
        &mut self,
        lo: u64,
        hi: u64,
        limit: Option<u32>,
        reverse: bool,
    ) -> Result<Vec<Vec<u8>>, Stop> {
        let (lo, hi) = (self.w.key(lo), self.w.key(hi));
        let page = self.w.settings().page;
        let mut rows: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut after: Option<Bytes> = None;
        loop {
            let left =
                limit.map(|l| l.saturating_sub(u32::try_from(rows.len()).unwrap_or(u32::MAX)));
            if left == Some(0) {
                break;
            }
            let op = Op::Scan {
                lo: Bytes(lo.clone()),
                hi: Bytes(hi.clone()),
                limit: left,
                reverse,
                page,
                after: after.clone(),
            };
            let Answer::Page { rows: got, next } = self.call(op).await? else {
                return Err(Stop::BadAnswer);
            };
            rows.extend(got.into_iter().map(|(k, v)| (k.0, v.0)));
            let Some(next) = next else { break };
            let moves = match &after {
                None => true,
                Some(a) if reverse => next.0 < a.0,
                Some(a) => next.0 > a.0,
            };
            if !moves || next.0 < lo || next.0 >= hi {
                break;
            }
            after = Some(next);
        }
        let mut versions = Vec::with_capacity(rows.len());
        for (k, v) in &rows {
            let version = self.decode(k, v)?;
            self.reads
                .reads
                .push(ReadValue { key: Key(k.clone()), value: Some(history::Bytes(v.clone())) });
            versions.push((Key(k.clone()), version));
        }
        let range = KeyRange::half_open(lo, hi);
        self.note(Mop::Scan { range, limit, reverse, rows: versions });
        Ok(rows.into_iter().map(|(k, _)| k).collect())
    }
    fn header(&mut self, id: u64, prev: Option<Prev>) -> Header {
        let h = Header {
            workload: WorkloadCode::MODEL,
            key: id,
            writer: self.txn,
            seq: self.seq,
            prev,
        };
        self.seq += 1;
        h
    }
}
fn prev(v: VersionRef, how: Learnt) -> Prev {
    Prev { writer: v.writer, seq: v.seq, how }
}
