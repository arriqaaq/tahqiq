use crate::defects::{
    ACK_ON_FULL_DISK, CLOCK_REGRESS, MEMORY_ONLY, RENAME_BEFORE_FSYNC, RESURRECT, SKIP_CRC_ON_OPEN,
    SKIP_FSYNC, TORN_ACCEPT, TRUST_THE_LOG,
};
use crate::options::{Options, SyncMode};
use crate::record::{self, MAGIC, Place, Rec, Write};
use crate::{CORRUPT, IN_DOUBT, IO, UNREADABLE, WRITE_FAILED};
use driver::wire::Refusal;
use driver::{Buggify, OpenError};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
const SLOT: u64 = 4096;
const MARK_MAGIC: [u8; 4] = *b"TKVM";
const CLOCK_BLOCK: u64 = 1024;
const ROWS_PER_RECORD: usize = 256;
const RECOVERY_RETRIES: u32 = 8;
#[derive(Debug)]
pub(crate) struct Recovered {
    pub(crate) log: Log,
    pub(crate) rows: BTreeMap<Vec<u8>, (u64, Vec<u8>)>,
    pub(crate) truncated: Option<(u64, u64)>,
}
#[derive(Debug)]
pub(crate) struct Log {
    store: PathBuf,
    wal: File,
    mark: File,
    located: bool,
    plants: Arc<Buggify>,
    pub(crate) epoch: u64,
    pub(crate) len: u64,
    pub(crate) durable: u64,
    pub(crate) version: u64,
    pending: Vec<(u64, Vec<Write>)>,
    unsynced: u32,
    pub(crate) since_checkpoint: u64,
    seq: u64,
    clock: u64,
    reserved: u64,
    pub(crate) fsyncs: u64,
    doubt: Option<String>,
}
pub(crate) fn refused(name: &str, detail: String) -> OpenError {
    eprintln!("toykv: {}: {detail}", name.to_lowercase());
    OpenError::Refused { name: name.into(), detail }
}
fn corrupt(detail: String) -> OpenError {
    refused(CORRUPT, detail)
}
pub(crate) fn open_error(what: &str, e: &io::Error) -> OpenError {
    const EIO: i32 = 5;
    let name = if e.raw_os_error() == Some(EIO) { UNREADABLE } else { IO };
    refused(name, format!("{what}: {e}"))
}
fn in_doubt(what: &str, e: &io::Error) -> Refusal {
    Refusal::indefinite(IN_DOUBT, format!("{what}: {e}"))
}
fn fsync(plants: &Buggify, count: &mut u64, f: &File, plantable: bool) -> io::Result<()> {
    if plantable && plants.fire(SKIP_FSYNC) {
        return Ok(());
    }
    *count += 1;
    f.sync_all()
}
fn sync_dir(dir: &Path, plants: &Buggify, count: &mut u64) -> io::Result<()> {
    fsync(plants, count, &File::open(dir)?, true)
}
fn read_file(path: &Path) -> Result<Option<Vec<u8>>, OpenError> {
    match fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(open_error(&format!("reading {}", path.display()), &e)),
    }
}
fn remove_if_exists(path: &Path) -> Result<(), OpenError> {
    let r = if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
    match r {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(open_error(&format!("removing {}", path.display()), &e))
        }
        _ => Ok(()),
    }
}
fn place(located: bool, offset: u64, epoch: u64) -> Option<Place> {
    located.then_some(Place { offset, epoch })
}
fn mark_slot(slot: u64, seq: u64, epoch: u64, offset: u64, version: u64) -> Vec<u8> {
    let mut b = MARK_MAGIC.to_vec();
    for x in [slot, seq, epoch, offset, version] {
        b.extend_from_slice(&x.to_le_bytes());
    }
    let crc = crc32c::crc32c(&b);
    b.extend_from_slice(&crc.to_le_bytes());
    b
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mark {
    newest: Option<(u64, u64, u64, u64)>,
    other_bad: bool,
}
fn read_mark(buf: &[u8]) -> Mark {
    let mut newest: Option<(u64, u64, u64, u64)> = None;
    let mut bad = Vec::new();
    for slot in 0..2u64 {
        let at = (slot * SLOT) as usize;
        let Some(b) = buf.get(at..at + 48) else {
            bad.push(slot);
            continue;
        };
        let x =
            |i: usize| u64::from_le_bytes(b[4 + 8 * i..12 + 8 * i].try_into().unwrap_or([0; 8]));
        let crc = u32::from_le_bytes(b[44..48].try_into().unwrap_or([0; 4]));
        if b[..4] != MARK_MAGIC || crc32c::crc32c(&b[..44]) != crc || x(0) != slot {
            bad.push(slot);
            continue;
        }
        if newest.is_none_or(|(seq, ..)| x(1) > seq) {
            newest = Some((x(1), x(2), x(3), x(4)));
        }
    }
    let unwritten = |slot: u64| {
        slot == 0 && newest.is_some_and(|(seq, ..)| seq == 1) && buf.get(..48) == Some(&[0; 48][..])
    };
    Mark { newest, other_bad: bad.iter().any(|&s| !unwritten(s)) }
}
fn write_new(path: &Path, bytes: &[u8], plants: &Buggify, count: &mut u64) -> io::Result<()> {
    let f = File::create(path)?;
    f.write_all_at(bytes, 0)?;
    fsync(plants, count, &f, true)
}
fn create(root: &Path, located: bool, plants: &Buggify) -> io::Result<()> {
    let n = &mut 0;
    let staging = root.join("staging");
    fs::create_dir(&staging)?;
    let head = record::encode(&Rec::WalHead { epoch: 0, base: 0, clock: 0 }, place(located, 0, 0));
    write_new(&staging.join("wal"), &head, plants, n)?;
    let mut mark = vec![0; SLOT as usize];
    mark.extend(mark_slot(1, 1, 0, head.len() as u64, 0));
    mark.resize(2 * SLOT as usize, 0);
    write_new(&staging.join("mark"), &mark, plants, n)?;
    sync_dir(&staging, plants, n)?;
    fs::rename(&staging, root.join("store"))?;
    sync_dir(root, plants, n)
}
struct Snapshot {
    epoch: u64,
    version: u64,
    clock: u64,
    rows: Vec<(Vec<u8>, Vec<u8>)>,
}
fn read_snapshot(buf: &[u8], located: bool, check_crc: bool) -> Result<Snapshot, OpenError> {
    let mut snap = Snapshot { epoch: 0, version: 0, clock: 0, rows: Vec::new() };
    let mut pos = 0;
    loop {
        let r = record::read(buf, pos, located)
            .map_err(|bad| corrupt(format!("snapshot: {bad:?} record at {pos}")))?;
        if check_crc && !r.crc_ok {
            return Err(corrupt(format!("snapshot: bad CRC at {pos}")));
        }
        if let Rec::SnapHead { epoch, .. } = r.rec
            && pos == 0
        {
            snap.epoch = epoch;
        }
        if r.place.is_some_and(|p| p != Place { offset: pos as u64, epoch: snap.epoch }) {
            return Err(corrupt(format!("snapshot: a misplaced record at {pos}: {:?}", r.place)));
        }
        match (pos, r.rec) {
            (0, Rec::SnapHead { version, clock, .. }) => {
                (snap.version, snap.clock) = (version, clock);
            }
            (p, Rec::Rows { rows }) if p > 0 => snap.rows.extend(rows),
            (p, Rec::End { count }) if p > 0 && count == snap.rows.len() as u64 => {
                return if r.end == buf.len() {
                    Ok(snap)
                } else {
                    Err(corrupt("snapshot: bytes after its end".into()))
                };
            }
            (p, rec) => {
                return Err(corrupt(format!("snapshot: unexpected {rec:?} at {p}")));
            }
        }
        pos = r.end;
    }
}
pub(crate) fn open(
    root: &Path,
    opts: &Options,
    plants: Arc<Buggify>,
) -> Result<Recovered, OpenError> {
    let located = opts.located();
    let store = root.join("store");
    fs::create_dir_all(root).map_err(|e| open_error("creating the data directory", &e))?;
    remove_if_exists(&root.join("staging"))?;
    if !store.exists() {
        create(root, located, &plants).map_err(|e| open_error("creating the store", &e))?;
    }
    for tmp in ["snapshot.tmp", "wal.tmp"] {
        remove_if_exists(&store.join(tmp))?;
    }
    let check_crc = !plants.fire(SKIP_CRC_ON_OPEN);
    let check_mark = !plants.fire(TRUST_THE_LOG);
    let memory_only = plants.fire(MEMORY_ONLY);
    let clock_regress = plants.fire(CLOCK_REGRESS);
    let snap = match read_file(&store.join("snapshot"))? {
        Some(b) => read_snapshot(&b, located, check_crc)?,
        None => Snapshot { epoch: 0, version: 0, clock: 0, rows: Vec::new() },
    };
    let mark_buf = read_file(&store.join("mark"))?.ok_or_else(|| corrupt("no mark".into()))?;
    let mark = read_mark(&mark_buf);
    driver::assert::sometimes!(mark.other_bad, "toykv: recovery found a mark slot torn or damaged");
    let (seq, mark_epoch, mark_offset, mark_version) =
        mark.newest.ok_or_else(|| corrupt("no valid slot in the mark".into()))?;
    let one_more = opts.sync == crate::options::SyncMode::Always && mark.other_bad;
    let mut buf = read_file(&store.join("wal"))?.ok_or_else(|| corrupt("no log".into()))?;
    let head = |buf: &[u8]| match record::read(buf, 0, located) {
        Ok(r) if r.crc_ok || !check_crc => match r.rec {
            Rec::WalHead { epoch, base, clock }
                if r.place.is_none_or(|p| p == Place { offset: 0, epoch }) =>
            {
                Ok((epoch, base, clock, r.end))
            }
            rec => Err(corrupt(format!("log: starts with {rec:?}"))),
        },
        other => Err(corrupt(format!("log: bad header: {other:?}"))),
    };
    let (mut epoch, mut base, mut clock, mut pos) = head(&buf)?;
    if epoch < snap.epoch {
        let rec = Rec::WalHead { epoch: snap.epoch, base: snap.version, clock: snap.clock };
        buf = record::encode(&rec, place(located, 0, snap.epoch));
        let tmp = store.join("wal.tmp");
        let n = &mut 0;
        write_new(&tmp, &buf, &plants, n)
            .and_then(|()| fs::rename(&tmp, store.join("wal")))
            .and_then(|()| sync_dir(&store, &plants, n))
            .map_err(|e| open_error("finishing a checkpoint", &e))?;
        (epoch, base, clock, pos) = head(&buf)?;
    }
    if epoch != snap.epoch || base != snap.version {
        return Err(corrupt(format!(
            "log epoch {epoch} from version {base}, snapshot epoch {} at version {}",
            snap.epoch, snap.version
        )));
    }
    let durable_end = match mark_epoch.cmp(&epoch) {
        std::cmp::Ordering::Equal => mark_offset as usize,
        std::cmp::Ordering::Less => pos,
        std::cmp::Ordering::Greater => {
            return Err(corrupt(format!("mark epoch {mark_epoch} is ahead of log epoch {epoch}")));
        }
    };
    let mut rows: BTreeMap<Vec<u8>, (u64, Vec<u8>)> = BTreeMap::new();
    if !memory_only {
        rows.extend(snap.rows.into_iter().map(|(k, v)| (k, (snap.version, v))));
    }
    clock = clock.max(snap.clock);
    let mut version = snap.version;
    let mut apply = |rec: Rec, at: usize| -> Result<(), OpenError> {
        match rec {
            Rec::Commit { version: v, writes } => {
                if v != version + 1 {
                    return Err(corrupt(format!("log: commit {v} after {version}, at {at}")));
                }
                version = v;
                if memory_only {
                    return Ok(());
                }
                for (k, w) in writes {
                    if let Some(val) = w {
                        rows.insert(k, (v, val));
                    } else if !plants.fire(RESURRECT) {
                        rows.remove(&k);
                    }
                }
            }
            Rec::Clock { upto } if !clock_regress => clock = clock.max(upto),
            Rec::Clock { .. } => {}
            rec => return Err(corrupt(format!("log: unexpected {rec:?} at {at}"))),
        }
        Ok(())
    };
    let mut truncated = None;
    let mut owed = one_more;
    while pos < buf.len() {
        let read = record::read(&buf, pos, located);
        match read {
            Ok(r)
                if (r.crc_ok || !check_crc)
                    && r.place.is_none_or(|p| p == Place { offset: pos as u64, epoch }) =>
            {
                if pos >= durable_end && matches!(r.rec, Rec::Commit { .. }) {
                    owed = false;
                }
                apply(r.rec, pos)?;
                pos = r.end;
            }
            Ok(r) if !r.crc_ok && plants.fire(TORN_ACCEPT) => {
                apply(r.rec, pos)?;
                pos = r.end;
            }
            other => {
                if pos < durable_end && check_mark {
                    return Err(corrupt(format!(
                        "log: a damaged record at {pos}, before the durable mark at {durable_end}: \
                         {other:?}"
                    )));
                }
                if owed {
                    return Err(corrupt(format!(
                        "log: a damaged record at {pos}, in the first commit after the mark at \
                         {durable_end}, whose other slot is bad: {other:?}"
                    )));
                }
                if other.is_ok_and(|r| r.crc_ok) {
                    return Err(corrupt(format!("log: a misplaced record at {pos}")));
                }
                if located && valid_record_after(&buf, pos + 1) {
                    return Err(corrupt(format!(
                        "log: a valid record after a damaged one at {pos}"
                    )));
                }
                eprintln!("toykv: truncated a torn tail of {} bytes at {pos}", buf.len() - pos);
                truncated = Some((pos as u64, (buf.len() - pos) as u64));
                break;
            }
        }
    }
    if pos < durable_end && check_mark {
        return Err(corrupt(format!(
            "log: ends at {pos}, before the durable mark at {durable_end}"
        )));
    }
    if mark_version > version && check_mark {
        return Err(corrupt(format!(
            "log: ends at version {version}, the mark names {mark_version}"
        )));
    }
    let wal = OpenOptions::new()
        .read(true)
        .write(true)
        .open(store.join("wal"))
        .map_err(|e| open_error("opening the log", &e))?;
    if truncated.is_some() {
        wal.set_len(pos as u64).map_err(|e| open_error("truncating the log", &e))?;
    }
    let mark = OpenOptions::new()
        .write(true)
        .open(store.join("mark"))
        .map_err(|e| open_error("opening the mark", &e))?;
    let mut log = Log {
        store,
        wal,
        mark,
        located,
        plants,
        epoch,
        len: pos as u64,
        durable: 0,
        version,
        pending: Vec::new(),
        unsynced: 0,
        since_checkpoint: 0,
        seq,
        clock,
        reserved: clock,
        fsyncs: 0,
        doubt: None,
    };
    log.make_recovered_durable(&buf[..pos]).map_err(|r| refused(IO, r.detail))?;
    driver::assert::sometimes!(truncated.is_some(), "toykv: recovery cut a torn tail off the log");
    Ok(Recovered { log, rows, truncated })
}
fn valid_record_after(buf: &[u8], from: usize) -> bool {
    (from..buf.len().saturating_sub(record::HEADER))
        .filter(|&q| buf[q..q + 4] == MAGIC)
        .any(|q| record::read(buf, q, true).is_ok_and(|r| r.crc_ok))
}
impl Log {
    fn sync_store_dir(&mut self) -> io::Result<()> {
        sync_dir(&self.store, &self.plants, &mut self.fsyncs)
    }
    pub(crate) fn append(&mut self, rec: &Rec) -> Result<(), Refusal> {
        self.trusted()?;
        let bytes = record::encode(rec, place(self.located, self.len, self.epoch));
        if let Err(e) = self.wal.write_all_at(&bytes, self.len) {
            const ENOSPC: i32 = 28;
            if e.raw_os_error() == Some(ENOSPC) && self.plants.fire(ACK_ON_FULL_DISK) {
                self.len += bytes.len() as u64;
                return Ok(());
            }
            return match self.wal.set_len(self.len) {
                Ok(()) => {
                    Err(Refusal::definite(WRITE_FAILED, format!("appending to the log: {e}")))
                }
                Err(e2) => self.doubt(in_doubt(&format!("cutting off a failed append ({e})"), &e2)),
            };
        }
        self.len += bytes.len() as u64;
        Ok(())
    }
    pub(crate) fn commit(
        &mut self,
        writes: Vec<Write>,
        opts: &Options,
        ack_early: impl FnOnce() -> bool,
    ) -> Result<u64, Refusal> {
        let version = self.version + 1;
        self.append(&Rec::Commit { version, writes })?;
        self.version = version;
        self.unsynced += 1;
        self.since_checkpoint += 1;
        let due = match opts.sync {
            SyncMode::Always => true,
            SyncMode::EveryN => self.unsynced >= opts.sync_every,
            SyncMode::Never => false,
        };
        if due && !ack_early() {
            self.make_durable(true)?;
        }
        Ok(version)
    }
    pub(crate) fn publish(&mut self, version: u64, writes: Vec<Write>) {
        self.pending.push((version, writes));
    }
    pub(crate) fn pending(&self) -> usize {
        self.pending.len()
    }
    pub(crate) fn pending_through(&self, version: u64) -> bool {
        self.pending.first().is_some_and(|(v, _)| *v <= version)
    }
    pub(crate) fn flush(
        &mut self,
        upto: u64,
        opts: &Options,
        ack_early: &dyn Fn() -> bool,
    ) -> Result<(), Refusal> {
        driver::assert::sometimes!(
            self.pending_through(upto),
            "toykv: an acknowledgement waited on published commits"
        );
        while self.pending_through(upto) {
            let (seen, writes) = self.pending.remove(0);
            if let Err(r) = self.commit(writes.clone(), opts, ack_early) {
                self.pending.insert(0, (seen, writes));
                let detail = format!("writing published commit {seen}: {}", r.detail);
                return Err(Refusal::indefinite(IN_DOUBT, detail));
            }
        }
        Ok(())
    }
    pub(crate) fn make_durable(&mut self, plantable: bool) -> Result<(), Refusal> {
        self.trusted()?;
        if let Err(e) = fsync(&self.plants, &mut self.fsyncs, &self.wal, plantable) {
            return self.doubt(in_doubt("syncing the log", &e));
        }
        self.write_mark(plantable)?;
        self.durable = self.len;
        self.unsynced = 0;
        Ok(())
    }
    fn make_recovered_durable(&mut self, recovered: &[u8]) -> Result<(), Refusal> {
        let mut tries = 0;
        loop {
            self.doubt = None;
            let rewritten =
                self.wal.write_all_at(recovered, 0).map_err(|e| in_doubt("rewriting the log", &e));
            match rewritten.and_then(|()| self.make_durable(true)) {
                Err(r) if r.name == IN_DOUBT && tries < RECOVERY_RETRIES => tries += 1,
                done => return done,
            }
        }
    }
    fn trusted(&self) -> Result<(), Refusal> {
        match &self.doubt {
            Some(why) => Err(Refusal::indefinite(IN_DOUBT, format!("the log is in doubt: {why}"))),
            None => Ok(()),
        }
    }
    fn doubt<T>(&mut self, r: Refusal) -> Result<T, Refusal> {
        self.doubt.get_or_insert_with(|| r.detail.clone());
        Err(r)
    }
    fn write_mark(&mut self, plantable: bool) -> Result<(), Refusal> {
        self.seq += 1;
        let slot = self.seq % 2;
        let bytes = mark_slot(slot, self.seq, self.epoch, self.len, self.version);
        let written = self
            .mark
            .write_all_at(&bytes, slot * SLOT)
            .map_err(|e| in_doubt("writing the mark", &e))
            .and_then(|()| {
                fsync(&self.plants, &mut self.fsyncs, &self.mark, plantable)
                    .map_err(|e| in_doubt("syncing the mark", &e))
            });
        match written {
            Ok(()) => Ok(()),
            Err(r) => self.doubt(r),
        }
    }
    pub(crate) fn timestamp(&mut self) -> Result<u64, Refusal> {
        if self.clock >= self.reserved {
            let upto = self.clock + CLOCK_BLOCK;
            self.append(&Rec::Clock { upto })?;
            self.make_durable(false)?;
            self.reserved = upto;
        }
        self.clock += 1;
        Ok(self.clock)
    }
    pub(crate) fn checkpoint(
        &mut self,
        rows: &[(Vec<u8>, Vec<u8>)],
        version: u64,
    ) -> Result<(), Refusal> {
        self.trusted()?;
        debug_assert!(self.pending.is_empty(), "a checkpoint of published commits not written");
        let (epoch, located) = (self.epoch + 1, self.located);
        let mut snap = Vec::new();
        let mut push = |rec: &Rec| {
            let at = snap.len() as u64;
            snap.extend(record::encode(rec, place(located, at, epoch)));
        };
        push(&Rec::SnapHead { epoch, version, clock: self.reserved });
        for chunk in rows.chunks(ROWS_PER_RECORD) {
            push(&Rec::Rows { rows: chunk.to_vec() });
        }
        push(&Rec::End { count: rows.len() as u64 });
        let tmp = self.store.join("snapshot.tmp");
        let written = if self.plants.fire(RENAME_BEFORE_FSYNC) {
            let snapshot = self.store.join("snapshot");
            File::create(&tmp)
                .and_then(|f| f.write_all_at(&snap, 0))
                .and_then(|()| fs::rename(&tmp, &snapshot))
                .and_then(|()| self.sync_store_dir())
                .and_then(|()| fsync(&self.plants, &mut self.fsyncs, &File::open(&snapshot)?, true))
        } else {
            write_new(&tmp, &snap, &self.plants, &mut self.fsyncs)
                .and_then(|()| fs::rename(&tmp, self.store.join("snapshot")))
        };
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(Refusal::definite(WRITE_FAILED, format!("writing a snapshot: {e}")));
        }
        let head = Rec::WalHead { epoch, base: version, clock: self.reserved };
        let head = record::encode(&head, place(self.located, 0, epoch));
        let tmp = self.store.join("wal.tmp");
        let wal = self
            .sync_store_dir()
            .and_then(|()| write_new(&tmp, &head, &self.plants, &mut self.fsyncs))
            .and_then(|()| fs::rename(&tmp, self.store.join("wal")))
            .and_then(|()| self.sync_store_dir())
            .and_then(|()| OpenOptions::new().read(true).write(true).open(self.store.join("wal")));
        self.wal = match wal {
            Ok(wal) => wal,
            Err(e) => return self.doubt(in_doubt("checkpoint", &e)),
        };
        self.epoch = epoch;
        self.len = head.len() as u64;
        self.durable = self.len;
        self.unsynced = 0;
        self.since_checkpoint = 0;
        self.write_mark(true)?;
        driver::assert::reachable!("toykv: a checkpoint replaced the log");
        Ok(())
    }
}
