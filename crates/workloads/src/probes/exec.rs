use super::catalogue::{Kind, SLOTS, Step};
use super::{Intent, Probes, Reads, Recovery, Traced, Ver};
use crate::session::{Session, SessionError};
use crate::value::{self, Corrupt, CorruptRead, Learnt, Prev, WorkloadCode};
use crate::workload::Execution;
use history::{Key, KeyRange, Mop, Observed, Outcome, VersionRef};
use types::TxnId;
use wire::{Answer, Bytes, Certainty, Op, Outcome as Reply, Refusal};
enum Stop {
    Refused(Refusal),
    Session(SessionError),
    BadAnswer,
    Corrupt,
    Aborted,
}
pub const ABORTED: &str = "aborted";
struct Run<'a, S> {
    w: &'a Probes,
    session: &'a mut S,
    txn: TxnId,
    seq: u32,
    mops: Vec<Mop>,
    reads: Reads,
}
pub(super) async fn execute<S: Session>(
    w: &Probes,
    session: &mut S,
    txn: TxnId,
    intent: &Intent,
) -> Execution<Reads> {
    let read_only = w.read_only_intent(intent);
    let mut r = Run { w, session, txn, seq: 0, mops: Vec::new(), reads: Reads::default() };
    let result = match intent {
        Intent::Setup { probe, kind } => r.setup(*probe, *kind).await,
        Intent::Role { probe, kind, role } => r.role(*probe, *kind, *role).await,
        Intent::Final { probe, .. } => r.last(*probe).await,
        Intent::Recover(how) => r.recover(how).await,
    };
    let (outcome, error) = match result {
        Ok(()) => (Outcome::Ok, None),
        Err(Stop::Aborted) => (Outcome::Fail, Some(ABORTED.to_string())),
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
    async fn transaction(&mut self, write: bool, steps: &[Step], probe: u64) -> Result<(), Stop> {
        self.call(Op::Begin { write, mode: self.w.mode().to_string() }).await?;
        for step in steps {
            if let Err(stop) = self.step(probe, *step).await {
                if !matches!(stop, Stop::Session(_)) {
                    let _ = self.session.call(Op::Abort).await;
                }
                return Err(stop);
            }
        }
        self.commit().await
    }
    async fn setup(&mut self, probe: u64, kind: Kind) -> Result<(), Stop> {
        let steps: Vec<Step> = kind.setup().iter().map(|s| Step::Write(*s)).collect();
        self.transaction(true, &steps, probe).await
    }
    async fn last(&mut self, probe: u64) -> Result<(), Stop> {
        let steps: Vec<Step> = (0..SLOTS).map(Step::Read).collect();
        self.transaction(false, &steps, probe).await
    }
    async fn recover(&mut self, how: &Recovery) -> Result<(), Stop> {
        self.call(Op::Begin { write: false, mode: self.w.mode().to_string() }).await?;
        let r = match how {
            Recovery::Scan => {
                let (lo, hi) = self.w.space().range();
                self.scan(lo, hi).await.map(|_| ())
            }
            Recovery::Get(ids) => {
                let mut r = Ok(());
                for id in ids {
                    if let Err(e) = self.read_id(*id).await {
                        r = Err(e);
                        break;
                    }
                }
                r
            }
        };
        if let Err(stop) = r {
            if !matches!(stop, Stop::Session(_)) {
                let _ = self.session.call(Op::Abort).await;
            }
            return Err(stop);
        }
        self.commit().await
    }
    async fn role(&mut self, probe: u64, kind: Kind, role: u8) -> Result<(), Stop> {
        let w = self.w;
        let part = w.inner.scripts.join(probe, role, || kind.cursor());
        let mut open = false;
        for (at, step) in kind.steps_of(role) {
            part.wait(self.session, at, w.patience()).await;
            let r = match step {
                Step::Begin => {
                    let write = kind.writes(role);
                    let r = self.call(Op::Begin { write, mode: self.w.mode().to_string() }).await;
                    open = r.is_ok();
                    r.map(|_| ())
                }
                Step::Commit => self.commit().await,
                Step::Abort => match self.call(Op::Abort).await {
                    Ok(Answer::Done) => Err(Stop::Aborted),
                    Ok(_) => Err(Stop::BadAnswer),
                    Err(e) => Err(e),
                },
                other => self.step(probe, other).await,
            };
            part.answered(at);
            if let Err(stop) = r {
                let ends = matches!(step, Step::Begin | Step::Commit | Step::Abort);
                if open && !ends && !matches!(stop, Stop::Session(_)) {
                    let _ = self.session.call(Op::Abort).await;
                }
                return Err(stop);
            }
        }
        Ok(())
    }
    async fn step(&mut self, probe: u64, step: Step) -> Result<(), Stop> {
        match step {
            Step::Read(slot) => self.read(probe, slot).await.map(|_| ()),
            Step::Write(slot) => {
                let found = self.read(probe, slot).await?;
                self.write(probe, slot, found).await
            }
            Step::Scan => {
                let first = probe * u64::from(SLOTS);
                let (lo, hi) = (self.w.key(first), self.w.key(first + u64::from(SLOTS)));
                let rows = self.scan(lo, hi).await?;
                let rows = rows
                    .into_iter()
                    .filter_map(|(k, v)| {
                        let id = self.w.key_id(&k)?;
                        let slot = u8::try_from(id.checked_sub(first)?).ok()?;
                        Some((slot, Ver { writer: v.writer, seq: v.seq }))
                    })
                    .collect();
                self.reads.trace.push(Traced::Scanned { rows });
                Ok(())
            }
            Step::Begin | Step::Commit | Step::Abort => Err(Stop::BadAnswer),
        }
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
    async fn commit(&mut self) -> Result<(), Stop> {
        match self.call(Op::Commit).await? {
            Answer::Committed { .. } => Ok(()),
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
    async fn read_id(&mut self, id: u64) -> Result<Option<VersionRef>, Stop> {
        let key = self.w.key(id);
        let Answer::Value { value } = self.call(Op::Get { key: Bytes(key.clone()) }).await? else {
            return Err(Stop::BadAnswer);
        };
        let version = match &value {
            None => None,
            Some(b) => Some(self.decode(&key, &b.0)?),
        };
        self.note(Mop::Read { key: Key(key), version, elements: Vec::new() });
        Ok(version)
    }
    async fn read(&mut self, probe: u64, slot: u8) -> Result<Option<VersionRef>, Stop> {
        let version = self.read_id(probe * u64::from(SLOTS) + u64::from(slot)).await?;
        let saw = version.map(|v| Ver { writer: v.writer, seq: v.seq });
        self.reads.trace.push(Traced::Read { slot, saw });
        Ok(version)
    }
    async fn write(&mut self, probe: u64, slot: u8, found: Option<VersionRef>) -> Result<(), Stop> {
        let id = probe * u64::from(SLOTS) + u64::from(slot);
        let header = value::Header {
            workload: WorkloadCode::PROBES,
            key: id,
            writer: self.txn,
            seq: self.seq,
            prev: found.map(|v| Prev { writer: v.writer, seq: v.seq, how: Learnt::InTxn }),
        };
        self.seq += 1;
        let key = self.w.key(id);
        let v = value::encode(&header, &[], 0);
        let version = header.version();
        self.note(Mop::Write { key: Key(key.clone()), version });
        self.reads.trace.push(Traced::Wrote {
            slot,
            version: Ver { writer: version.writer, seq: version.seq },
            prev: found.map(|p| Ver { writer: p.writer, seq: p.seq }),
        });
        match self.call(Op::Put { key: Bytes(key), value: Bytes(v) }).await? {
            Answer::Done => Ok(()),
            _ => Err(Stop::BadAnswer),
        }
    }
    async fn scan(&mut self, l: Vec<u8>, h: Vec<u8>) -> Result<Vec<(Vec<u8>, VersionRef)>, Stop> {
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
        for (k, v) in &rows {
            let version = self.decode(k, v)?;
            versions.push((Key(k.clone()), version));
        }
        self.note(Mop::Scan {
            range: KeyRange::half_open(l, h),
            limit: None,
            reverse: false,
            rows: versions.clone(),
        });
        Ok(versions.into_iter().map(|(k, v)| (k.0, v)).collect())
    }
}
