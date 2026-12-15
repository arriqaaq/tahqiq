use super::{Acks, Intent, Pair, Reads, Recovery, Step, Ver};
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
}
pub const UNACKNOWLEDGED: &str = "unacknowledged";
struct Run<'a, S> {
    w: &'a Acks,
    session: &'a mut S,
    txn: TxnId,
    seq: u32,
    mops: Vec<Mop>,
    reads: Reads,
}
pub(super) async fn execute<S: Session>(
    w: &Acks,
    session: &mut S,
    txn: TxnId,
    intent: &Intent,
) -> Execution<Reads> {
    let read_only = Acks::read_only_intent(intent);
    let mut r = Run { w, session, txn, seq: 0, mops: Vec::new(), reads: Reads::default() };
    let result = match intent {
        Intent::Writer(p) | Intent::Reader(p) => {
            let role = intent.part().map_or(0, |(_, role)| role);
            r.part(*p, role).await
        }
        Intent::Recover(how) => r.recover(how).await,
    };
    let (outcome, error) = match result {
        Ok(()) if !r.reads.acknowledged => (Outcome::Info, Some(UNACKNOWLEDGED.to_string())),
        Ok(()) => (Outcome::Ok, None),
        Err(Stop::Refused(f)) => {
            let o = if f.certainty == Certainty::Definite && r.reads.ticket.is_none() {
                Outcome::Fail
            } else {
                Outcome::Info
            };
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
    async fn part(&mut self, pair: Pair, role: u8) -> Result<(), Stop> {
        let w = self.w;
        let part = w.inner.scripts.join(pair.pair, role, || pair.cursor());
        let mut open = false;
        for (at, step) in pair.steps_of(role) {
            part.wait(self.session, at, w.patience()).await;
            let r = self.step(pair, role, step).await;
            part.answered(at);
            match step {
                Step::Begin => open = r.is_ok(),
                Step::Publish | Step::Commit => open = false,
                _ => {}
            }
            if let Err(stop) = r {
                if open && !matches!(stop, Stop::Session(_)) {
                    let _ = self.session.call(Op::Abort).await;
                }
                return Err(stop);
            }
        }
        Ok(())
    }
    async fn step(&mut self, pair: Pair, role: u8, step: Step) -> Result<(), Stop> {
        match step {
            Step::Begin => {
                let write = pair.writes(role);
                let mode = self.w.mode().to_string();
                self.call(Op::Begin { write, mode }).await.map(|_| ())
            }
            Step::Read(slot) => self.read(Acks::id(pair.pair, slot), slot).await.map(|_| ()),
            Step::Write(slot) => {
                let found = self.read(Acks::id(pair.pair, slot), slot).await?;
                self.write(Acks::id(pair.pair, slot), found).await
            }
            Step::Publish => match self.call(Op::Publish).await? {
                Answer::Ticket { ticket } => {
                    self.reads.ticket = Some(ticket);
                    Ok(())
                }
                _ => Err(Stop::BadAnswer),
            },
            Step::AwaitAck => {
                let ticket = self.reads.ticket.ok_or(Stop::BadAnswer)?;
                self.acknowledged(Op::AwaitAck { ticket }).await
            }
            Step::Commit => self.acknowledged(Op::Commit).await,
        }
    }
    async fn acknowledged(&mut self, op: Op) -> Result<(), Stop> {
        match self.call(op).await? {
            Answer::Committed { .. } => {
                self.reads.acknowledged = true;
                Ok(())
            }
            _ => Err(Stop::BadAnswer),
        }
    }
    async fn recover(&mut self, how: &Recovery) -> Result<(), Stop> {
        self.call(Op::Begin { write: false, mode: self.w.mode().to_string() }).await?;
        let r = match how {
            Recovery::Scan => self.scan().await,
            Recovery::Get(ids) => {
                let mut r = Ok(());
                for id in ids {
                    if let Err(e) = self.get(*id).await {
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
        self.acknowledged(Op::Commit).await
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
    async fn get(&mut self, id: u64) -> Result<Option<VersionRef>, Stop> {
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
    async fn read(&mut self, id: u64, slot: u8) -> Result<Option<VersionRef>, Stop> {
        let version = self.get(id).await?;
        self.reads.reads.push((slot, version.map(|v| Ver { writer: v.writer, seq: v.seq })));
        Ok(version)
    }
    async fn write(&mut self, id: u64, found: Option<VersionRef>) -> Result<(), Stop> {
        let header = value::Header {
            workload: WorkloadCode::ACKS,
            key: id,
            writer: self.txn,
            seq: self.seq,
            prev: found.map(|v| Prev { writer: v.writer, seq: v.seq, how: Learnt::InTxn }),
        };
        self.seq += 1;
        let key = self.w.key(id);
        let v = value::encode(&header, &[], 0);
        self.note(Mop::Write { key: Key(key.clone()), version: header.version() });
        match self.call(Op::Put { key: Bytes(key), value: Bytes(v) }).await? {
            Answer::Done => Ok(()),
            _ => Err(Stop::BadAnswer),
        }
    }
    async fn scan(&mut self) -> Result<(), Stop> {
        let (l, h) = self.w.space().range();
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
            rows: versions,
        });
        Ok(())
    }
}
