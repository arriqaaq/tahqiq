use super::{Call, Intent, Prior, ReadValue, Reads, Register, Step};
use crate::session::{Session, SessionError};
use crate::value::{Corrupt, CorruptRead, Header, Learnt, Prev, WorkloadCode};
use crate::workload::Execution;
use history::{Key, Mop, Observed, Outcome, VersionRef};
use types::TxnId;
use wire::{Answer, Bytes, Certainty, Op, Outcome as Reply, Refusal, names};
enum Stop {
    Refused(Refusal),
    Session(SessionError),
    BadAnswer,
    Corrupt,
    BadIntent,
}
struct Run<'a, S> {
    w: &'a Register,
    session: &'a mut S,
    txn: TxnId,
    autocommit: bool,
    seq: u32,
    mops: Vec<Mop>,
    reads: Reads,
}
pub(super) async fn execute<S: Session>(
    w: &Register,
    session: &mut S,
    txn: TxnId,
    intent: &Intent,
) -> Execution<Reads> {
    let read_only = intent.read_only();
    let autocommit = matches!(intent, Intent::Call { .. });
    let mut r =
        Run { w, session, txn, autocommit, seq: 0, mops: Vec::new(), reads: Reads::default() };
    let result = match intent {
        Intent::Txn { steps } => r.transaction(steps, read_only).await,
        Intent::Call { call } => r.call_one(call).await,
    };
    let (outcome, error) = match result {
        Ok(()) => (Outcome::Ok, None),
        Err(Stop::Refused(f)) => {
            let o = if f.certainty == Certainty::Definite { Outcome::Fail } else { Outcome::Info };
            (o, Some(f.name))
        }
        Err(Stop::Session(e)) => (Outcome::Info, Some(e.name().to_string())),
        Err(Stop::BadAnswer) => (Outcome::Info, Some("bad-answer".to_string())),
        Err(Stop::Corrupt) => (Outcome::Fail, Some(Corrupt::CLASS.to_string())),
        Err(Stop::BadIntent) => (Outcome::Fail, Some("bad-intent".to_string())),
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
                Step::Read { key } => {
                    self.read(key).await?;
                }
                Step::Write { key, pad } => {
                    let found = self.read(key).await?;
                    let prev = found.map(|v| prev(v, Learnt::InTxn));
                    self.put(key, prev, pad).await?;
                }
                Step::Delete { key } => {
                    self.read(key).await?;
                    self.delete(key).await?;
                }
                Step::BlindWrite { key, pad } => self.put(key, None, pad).await?,
            }
        }
        Ok(())
    }
    async fn call_one(&mut self, call: &Call) -> Result<(), Stop> {
        match call {
            Call::Get { key, .. } => self.read(*key).await.map(|_| ()),
            Call::Put { key, prior, pad } => {
                let prev = self.prior(*key, prior)?.map(|v| prev(v, Learnt::Earlier));
                self.put(*key, prev, *pad).await
            }
            Call::Cas { key, prior, pad } => self.cas(*key, prior, *pad).await,
            Call::Delete { key } => self.delete(*key).await,
            Call::BlindPut { key, pad } => self.put(*key, None, *pad).await,
        }
    }
    async fn call(&mut self, op: Op) -> Result<Answer, Stop> {
        let kind = op.kind();
        let autocommit = self.autocommit && kind.is_data();
        match self.session.call(op).await {
            Ok(Reply::Ok { answer }) if answer.fits_op(kind, autocommit) => Ok(answer),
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
    fn prior(&self, id: u64, prior: &Prior) -> Result<Option<VersionRef>, Stop> {
        match &prior.value {
            None => Ok(None),
            Some(b) => match self.w.decode(&self.w.key(id), &b.0) {
                Ok(h) => Ok(Some(h.version())),
                Err(_) => Err(Stop::BadIntent),
            },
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
    fn header(&mut self, id: u64, prev: Option<Prev>) -> Header {
        let h = Header {
            workload: WorkloadCode::REGISTER,
            key: id,
            writer: self.txn,
            seq: self.seq,
            prev,
        };
        self.seq += 1;
        h
    }
    fn wrote(a: &Answer) -> bool {
        matches!(a, Answer::Done | Answer::Committed { .. })
    }
    async fn put(&mut self, id: u64, prev: Option<Prev>, pad: u32) -> Result<(), Stop> {
        let header = self.header(id, prev);
        let key = self.w.key(id);
        let value = self.w.encode(&header, pad);
        self.note(Mop::Write { key: Key(key.clone()), version: header.version() });
        let a = self.call(Op::Put { key: Bytes(key), value: Bytes(value) }).await?;
        if Self::wrote(&a) { Ok(()) } else { Err(Stop::BadAnswer) }
    }
    async fn cas(&mut self, id: u64, prior: &Prior, pad: u32) -> Result<(), Stop> {
        let expected = self.prior(id, prior)?;
        let header = self.header(id, expected.map(|v| prev(v, Learnt::Cas)));
        let key = self.w.key(id);
        let value = self.w.encode(&header, pad);
        let version = header.version();
        self.note(Mop::Cas { key: Key(key.clone()), expected, version, applied: true });
        let op = Op::Cas {
            key: Bytes(key),
            expected: prior.value.as_ref().map(|b| Bytes(b.0.clone())),
            value: Some(Bytes(value)),
        };
        match self.call(op).await {
            Ok(a) if Self::wrote(&a) => Ok(()),
            Ok(_) => Err(Stop::BadAnswer),
            Err(Stop::Refused(r))
                if r.name == names::MISMATCH && r.certainty == Certainty::Definite =>
            {
                if let Some(Mop::Cas { applied, .. }) = self.mops.last_mut() {
                    *applied = false;
                }
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
    async fn delete(&mut self, id: u64) -> Result<(), Stop> {
        let key = self.w.key(id);
        self.note(Mop::Delete { key: Key(key.clone()) });
        let a = self.call(Op::Delete { key: Bytes(key) }).await?;
        if Self::wrote(&a) { Ok(()) } else { Err(Stop::BadAnswer) }
    }
}
fn prev(v: VersionRef, how: Learnt) -> Prev {
    Prev { writer: v.writer, seq: v.seq, how }
}
