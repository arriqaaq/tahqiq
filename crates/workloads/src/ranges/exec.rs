use super::{Intent, Ranges, Step};
use crate::register::{ReadValue, Reads};
use crate::session::{Session, SessionError};
use crate::value::{self, Corrupt, CorruptRead, Header, Learnt, Prev, WorkloadCode};
use crate::workload::Execution;
use history::{Key, KeyRange, Mop, Observed, Outcome, VersionRef};
use types::TxnId;
use wire::{Answer, Bytes, Certainty, Op, Outcome as Reply, Refusal};
enum Stop {
    Refused(Refusal),
    Session(SessionError),
    BadAnswer,
    Corrupt,
}
struct Run<'a, S> {
    w: &'a Ranges,
    session: &'a mut S,
    txn: TxnId,
    seq: u32,
    mops: Vec<Mop>,
    reads: Reads,
}
pub(super) async fn execute<S: Session>(
    w: &Ranges,
    session: &mut S,
    txn: TxnId,
    intent: &Intent,
) -> Execution<Reads> {
    let read_only = intent.read_only();
    let mut r = Run { w, session, txn, seq: 0, mops: Vec::new(), reads: Reads::default() };
    let (outcome, error) = match r.transaction(&intent.steps, read_only).await {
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
    async fn transaction(&mut self, steps: &[Step], read_only: bool) -> Result<(), Stop> {
        let mode = self.w.mode().to_string();
        self.call(Op::Begin { write: !read_only, mode }).await?;
        if let Err(stop) = self.steps(steps).await {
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
            match *step {
                Step::Get { key } => {
                    self.read(key).await?;
                }
                Step::Put { key, pad } => {
                    let found = self.read(key).await?;
                    let prev =
                        found.map(|v| Prev { writer: v.writer, seq: v.seq, how: Learnt::InTxn });
                    self.put(key, prev, pad).await?;
                }
                Step::Insert { key, pad } => {
                    if self.read(key).await?.is_none() {
                        self.insert(key, pad).await?;
                    }
                }
                Step::Delete { key } => {
                    self.read(key).await?;
                    let k = self.w.key(key);
                    self.note(Mop::Delete { key: Key(k.clone()) });
                    self.done(Op::Delete { key: Bytes(k) }).await?;
                }
                Step::DeleteRange { lo, hi } => {
                    let found = self.scan(lo, hi, None, false).await?;
                    let (lo, hi) = (self.w.key(lo), self.w.key(hi));
                    if self.w.inner.delete_range {
                        self.note(Mop::DeleteRange {
                            range: KeyRange::half_open(lo.clone(), hi.clone()),
                        });
                        self.done(Op::DeleteRange { lo: Bytes(lo), hi: Bytes(hi) }).await?;
                    } else {
                        for k in found {
                            self.note(Mop::Delete { key: Key(k.clone()) });
                            self.done(Op::Delete { key: Bytes(k) }).await?;
                        }
                    }
                }
                Step::Scan { lo, hi, limit, reverse } => {
                    self.scan(lo, hi, limit, reverse).await?;
                }
                Step::Count { lo, hi } => {
                    let (lo, hi) = (self.w.key(lo), self.w.key(hi));
                    let op = Op::Count { lo: Bytes(lo.clone()), hi: Bytes(hi.clone()) };
                    let Answer::Count { count } = self.call(op).await? else {
                        return Err(Stop::BadAnswer);
                    };
                    self.note(Mop::Count { range: KeyRange::half_open(lo, hi), count });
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
    async fn read(&mut self, id: u64) -> Result<Option<VersionRef>, Stop> {
        let key = self.w.key(id);
        let Answer::Value { value } = self.call(Op::Get { key: Bytes(key.clone()) }).await? else {
            return Err(Stop::BadAnswer);
        };
        let version = match &value {
            None => None,
            Some(b) => Some(self.decode(&key, &b.0)?),
        };
        let value = value.map(|b| history::Bytes(b.0));
        self.reads.reads.push(ReadValue { key: Key(key.clone()), value });
        self.note(Mop::Read { key: Key(key), version, elements: Vec::new() });
        Ok(version)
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
            workload: WorkloadCode::RANGES,
            key: id,
            writer: self.txn,
            seq: self.seq,
            prev,
        };
        self.seq += 1;
        h
    }
    async fn put(&mut self, id: u64, prev: Option<Prev>, pad: u32) -> Result<(), Stop> {
        let header = self.header(id, prev);
        let key = self.w.key(id);
        let v = value::encode(&header, &[], pad);
        self.note(Mop::Write { key: Key(key.clone()), version: header.version() });
        self.done(Op::Put { key: Bytes(key), value: Bytes(v) }).await
    }
    async fn insert(&mut self, id: u64, pad: u32) -> Result<(), Stop> {
        let header = self.header(id, None);
        let key = self.w.key(id);
        let v = value::encode(&header, &[], pad);
        let version = header.version();
        self.note(Mop::Cas { key: Key(key.clone()), expected: None, version, applied: true });
        self.done(Op::Insert { key: Bytes(key), value: Bytes(v) }).await
    }
}
