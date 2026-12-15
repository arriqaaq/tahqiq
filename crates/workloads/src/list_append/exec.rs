use super::{CorruptRead, Element, Intent, ListAppend, ReadList, Reads, Step, Via};
use crate::session::{Session, SessionError};
use crate::value::{Header, Learnt, Prev, WorkloadCode};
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
struct Txn<'a, S> {
    w: &'a ListAppend,
    session: &'a mut S,
    txn: TxnId,
    seq: u32,
    mops: Vec<Mop>,
    reads: Reads,
}
type Found = Option<(VersionRef, Vec<Element>)>;
pub(super) async fn execute<S: Session>(
    w: &ListAppend,
    session: &mut S,
    txn: TxnId,
    intent: &Intent,
) -> Execution<Reads> {
    let read_only = intent.read_only();
    let mut t = Txn { w, session, txn, seq: 0, mops: Vec::new(), reads: Reads::default() };
    let (outcome, error) = match t.run(intent, read_only).await {
        Ok(()) => (Outcome::Ok, None),
        Err(Stop::Refused(r)) => {
            let o = if r.certainty == Certainty::Definite { Outcome::Fail } else { Outcome::Info };
            (o, Some(r.name))
        }
        Err(Stop::Session(e)) => (Outcome::Info, Some(e.name().to_string())),
        Err(Stop::BadAnswer) => (Outcome::Info, Some("bad-answer".to_string())),
        Err(Stop::Corrupt) => (Outcome::Fail, Some(crate::value::Corrupt::CLASS.to_string())),
    };
    let outcome = if outcome == Outcome::Info && read_only { Outcome::Fail } else { outcome };
    Execution { outcome, value: t.reads, error, observed: Observed::new(t.mops, outcome) }
}
impl<S: Session> Txn<'_, S> {
    async fn run(&mut self, intent: &Intent, read_only: bool) -> Result<(), Stop> {
        let mode = self.w.mode().to_string();
        self.call(Op::Begin { write: !read_only, mode }).await?;
        if let Err(stop) = self.steps(intent).await {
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
    async fn steps(&mut self, intent: &Intent) -> Result<(), Stop> {
        for step in &intent.steps {
            match *step {
                Step::Read { key, via } => {
                    self.read(key, via).await?;
                }
                Step::Append { key, via, pad } => self.append(key, via, pad).await?,
                Step::Delete { key } => self.delete(key).await?,
                Step::ScanAll => self.scan_all().await?,
                Step::JunkPut { key, n, pad } => self.junk_put(key, n, pad).await?,
                Step::JunkDelete { key } => self.junk_delete(key).await?,
                Step::JunkScan { key } => {
                    self.junk_scan(key).await?;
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
    fn note(&mut self, m: Mop) {
        self.session.record(&m);
        self.mops.push(m);
    }
    fn decode(&mut self, key: &[u8], bytes: Option<&[u8]>) -> Result<Found, Stop> {
        let found = match bytes {
            None => None,
            Some(b) => match self.w.decode(key, b) {
                Ok((h, list)) => Some((h.version(), list)),
                Err(corrupt) => {
                    let key = Key(key.to_vec());
                    self.reads.corrupt = Some(CorruptRead { key, corrupt, len: b.len() as u64 });
                    return Err(Stop::Corrupt);
                }
            },
        };
        let list = found.as_ref().map(|f| f.1.clone());
        self.reads.reads.push(ReadList { key: Key(key.to_vec()), list });
        Ok(found)
    }
    async fn read(&mut self, id: u64, via: Via) -> Result<Found, Stop> {
        let key = self.w.key(id);
        match via {
            Via::Get | Via::Locked => {
                let k = Bytes(key.clone());
                let op =
                    if via == Via::Get { Op::Get { key: k } } else { Op::GetLocked { key: k } };
                let Answer::Value { value } = self.call(op).await? else {
                    return Err(Stop::BadAnswer);
                };
                let found = self.decode(&key, value.as_deref())?;
                let version = found.as_ref().map(|f| f.0);
                let elements = found
                    .as_ref()
                    .map(|f| VersionRef::listed(f.1.iter().map(|e| (e.writer, e.seq))))
                    .unwrap_or_default();
                self.note(Mop::Read { key: Key(key), version, elements });
                Ok(found)
            }
            Via::Scan | Via::ScanReverse => {
                let reverse = via == Via::ScanReverse;
                let mut hi = key.clone();
                hi.push(0);
                let rows = self.scan(key.clone(), hi.clone(), reverse).await?;
                let mut found = None;
                let mut versions = Vec::with_capacity(rows.len());
                for (k, v) in rows {
                    let f = self.decode(&k, Some(&v))?;
                    if let Some((version, list)) = f {
                        if k == key {
                            found = Some((version, list));
                        }
                        versions.push((Key(k), version));
                    }
                }
                if found.is_none() {
                    self.reads.reads.push(ReadList { key: Key(key.clone()), list: None });
                }
                let range = KeyRange::half_open(key, hi);
                self.note(Mop::Scan { range, limit: None, reverse, rows: versions });
                Ok(found)
            }
        }
    }
    async fn append(&mut self, id: u64, via: Via, pad: u32) -> Result<(), Stop> {
        let found = self.read(id, via).await?;
        let mut list = found.as_ref().map(|f| f.1.clone()).unwrap_or_default();
        list.push(Element { writer: self.txn, seq: self.seq });
        let header = Header {
            workload: WorkloadCode::LIST_APPEND,
            key: id,
            writer: self.txn,
            seq: self.seq,
            prev: found.map(|(v, _)| Prev { writer: v.writer, seq: v.seq, how: Learnt::InTxn }),
        };
        self.seq += 1;
        let key = self.w.key(id);
        let value = self.w.encode(&header, &list, pad);
        self.note(Mop::Write { key: Key(key.clone()), version: header.version() });
        let op = Op::Put { key: Bytes(key), value: Bytes(value) };
        match self.call(op).await? {
            Answer::Done => Ok(()),
            _ => Err(Stop::BadAnswer),
        }
    }
    async fn delete(&mut self, id: u64) -> Result<(), Stop> {
        self.read(id, Via::Get).await?;
        let key = self.w.key(id);
        self.note(Mop::Delete { key: Key(key.clone()) });
        match self.call(Op::Delete { key: Bytes(key) }).await? {
            Answer::Done => Ok(()),
            _ => Err(Stop::BadAnswer),
        }
    }
    fn decode_junk(&mut self, key: &[u8], bytes: &[u8]) -> Result<VersionRef, Stop> {
        match self.w.decode_junk(key, bytes) {
            Ok(h) => Ok(h.version()),
            Err(corrupt) => {
                let key = Key(key.to_vec());
                self.reads.corrupt = Some(CorruptRead { key, corrupt, len: bytes.len() as u64 });
                Err(Stop::Corrupt)
            }
        }
    }
    fn decode_row(&mut self, k: &[u8], v: &[u8]) -> Result<VersionRef, Stop> {
        if self.w.junk_of(k).is_some() {
            return self.decode_junk(k, v);
        }
        match self.decode(k, Some(v))? {
            Some((version, _)) => Ok(version),
            None => Err(Stop::BadAnswer),
        }
    }
    async fn junk_put(&mut self, id: u64, n: u32, pad: u32) -> Result<(), Stop> {
        let key = self.w.junk_key(id, n);
        let Answer::Value { value } = self.call(Op::Get { key: Bytes(key.clone()) }).await? else {
            return Err(Stop::BadAnswer);
        };
        let found = match value.as_deref() {
            None => None,
            Some(b) => Some(self.decode_junk(&key, b)?),
        };
        self.note(Mop::Read { key: Key(key.clone()), version: found, elements: Vec::new() });
        let prev = found.map(|v| Prev { writer: v.writer, seq: v.seq, how: Learnt::InTxn });
        let header = ListAppend::junk_header(id, n, self.txn, self.seq, prev);
        self.seq += 1;
        let value = crate::value::encode(&header, &[], pad);
        self.note(Mop::Write { key: Key(key.clone()), version: header.version() });
        match self.call(Op::Put { key: Bytes(key), value: Bytes(value) }).await? {
            Answer::Done => Ok(()),
            _ => Err(Stop::BadAnswer),
        }
    }
    async fn junk_scan(&mut self, id: u64) -> Result<Vec<Vec<u8>>, Stop> {
        let (lo, hi) = self.w.junk_range(id);
        let rows = self.scan(lo.clone(), hi.clone(), false).await?;
        let mut versions = Vec::with_capacity(rows.len());
        for (k, v) in &rows {
            let version = self.decode_row(k, v)?;
            versions.push((Key(k.clone()), version));
        }
        let range = KeyRange::half_open(lo, hi);
        self.note(Mop::Scan { range, limit: None, reverse: false, rows: versions });
        Ok(rows.into_iter().map(|(k, _)| k).collect())
    }
    async fn junk_delete(&mut self, id: u64) -> Result<(), Stop> {
        let found = self.junk_scan(id).await?;
        if self.w.inner.paths.delete_range {
            let (lo, hi) = self.w.junk_range(id);
            self.note(Mop::DeleteRange { range: KeyRange::half_open(lo.clone(), hi.clone()) });
            return match self.call(Op::DeleteRange { lo: Bytes(lo), hi: Bytes(hi) }).await? {
                Answer::Done => Ok(()),
                _ => Err(Stop::BadAnswer),
            };
        }
        for k in found {
            self.note(Mop::Delete { key: Key(k.clone()) });
            match self.call(Op::Delete { key: Bytes(k) }).await? {
                Answer::Done => {}
                _ => return Err(Stop::BadAnswer),
            }
        }
        Ok(())
    }
    async fn scan_all(&mut self) -> Result<(), Stop> {
        let (lo, hi) = self.w.range();
        let rows = self.scan(lo.clone(), hi.clone(), false).await?;
        let mut versions = Vec::with_capacity(rows.len());
        for (k, v) in rows {
            let version = self.decode_row(&k, &v)?;
            versions.push((Key(k), version));
        }
        let range = KeyRange::half_open(lo, hi);
        self.note(Mop::Scan { range, limit: None, reverse: false, rows: versions });
        Ok(())
    }
    async fn scan(
        &mut self,
        lo: Vec<u8>,
        hi: Vec<u8>,
        reverse: bool,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, Stop> {
        let page = self.w.settings().page;
        let mut rows = Vec::new();
        let mut after: Option<Bytes> = None;
        loop {
            let op = Op::Scan {
                lo: Bytes(lo.clone()),
                hi: Bytes(hi.clone()),
                limit: None,
                reverse,
                page,
                after: after.clone(),
            };
            let Answer::Page { rows: got, next } = self.call(op).await? else {
                return Err(Stop::BadAnswer);
            };
            rows.extend(got.into_iter().map(|(k, v)| (k.0, v.0)));
            let Some(next) = next else { return Ok(rows) };
            let advances = match &after {
                None => true,
                Some(a) if reverse => next.0 < a.0,
                Some(a) => next.0 > a.0,
            };
            if !advances || next.0 < lo || next.0 >= hi {
                return Err(Stop::BadAnswer);
            }
            after = Some(next);
        }
    }
}
