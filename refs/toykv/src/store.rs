use crate::defects::{
    ACK_BEFORE_SYNC, ACK_IGNORES_DEPS, CHECKPOINT_DROPS_LAST, COUNT_OFF_BY_ONE, HALF_COMMIT,
    HANG_ON_OPEN, LOST_UPDATE, PANIC_ON_COMMIT, RANGE_DELETE_KEEPS_LAST, REFUSE_OPEN,
    ROLLBACK_IGNORED, RYW_MISS, SCAN_IGNORES_OWN_WRITES, SCAN_MISORDER, SCAN_OVER_LIMIT,
    SCAN_PAST_RANGE, SCAN_REPEAT, SPURIOUS_RESTART, STALE_READ, STALL_WRITES, UPGRADE_STARTS_EMPTY,
};
use crate::files::{self, Log};
use crate::options::{Isolation, Options};
use crate::{CONFLICT, IN_DOUBT};
use driver::wire::{Bytes, Refusal, Value};
use driver::{Buggify, KeyBounds, OpenError, Page, ScanRequest, Session, Store, VerifyRequest};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::iter::Peekable;
use std::ops::Bound;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;
use types::SessionId;
type Writes = BTreeMap<Vec<u8>, Option<Vec<u8>>>;
type Chain = Vec<(u64, Option<Vec<u8>>)>;
type Rows<'a> = Box<dyn Iterator<Item = (&'a [u8], &'a [u8])> + 'a>;
type Mine<'a> = Box<dyn Iterator<Item = (&'a [u8], Option<&'a [u8]>)> + 'a>;
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovery {
    pub epoch: u64,
    pub version: u64,
    pub keys: usize,
    pub truncated: Option<(u64, u64)>,
}
#[derive(Debug, Default)]
struct State {
    keys: BTreeMap<Vec<u8>, Chain>,
    last: u64,
    active: BTreeMap<u64, usize>,
}
impl State {
    fn get(&self, key: &[u8], at: u64) -> Option<&[u8]> {
        self.keys.get(key)?.iter().rev().find(|(v, _)| *v <= at)?.1.as_deref()
    }
    fn newest(&self, key: &[u8]) -> u64 {
        self.keys.get(key).and_then(|c| c.last()).map_or(0, |(v, _)| *v)
    }
    fn rows<'a>(&'a self, bounds: KeyBounds<'a>, at: u64, reverse: bool) -> Rows<'a> {
        let range = self.keys.range::<[u8], _>(bounds);
        let resolve = move |(k, chain): (&'a Vec<u8>, &'a Chain)| {
            let v = chain.iter().rev().find(|(v, _)| *v <= at)?.1.as_deref()?;
            Some((k.as_slice(), v))
        };
        if reverse {
            Box::new(range.rev().filter_map(resolve))
        } else {
            Box::new(range.filter_map(resolve))
        }
    }
    fn horizon(&self) -> u64 {
        let oldest = self.active.keys().next().copied().unwrap_or(u64::MAX);
        oldest.min(self.last.saturating_sub(1))
    }
    fn apply(&mut self, version: u64, writes: &Writes) {
        self.last = version;
        let horizon = self.horizon();
        for (k, w) in writes {
            let chain = self.keys.entry(k.clone()).or_default();
            chain.push((version, w.clone()));
            let from = chain.iter().rposition(|(v, _)| *v <= horizon).unwrap_or(0);
            chain.drain(..from);
            if chain.len() == 1 && chain[0].1.is_none() && chain[0].0 <= horizon {
                self.keys.remove(k);
            }
        }
    }
}
struct Merge<'a> {
    base: Peekable<Rows<'a>>,
    mine: Peekable<Mine<'a>>,
    reverse: bool,
}
impl<'a> Iterator for Merge<'a> {
    type Item = (&'a [u8], &'a [u8]);
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let order = match (self.base.peek(), self.mine.peek()) {
                (None, None) => return None,
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some((b, _)), Some((m, _))) => {
                    if self.reverse {
                        m.cmp(b)
                    } else {
                        b.cmp(m)
                    }
                }
            };
            if order == Ordering::Less {
                return self.base.next();
            }
            if order == Ordering::Equal {
                self.base.next();
            }
            if let Some((k, Some(v))) = self.mine.next() {
                return Some((k, v));
            }
        }
    }
}
fn view<'a>(
    st: &'a State,
    at: u64,
    writes: &'a Writes,
    bounds: KeyBounds<'a>,
    reverse: bool,
) -> Merge<'a> {
    let mine = writes.range::<[u8], _>(bounds).map(|(k, v)| (k.as_slice(), v.as_deref()));
    let mine: Mine<'a> = if reverse { Box::new(mine.rev()) } else { Box::new(mine) };
    Merge { base: st.rows(bounds, at, reverse).peekable(), mine: mine.peekable(), reverse }
}
#[derive(Clone, Copy)]
enum Write<'a> {
    Put(&'a [u8], &'a [u8]),
    Insert(&'a [u8], &'a [u8]),
    Cas(&'a [u8], Option<&'a [u8]>, Option<&'a [u8]>),
    Delete(&'a [u8]),
    DeleteRange(&'a [u8], &'a [u8]),
}
fn stage(
    st: &State,
    at: u64,
    writes: &mut Writes,
    w: Write<'_>,
    keep_last: bool,
) -> Result<(), Refusal> {
    let current = |writes: &Writes, k: &[u8]| match writes.get(k) {
        Some(mine) => mine.clone(),
        None => st.get(k, at).map(<[u8]>::to_vec),
    };
    match w {
        Write::Put(k, v) => {
            writes.insert(k.to_vec(), Some(v.to_vec()));
        }
        Write::Insert(k, v) => {
            if current(writes, k).is_some() {
                return Err(Refusal::mismatch("insert: the key is present"));
            }
            writes.insert(k.to_vec(), Some(v.to_vec()));
        }
        Write::Cas(k, expected, v) => {
            let now = current(writes, k);
            if now.as_deref() != expected {
                return Err(Refusal::mismatch(format!("cas: the key holds {:?}", now.map(Bytes))));
            }
            writes.insert(k.to_vec(), v.map(<[u8]>::to_vec));
        }
        Write::Delete(k) => {
            writes.insert(k.to_vec(), None);
        }
        Write::DeleteRange(lo, hi) => {
            if lo < hi {
                let bounds = (Bound::Included(lo), Bound::Excluded(hi));
                let mut keys: Vec<Vec<u8>> =
                    view(st, at, writes, bounds, false).map(|(k, _)| k.to_vec()).collect();
                if keep_last {
                    keys.pop();
                }
                writes.extend(keys.into_iter().map(|k| (k, None)));
            }
        }
    }
    Ok(())
}
#[derive(Debug)]
pub struct Toy {
    opts: Options,
    global: Mutex<()>,
    log: Mutex<Log>,
    state: RwLock<State>,
    plants: Arc<Buggify>,
    stalled: AtomicBool,
    published: AtomicUsize,
}
impl Toy {
    pub fn open(
        dir: &Path,
        opts: Options,
        plants: Arc<Buggify>,
    ) -> Result<(Toy, Recovery), OpenError> {
        if plants.fire(HANG_ON_OPEN) {
            loop {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        if plants.fire(REFUSE_OPEN) {
            return Err(files::refused(crate::CORRUPT, "planted refuse-open".into()));
        }
        let version = dir.join("version");
        let wrote = std::fs::read_to_string(&version).ok();
        if wrote.as_deref().is_some_and(|w| w != crate::VERSION)
            && plants.fire(UPGRADE_STARTS_EMPTY)
        {
            let _ = std::fs::remove_dir_all(dir.join("store"));
        }
        let rec = files::open(dir, &opts, Arc::clone(&plants))?;
        if wrote.as_deref() != Some(crate::VERSION) {
            std::fs::write(&version, crate::VERSION)
                .map_err(|e| files::open_error("writing the version", &e))?;
        }
        let recovery = Recovery {
            epoch: rec.log.epoch,
            version: rec.log.version,
            keys: rec.rows.len(),
            truncated: rec.truncated,
        };
        let state = State {
            keys: rec.rows.into_iter().map(|(k, (v, val))| (k, vec![(v, Some(val))])).collect(),
            last: rec.log.version,
            active: BTreeMap::new(),
        };
        let toy = Toy {
            opts,
            global: Mutex::new(()),
            log: Mutex::new(rec.log),
            state: RwLock::new(state),
            plants,
            stalled: AtomicBool::new(false),
            published: AtomicUsize::new(0),
        };
        Ok((toy, recovery))
    }
    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn plant(&self, name: &str) -> bool {
        self.plants.fire(name)
    }
    fn snapshot(&self) -> Snap<'_> {
        let mut st = self.write();
        let mut at = st.last;
        if at > 0 && self.plant(STALE_READ) {
            at -= 1;
        }
        *st.active.entry(at).or_default() += 1;
        Snap { toy: self, at }
    }
    fn serial(&self, write: bool) -> Option<MutexGuard<'_, ()>> {
        (write && self.opts.isolation == Isolation::Serializable).then(|| lock(&self.global))
    }
    fn before_write(&self) -> Result<(), Refusal> {
        if self.plant(SPURIOUS_RESTART) {
            return Err(Refusal::indefinite(IN_DOUBT, "planted spurious-restart"));
        }
        if self.stalled.load(AtomicOrdering::SeqCst) || self.plant(STALL_WRITES) {
            self.stalled.store(true, AtomicOrdering::SeqCst);
            std::thread::sleep(Duration::from_millis(self.opts.stall_ms));
        }
        Ok(())
    }
    fn commit_locked(
        &self,
        log: &mut Log,
        at: u64,
        writes: &Writes,
    ) -> Result<Option<u64>, Refusal> {
        if writes.is_empty() {
            return Ok(None);
        }
        self.conflicts(at, writes)?;
        self.settle_locked(log, u64::MAX)?;
        let version = self.read().last + 1;
        let logged = self.logged(writes);
        log.commit(logged, &self.opts, || self.plant(ACK_BEFORE_SYNC))?;
        assert!(!self.plant(PANIC_ON_COMMIT), "planted panic-on-commit at version {version}");
        self.write().apply(version, writes);
        if self.opts.checkpoint_every > 0 && log.since_checkpoint >= self.opts.checkpoint_every {
            match self.checkpoint(log) {
                Err(r) if r.name == IN_DOUBT => return Err(r),
                Err(r) => {
                    eprintln!("toykv: checkpoint after commit {version}: {}", r.detail);
                }
                Ok(()) => {}
            }
        }
        Ok(Some(version))
    }
    fn conflicts(&self, at: u64, writes: &Writes) -> Result<(), Refusal> {
        let st = self.read();
        if let Some(k) = writes.keys().find(|k| st.newest(k) > at)
            && !self.plant(LOST_UPDATE)
        {
            let detail = format!("{:?} was written after snapshot {at}", Bytes(k.clone()));
            return Err(Refusal::definite(CONFLICT, detail));
        }
        Ok(())
    }
    fn logged(&self, writes: &Writes) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
        let mut logged: Vec<_> = writes.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        if logged.len() >= 2 && self.plant(HALF_COMMIT) {
            logged.truncate(logged.len() / 2);
        }
        logged
    }
    fn settle_locked(&self, log: &mut Log, upto: u64) -> Result<(), Refusal> {
        if !log.pending_through(upto) || self.plant(ACK_IGNORES_DEPS) {
            return Ok(());
        }
        self.flush(log, upto)
    }
    fn settle(&self, upto: u64) -> Result<(), Refusal> {
        if self.published.load(AtomicOrdering::SeqCst) == 0 {
            return Ok(());
        }
        self.settle_locked(&mut lock(&self.log), upto)
    }
    fn flush(&self, log: &mut Log, upto: u64) -> Result<(), Refusal> {
        let r = log.flush(upto, &self.opts, &|| self.plant(ACK_BEFORE_SYNC));
        self.published.store(log.pending(), AtomicOrdering::SeqCst);
        r
    }
    fn publish_locked(&self, log: &mut Log, at: u64, writes: &Writes) -> Result<u64, Refusal> {
        if writes.is_empty() {
            return Ok(at);
        }
        self.conflicts(at, writes)?;
        let version = self.read().last + 1;
        log.publish(version, self.logged(writes));
        self.published.store(log.pending(), AtomicOrdering::SeqCst);
        self.write().apply(version, writes);
        Ok(version)
    }
    fn autocommit(&self, w: Write<'_>) -> Result<Option<u64>, Refusal> {
        let _serial = self.serial(true);
        self.before_write()?;
        let mut log = lock(&self.log);
        let mut writes = Writes::new();
        let keep_last = self.keeps_last(w);
        let at = {
            let st = self.read();
            stage(&st, st.last, &mut writes, w, keep_last)?;
            st.last
        };
        self.commit_locked(&mut log, at, &writes)
    }
    fn keeps_last(&self, w: Write<'_>) -> bool {
        matches!(w, Write::DeleteRange(..)) && self.plant(RANGE_DELETE_KEEPS_LAST)
    }
    fn read_committed(&self) -> bool {
        self.opts.isolation == Isolation::ReadCommitted
    }
    fn page(&self, st: &State, at: u64, writes: &Writes, req: &ScanRequest) -> Page {
        let Some(bounds) = req.bounds() else { return Page::default() };
        let empty = Writes::new();
        let writes =
            if !writes.is_empty() && self.plant(SCAN_IGNORES_OWN_WRITES) { &empty } else { writes };
        let over = req.limit.is_some() && self.plant(SCAN_OVER_LIMIT);
        let wide = ScanRequest { limit: req.limit.map(|l| l + 1), ..req.clone() };
        let rows = view(st, at, writes, bounds, req.reverse).map(|(k, v)| (k.to_vec(), v.to_vec()));
        let mut page = if over { wide.page(rows) } else { req.page(rows) };
        if req.reverse && self.plant(SCAN_MISORDER) {
            page.rows.reverse();
        }
        if let Some(a) = &req.after
            && self.plant(SCAN_REPEAT)
        {
            let row = match writes.get(a.as_slice()) {
                Some(mine) => mine.clone(),
                None => st.get(a, at).map(<[u8]>::to_vec),
            };
            if let Some(v) = row {
                page.rows.insert(0, (a.clone(), Bytes(v)));
            }
        }
        if page.next.is_none() && self.plant(SCAN_PAST_RANGE) {
            let past = if req.reverse {
                let below = (Bound::Unbounded, Bound::Excluded(req.lo.as_slice()));
                view(st, at, writes, below, true).next()
            } else {
                let above = (Bound::Included(req.hi.as_slice()), Bound::Unbounded);
                view(st, at, writes, above, false).next()
            };
            if let Some((k, v)) = past {
                page.rows.push((Bytes(k.to_vec()), Bytes(v.to_vec())));
            }
        }
        page
    }
    fn checkpoint(&self, log: &mut Log) -> Result<(), Refusal> {
        self.flush(log, u64::MAX)?;
        let (rows, at) = {
            let st = self.read();
            let all = (Bound::Unbounded, Bound::Unbounded);
            let mut rows: Vec<_> =
                st.rows(all, st.last, false).map(|(k, v)| (k.to_vec(), v.to_vec())).collect();
            let every = rows.len();
            if !rows.is_empty() && self.plant(CHECKPOINT_DROPS_LAST) {
                rows.pop();
            }
            driver::assert::always!(
                rows.len() == every,
                "toykv: a checkpoint snapshots every row of its version"
            );
            (rows, st.last)
        };
        log.checkpoint(&rows, at)
    }
}
#[derive(Debug)]
struct Snap<'s> {
    toy: &'s Toy,
    at: u64,
}
impl Drop for Snap<'_> {
    fn drop(&mut self) {
        let mut st = self.toy.write();
        if let Some(n) = st.active.get_mut(&self.at) {
            *n -= 1;
            if *n == 0 {
                st.active.remove(&self.at);
            }
        }
    }
}
struct Txn<'s> {
    snap: Snap<'s>,
    scan: Option<Snap<'s>>,
    write: bool,
    writes: Writes,
    saves: Vec<Writes>,
    _serial: Option<MutexGuard<'s, ()>>,
}
pub struct ToySession<'s> {
    toy: &'s Toy,
    txn: Option<Txn<'s>>,
}
impl<'s> ToySession<'s> {
    fn txn(&mut self) -> Result<&mut Txn<'s>, Refusal> {
        self.txn.as_mut().ok_or_else(|| Refusal::bad_call("no transaction open"))
    }
    fn write(&mut self, w: Write<'_>) -> Result<Option<u64>, Refusal> {
        let Some(t) = &mut self.txn else { return self.toy.autocommit(w) };
        if !t.write {
            return Err(Refusal::bad_call("a write in a read-only transaction"));
        }
        let keep_last = self.toy.keeps_last(w);
        let st = self.toy.read();
        let at = if self.toy.read_committed() { st.last } else { t.snap.at };
        stage(&st, at, &mut t.writes, w, keep_last)?;
        Ok(None)
    }
    fn reading<R>(&self, f: impl FnOnce(&State, u64, &Writes) -> R) -> Result<R, Refusal> {
        match &self.txn {
            Some(t) if self.toy.read_committed() => {
                let st = self.toy.read();
                Ok(f(&st, st.last, &t.writes))
            }
            Some(t) => Ok(f(&self.toy.read(), t.snap.at, &t.writes)),
            None => {
                let snap = self.toy.snapshot();
                let r = f(&self.toy.read(), snap.at, &Writes::new());
                self.toy.settle(snap.at)?;
                Ok(r)
            }
        }
    }
}
impl Session for ToySession<'_> {
    fn begin(&mut self, write: bool, _mode: &str) -> Result<(), Refusal> {
        let serial = self.toy.serial(write);
        let snap = self.toy.snapshot();
        self.txn = Some(Txn {
            snap,
            scan: None,
            write,
            writes: Writes::new(),
            saves: Vec::new(),
            _serial: serial,
        });
        Ok(())
    }
    fn commit(&mut self) -> Result<Option<u64>, Refusal> {
        let txn =
            self.txn.take().ok_or_else(|| Refusal::bad_call("commit outside a transaction"))?;
        if txn.writes.is_empty() {
            let upto = if self.toy.read_committed() { self.toy.read().last } else { txn.snap.at };
            self.toy.settle(upto)?;
            return Ok(None);
        }
        self.toy.before_write()?;
        let mut log = lock(&self.toy.log);
        let at = if self.toy.read_committed() { self.toy.read().last } else { txn.snap.at };
        self.toy.commit_locked(&mut log, at, &txn.writes)
    }
    fn publish(&mut self) -> Result<u64, Refusal> {
        let txn =
            self.txn.take().ok_or_else(|| Refusal::bad_call("publish outside a transaction"))?;
        let at = if self.toy.read_committed() { self.toy.read().last } else { txn.snap.at };
        if txn.writes.is_empty() {
            return Ticket::encode(Ticket { upto: at, wrote: false });
        }
        self.toy.before_write()?;
        let mut log = lock(&self.toy.log);
        let version = self.toy.publish_locked(&mut log, at, &txn.writes)?;
        Ticket::encode(Ticket { upto: version, wrote: true })
    }
    fn await_ack(&mut self, ticket: u64) -> Result<Option<u64>, Refusal> {
        let t = Ticket::decode(ticket);
        self.toy.flush(&mut lock(&self.toy.log), t.upto)?;
        Ok(t.wrote.then_some(t.upto))
    }
    fn abort(&mut self) -> Result<(), Refusal> {
        self.txn = None;
        Ok(())
    }
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, Refusal> {
        let mine = self.txn.as_ref().is_some_and(|t| t.writes.contains_key(key));
        let miss = mine && self.toy.plant(RYW_MISS);
        self.reading(|st, at, writes| match writes.get(key) {
            Some(mine) if !miss => mine.clone(),
            _ => st.get(key, at).map(<[u8]>::to_vec),
        })
    }
    fn get_many(&mut self, keys: &[Bytes]) -> Result<Vec<Option<Vec<u8>>>, Refusal> {
        self.reading(|st, at, writes| {
            let one = |k: &[u8]| match writes.get(k) {
                Some(mine) => mine.clone(),
                None => st.get(k, at).map(<[u8]>::to_vec),
            };
            keys.iter().map(|k| one(k)).collect()
        })
    }
    fn put(&mut self, key: &[u8], value: &[u8]) -> Result<Option<u64>, Refusal> {
        self.write(Write::Put(key, value))
    }
    fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<Option<u64>, Refusal> {
        self.write(Write::Insert(key, value))
    }
    fn cas(
        &mut self,
        key: &[u8],
        expected: Option<&[u8]>,
        value: Option<&[u8]>,
    ) -> Result<Option<u64>, Refusal> {
        self.write(Write::Cas(key, expected, value))
    }
    fn delete(&mut self, key: &[u8]) -> Result<Option<u64>, Refusal> {
        self.write(Write::Delete(key))
    }
    fn delete_range(&mut self, lo: &[u8], hi: &[u8]) -> Result<Option<u64>, Refusal> {
        self.write(Write::DeleteRange(lo, hi))
    }
    fn scan(&mut self, req: &ScanRequest) -> Result<Page, Refusal> {
        let toy = self.toy;
        match &mut self.txn {
            Some(t) if toy.read_committed() => {
                if req.after.is_none() || t.scan.is_none() {
                    t.scan = Some(toy.snapshot());
                }
                let at = t.scan.as_ref().map_or(0, |s| s.at);
                Ok(toy.page(&toy.read(), at, &t.writes, req))
            }
            _ => self.reading(|st, at, writes| toy.page(st, at, writes, req)),
        }
    }
    fn count(&mut self, lo: &[u8], hi: &[u8]) -> Result<u64, Refusal> {
        if lo >= hi {
            return Ok(0);
        }
        let bounds = (Bound::Included(lo), Bound::Excluded(hi));
        let n =
            self.reading(|st, at, writes| view(st, at, writes, bounds, false).count() as u64)?;
        Ok(if n > 0 && self.toy.plant(COUNT_OFF_BY_ONE) { n + 1 } else { n })
    }
    fn timestamp(&mut self) -> Result<u64, Refusal> {
        lock(&self.toy.log).timestamp()
    }
    fn savepoint(&mut self) -> Result<(), Refusal> {
        let t = self.txn()?;
        t.saves.push(t.writes.clone());
        Ok(())
    }
    fn rollback_to(&mut self) -> Result<(), Refusal> {
        let t = self.txn()?;
        let saved = t.saves.last().cloned().ok_or_else(|| Refusal::bad_call("no savepoint"))?;
        let undoes = t.writes != saved;
        if undoes && self.toy.plant(ROLLBACK_IGNORED) {
            return Ok(());
        }
        self.txn()?.writes = saved;
        Ok(())
    }
    fn release(&mut self) -> Result<(), Refusal> {
        self.txn()?.saves.pop().ok_or_else(|| Refusal::bad_call("no savepoint"))?;
        Ok(())
    }
}
impl Store for Toy {
    type Session<'s> = ToySession<'s>;
    fn session(&self, _id: SessionId) -> ToySession<'_> {
        ToySession { toy: self, txn: None }
    }
    fn verify(&self, req: &VerifyRequest) -> Result<Page, Refusal> {
        let st = self.read();
        let page =
            req.page(st.rows(req.bounds(), st.last, false).map(|(k, v)| (k.to_vec(), v.to_vec())));
        driver::cross_check(&page, |k| Ok(st.get(k, st.last).map(<[u8]>::to_vec)))?;
        Ok(page)
    }
    fn maintain(&self, name: &str) -> Result<(), Refusal> {
        match name {
            "checkpoint" => self.checkpoint(&mut lock(&self.log)),
            _ => Err(Refusal::not_supported(format!("maintain {name:?}"))),
        }
    }
    fn status(&self) -> Result<Value, Refusal> {
        let log = lock(&self.log);
        let st = self.read();
        let n = |x: u64| Value::Integer(x.into());
        Ok(Value::Map(vec![
            (Value::Text("epoch".into()), n(log.epoch)),
            (Value::Text("version".into()), n(st.last)),
            (Value::Text("keys".into()), n(st.keys.len() as u64)),
            (Value::Text("log_bytes".into()), n(log.len)),
            (Value::Text("durable_bytes".into()), n(log.durable)),
            (Value::Text("fsyncs".into()), n(log.fsyncs)),
            (Value::Text("stalled".into()), Value::Bool(self.stalled.load(AtomicOrdering::SeqCst))),
        ]))
    }
    fn shutdown(self) -> Result<(), Refusal> {
        let mut log = lock(&self.log);
        self.flush(&mut log, u64::MAX)?;
        log.make_durable(true)?;
        self.checkpoint(&mut log)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ticket {
    upto: u64,
    wrote: bool,
}
impl Ticket {
    fn encode(self) -> Result<u64, Refusal> {
        self.upto.checked_mul(2).map(|t| t | u64::from(self.wrote)).ok_or_else(|| {
            Refusal::indefinite(IN_DOUBT, format!("version {} has no ticket", self.upto))
        })
    }
    fn decode(ticket: u64) -> Ticket {
        Ticket { upto: ticket >> 1, wrote: ticket & 1 == 1 }
    }
}
