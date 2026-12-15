use super::{Bank, Intent, Reads, Row};
use crate::session::{Session, SessionError};
use crate::value::{Corrupt, CorruptRead, Header, WorkloadCode};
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
    w: &'a Bank,
    session: &'a mut S,
    txn: TxnId,
    seq: u32,
    made: u64,
    mops: Vec<Mop>,
    reads: Reads,
}
pub(super) async fn execute<S: Session>(
    w: &Bank,
    session: &mut S,
    txn: TxnId,
    intent: &Intent,
) -> Execution<Reads> {
    let read_only = intent.read_only();
    let mut r = Run { w, session, txn, seq: 0, made: 0, mops: Vec::new(), reads: Reads::default() };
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
        if let Err(stop) = self.body(intent).await {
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
    async fn body(&mut self, intent: &Intent) -> Result<(), Stop> {
        match intent {
            Intent::Setup { accounts, .. } => {
                for o in accounts {
                    for (sub, &amount) in o.subs.iter().enumerate() {
                        let sub = sub as u64;
                        if self.read(o.account, sub).await?.is_none() {
                            self.write(o.account, sub, amount).await?;
                        }
                    }
                }
                Ok(())
            }
            &Intent::Transfer { from, to, amount, locked } => {
                let rows = self.scan_account(from).await?;
                if locked && self.w.inner.locked {
                    for r in &rows {
                        self.read_locked(r.account, r.sub).await?;
                    }
                }
                let held: i64 = rows.iter().map(|r| r.amount).sum();
                let take = i64::from(amount).min(held.max(0));
                if take > 0 {
                    self.empty(from, &rows).await?;
                    self.open_sub(from, held - take).await?;
                    self.open_sub(to, take).await?;
                }
                Ok(())
            }
            &Intent::Withdraw { from, other, amount, vault } => {
                let rows = self.scan_account(from).await?;
                let theirs = self.scan_account(other).await?;
                let held: i64 = rows.iter().map(|r| r.amount).sum();
                let pair = held + theirs.iter().map(|r| r.amount).sum::<i64>();
                let take = i64::from(amount);
                if pair >= take {
                    self.empty(from, &rows).await?;
                    self.open_sub(from, held - take).await?;
                    self.open_sub(vault, take).await?;
                }
                Ok(())
            }
            Intent::Snapshot => {
                let (lo, hi) = self.w.range();
                let rows = self.scan(lo, hi).await?;
                self.reads.rows = rows;
                Ok(())
            }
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
    fn decode(&mut self, key: &[u8], bytes: &[u8]) -> Result<(VersionRef, Row), Stop> {
        match self.w.decode(key, bytes) {
            Ok((h, row)) => Ok((h.version(), row)),
            Err(corrupt) => {
                let key = Key(key.to_vec());
                self.reads.corrupt = Some(CorruptRead { key, corrupt, len: bytes.len() as u64 });
                Err(Stop::Corrupt)
            }
        }
    }
    async fn read(&mut self, account: u64, sub: u64) -> Result<Option<VersionRef>, Stop> {
        self.read_by(account, sub, false).await
    }
    async fn read_locked(&mut self, account: u64, sub: u64) -> Result<Option<VersionRef>, Stop> {
        self.read_by(account, sub, true).await
    }
    async fn read_by(
        &mut self,
        account: u64,
        sub: u64,
        locked: bool,
    ) -> Result<Option<VersionRef>, Stop> {
        let key = self.w.key(account, sub);
        let k = Bytes(key.clone());
        let op = if locked { Op::GetLocked { key: k } } else { Op::Get { key: k } };
        let Answer::Value { value } = self.call(op).await? else {
            return Err(Stop::BadAnswer);
        };
        let version = match &value {
            None => None,
            Some(b) => Some(self.decode(&key, &b.0)?.0),
        };
        self.note(Mop::Read { key: Key(key), version, elements: Vec::new() });
        Ok(version)
    }
    async fn write(&mut self, account: u64, sub: u64, amount: i64) -> Result<(), Stop> {
        let header = Header {
            workload: WorkloadCode::BANK,
            key: account,
            writer: self.txn,
            seq: self.seq,
            prev: None,
        };
        self.seq += 1;
        let key = self.w.key(account, sub);
        let [lo, hi] = self.w.settings().pad_bytes;
        let pad = lo + u32::try_from(amount.unsigned_abs() % u64::from(hi - lo + 1)).unwrap_or(0);
        let v = Bank::encode(&header, sub, amount, pad);
        self.note(Mop::Write { key: Key(key.clone()), version: header.version() });
        self.done(Op::Put { key: Bytes(key), value: Bytes(v) }).await
    }
    async fn open_sub(&mut self, account: u64, amount: i64) -> Result<(), Stop> {
        if amount == 0 {
            return Ok(());
        }
        let sub = ((self.txn.0 + 1) << 8) | self.made;
        self.made += 1;
        if self.read(account, sub).await?.is_some() {
            return Err(Stop::BadAnswer);
        }
        self.write(account, sub, amount).await
    }
    async fn empty(&mut self, account: u64, rows: &[Row]) -> Result<(), Stop> {
        if self.w.inner.delete_range {
            let (lo, hi) = self.w.account_range(account);
            self.note(Mop::DeleteRange { range: KeyRange::half_open(lo.clone(), hi.clone()) });
            return self.done(Op::DeleteRange { lo: Bytes(lo), hi: Bytes(hi) }).await;
        }
        for r in rows {
            let key = self.w.key(r.account, r.sub);
            self.note(Mop::Delete { key: Key(key.clone()) });
            self.done(Op::Delete { key: Bytes(key) }).await?;
        }
        Ok(())
    }
    async fn scan_account(&mut self, account: u64) -> Result<Vec<Row>, Stop> {
        let (lo, hi) = self.w.account_range(account);
        self.scan(lo, hi).await
    }
    async fn scan(&mut self, lo: Vec<u8>, hi: Vec<u8>) -> Result<Vec<Row>, Stop> {
        let page = self.w.settings().page;
        let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut after: Option<Bytes> = None;
        loop {
            let op = Op::Scan {
                lo: Bytes(lo.clone()),
                hi: Bytes(hi.clone()),
                limit: None,
                reverse: false,
                page,
                after: after.clone(),
            };
            let Answer::Page { rows, next } = self.call(op).await? else {
                return Err(Stop::BadAnswer);
            };
            got.extend(rows.into_iter().map(|(k, v)| (k.0, v.0)));
            let Some(next) = next else { break };
            let moves = after.as_ref().is_none_or(|a| next.0 > a.0);
            if !moves || next.0 < lo || next.0 >= hi {
                break;
            }
            after = Some(next);
        }
        let mut versions = Vec::with_capacity(got.len());
        let mut rows = Vec::with_capacity(got.len());
        for (k, v) in &got {
            let (version, row) = self.decode(k, v)?;
            versions.push((Key(k.clone()), version));
            rows.push(row);
        }
        let range = KeyRange::half_open(lo, hi);
        self.note(Mop::Scan { range, limit: None, reverse: false, rows: versions });
        Ok(rows)
    }
}
