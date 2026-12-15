use super::{Intent, Internal, Reads, Step, Traced, Ver};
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
    w: &'a Internal,
    session: &'a mut S,
    txn: TxnId,
    seq: u32,
    mops: Vec<Mop>,
    marks: Vec<usize>,
    reads: Reads,
}
pub(super) async fn execute<S: Session>(
    w: &Internal,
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
            match *step {
                Step::Get { key } => {
                    self.read(key).await?;
                }
                Step::Put { key, pad } => {
                    let found = self.read(key).await?;
                    self.write(key, found, pad).await?;
                }
                Step::Delete { key } => {
                    self.read(key).await?;
                    let k = self.w.key(key);
                    self.note(Mop::Delete { key: Key(k.clone()) });
                    self.reads.trace.push(Traced::Deleted { key });
                    self.done(Op::Delete { key: Bytes(k) }).await?;
                }
                Step::DeleteRange { lo, hi } => {
                    let found = self.scan(lo, hi).await?;
                    let (l, h) = (self.w.key(lo), self.w.key(hi));
                    self.reads.trace.push(Traced::DeletedRange { lo, hi });
                    if self.w.inner.delete_range {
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
                Step::Scan { lo, hi } => {
                    self.scan(lo, hi).await?;
                }
                Step::Savepoint => {
                    self.done(Op::Savepoint).await?;
                    self.marks.push(self.mops.len());
                    self.reads.trace.push(Traced::Savepoint);
                }
                Step::RollbackTo => {
                    self.done(Op::RollbackTo).await?;
                    let at = self.marks.last().copied().unwrap_or(self.mops.len());
                    self.mops.truncate(at);
                    self.session.truncate_record(at);
                    self.reads.trace.push(Traced::RolledBack);
                }
                Step::Release => {
                    self.done(Op::Release).await?;
                    self.marks.pop();
                    self.reads.trace.push(Traced::Released);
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
        self.note(Mop::Read { key: Key(key), version, elements: Vec::new() });
        let saw = version.map(|v| Ver { writer: v.writer, seq: v.seq });
        self.reads.trace.push(Traced::Read { key: id, saw });
        Ok(version)
    }
    async fn write(&mut self, id: u64, found: Option<VersionRef>, pad: u32) -> Result<(), Stop> {
        let header = Header {
            workload: WorkloadCode::INTERNAL,
            key: id,
            writer: self.txn,
            seq: self.seq,
            prev: found.map(|v| Prev { writer: v.writer, seq: v.seq, how: Learnt::InTxn }),
        };
        self.seq += 1;
        let key = self.w.key(id);
        let v = value::encode(&header, &[], pad);
        let version = header.version();
        self.note(Mop::Write { key: Key(key.clone()), version });
        let traced = Ver { writer: version.writer, seq: version.seq };
        self.reads.trace.push(Traced::Wrote { key: id, version: traced });
        self.done(Op::Put { key: Bytes(key), value: Bytes(v) }).await
    }
    async fn scan(&mut self, lo: u64, hi: u64) -> Result<Vec<Vec<u8>>, Stop> {
        let (l, h) = (self.w.key(lo), self.w.key(hi));
        let page = self.w.settings().page;
        let mut rows: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut after: Option<Bytes> = None;
        loop {
            let op = Op::Scan {
                lo: Bytes(l.clone()),
                hi: Bytes(h.clone()),
                limit: None,
                reverse: false,
                page,
                after: after.clone(),
            };
            let Answer::Page { rows: got, next } = self.call(op).await? else {
                return Err(Stop::BadAnswer);
            };
            rows.extend(got.into_iter().map(|(k, v)| (k.0, v.0)));
            let Some(next) = next else { break };
            let moves = after.as_ref().is_none_or(|a| next.0 > a.0);
            if !moves || next.0 < l || next.0 >= h {
                break;
            }
            after = Some(next);
        }
        let mut versions = Vec::with_capacity(rows.len());
        let mut traced = Vec::with_capacity(rows.len());
        for (k, v) in &rows {
            let version = self.decode(k, v)?;
            versions.push((Key(k.clone()), version));
            if let Some(id) = self.w.key_id(k) {
                traced.push((id, Ver { writer: version.writer, seq: version.seq }));
            }
        }
        self.note(Mop::Scan {
            range: KeyRange::half_open(l, h),
            limit: None,
            reverse: false,
            rows: versions,
        });
        self.reads.trace.push(Traced::Scanned { lo, hi, rows: traced });
        Ok(rows.into_iter().map(|(k, _)| k).collect())
    }
}
