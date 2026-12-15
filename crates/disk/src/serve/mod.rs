mod feeder;
pub mod latency;
const KILL_SWITCH_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
pub const RELEASES_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
mod names;
use self::feeder::Feeder;
use self::names::Names;
pub use self::names::{Kind, ROOT};
use crate::classes::FileClasses;
use crate::journal;
use crate::model::{Backing, Dentry, FsEvent, ORPHANS, STAGING, StableModel};
use crate::policy::{Action, Errno, FsOp, Keys, OpCtx, Policy, Then};
use latency::Latency;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter};
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;
use types::{FsOpKind, NodePhase};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fail(pub i32);
impl Fail {
    const NOENT: Fail = Fail(2);
    const IO: Fail = Fail(5);
    const BADF: Fail = Fail(9);
    const ACCES: Fail = Fail(13);
    const EXIST: Fail = Fail(17);
    const NOTDIR: Fail = Fail(20);
    const ISDIR: Fail = Fail(21);
    const INVAL: Fail = Fail(22);
    const NOTSUP: Fail = Fail(95);
    fn from_io(e: &io::Error) -> Fail {
        Fail(e.raw_os_error().unwrap_or(5))
    }
}
impl From<Errno> for Fail {
    fn from(e: Errno) -> Fail {
        Fail(e.raw())
    }
}
pub trait Kill: Send {
    fn kill(&self) -> io::Result<()>;
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub ino: u64,
    pub kind: Kind,
    pub size: u64,
    pub blocks: u64,
    pub nlink: u32,
    pub perm: u16,
    pub uid: u32,
    pub gid: u32,
    pub atime: SystemTime,
    pub mtime: SystemTime,
    pub ctime: SystemTime,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub ino: u64,
    pub kind: Kind,
    pub name: String,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetAttr {
    pub size: Option<u64>,
    pub perm: Option<u16>,
    pub atime: Option<SystemTime>,
    pub mtime: Option<SystemTime>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpenMode {
    pub append: bool,
    pub truncate: bool,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Writeback {
    #[default]
    Keep,
    Revert,
    NextCall,
}
pub trait Observer: Send {
    fn fault(&self, incarnation: u64, key: &types::FaultKey, action: Action);
    fn damaged(&self, damaged: &crate::rot::Damaged);
    fn cleared(&self, incarnation: u64, id: u64);
}
#[derive(Debug, Clone, Default)]
pub struct Config {
    pub classes: FileClasses,
    pub journal: Option<std::path::PathBuf>,
    pub writeback: Writeback,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Live,
    ReadOnly,
    Dead,
}
#[derive(Debug)]
struct Handle {
    ino: u64,
    file: Option<Arc<File>>,
    launch: u64,
    settled: bool,
    append: bool,
    dentry: Option<Dentry>,
}
struct Inner {
    model: StableModel,
    feeder: Feeder,
    names: Names,
    keys: Keys,
    journal: Option<journal::Writer<BufWriter<File>>>,
    state: State,
    launches: u64,
    phase: NodePhase,
    killer: Option<Box<dyn Kill>>,
    pending_kill: bool,
    writeback: Writeback,
    capacity: Option<u64>,
    observer: Option<Box<dyn Observer>>,
    damager: Option<Box<dyn crate::rot::Damager>>,
    kill_anchor: Option<types::FaultKey>,
    last_op: Option<types::FaultKey>,
    killing_at: Option<Option<types::FaultKey>>,
    unreported: std::collections::BTreeSet<crate::model::Inode>,
    seq: u64,
    handles: BTreeMap<u64, Handle>,
    awaiting_releases: usize,
    serving: u64,
    unservable: Option<String>,
    next_fh: u64,
    problems: Vec<String>,
    misread_served: std::collections::BTreeSet<u64>,
    write_damage: Option<(crate::rot::When, crate::rot::Choice)>,
    boundaries: Option<Boundaries>,
}
struct Boundaries {
    dir: std::path::PathBuf,
    taken: Vec<Boundary>,
    peers: Option<BoundaryPeers>,
}
pub type BoundaryPeers = Box<dyn FnMut(&Path) -> Result<(), String> + Send>;
#[derive(Debug, Clone)]
pub struct Boundary {
    pub at: std::time::Instant,
    pub op: Option<FsOpKind>,
    pub path: String,
    pub incarnation: u64,
    pub model: StableModel,
    pub files: std::path::PathBuf,
    pub peers: Option<std::path::PathBuf>,
}
impl Inner {
    fn boundary(&mut self, op: Option<&FsOp>) {
        let Some(b) = &mut self.boundaries else { return };
        let files = b.dir.join(b.taken.len().to_string());
        if let Err(e) =
            fs::create_dir_all(&b.dir).and_then(|()| copy_tree(self.feeder.root(), &files))
        {
            self.problems.push(format!("a sync boundary at {op:?}: {e}"));
            return;
        }
        let peers = match &mut b.peers {
            Some(copy) => {
                let to = b.dir.join(format!("{}-peers", b.taken.len()));
                if let Err(e) = copy(&to) {
                    self.problems.push(format!("a sync boundary's peers at {op:?}: {e}"));
                    return;
                }
                Some(to)
            }
            None => None,
        };
        b.taken.push(Boundary {
            at: std::time::Instant::now(),
            op: op.map(|o| o.kind),
            path: op.map_or_else(String::new, |o| o.path.clone()),
            incarnation: self.launches.saturating_sub(1),
            model: self.model.clone(),
            files,
            peers,
        });
    }
}
pub struct Disk {
    inner: Mutex<Inner>,
    changed: Condvar,
    policy: Mutex<Armed>,
    latency: Mutex<Box<dyn Latency>>,
    on_release: Mutex<Option<Box<dyn FnMut() + Send>>>,
    boundary_group: Mutex<Option<Arc<Mutex<()>>>>,
}
struct Armed {
    policy: Box<dyn Policy>,
    armed: bool,
}
impl std::fmt::Debug for Disk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Disk").finish_non_exhaustive()
    }
}
fn backing_perm(kind: Kind, perm: u16) -> fs::Permissions {
    let owner = match kind {
        Kind::File => 0o600,
        Kind::Dir => 0o700,
    };
    fs::Permissions::from_mode(u32::from(perm & 0o7777) | owner)
}
fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
pub fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let mut linked: BTreeMap<(u64, u64), std::path::PathBuf> = BTreeMap::new();
    let mut stack = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((src, dst)) = stack.pop() {
        fs::create_dir(&dst)?;
        let mut entries: Vec<_> = fs::read_dir(&src)?.collect::<io::Result<_>>()?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for e in entries {
            if src == from && e.file_name() == STAGING {
                continue;
            }
            let meta = e.metadata()?;
            let target = dst.join(e.file_name());
            if meta.is_dir() {
                stack.push((e.path(), target));
            } else if let Some(first) = linked.get(&(meta.dev(), meta.ino())) {
                fs::hard_link(first, &target)?;
            } else {
                copy_file(&e.path(), &target)?;
                linked.insert((meta.dev(), meta.ino()), target);
            }
        }
    }
    Ok(())
}
#[cfg(target_os = "linux")]
const COPY_CHUNK: usize = 1 << 20;
#[cfg(target_os = "linux")]
pub fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{SeekFrom, seek};
    let src = File::open(from)?;
    let meta = src.metadata()?;
    let len = meta.len();
    let dst = OpenOptions::new().write(true).create(true).truncate(true).open(to)?;
    let mut buf = Vec::new();
    let mut at = 0;
    while at < len {
        let data = match seek(&src, SeekFrom::Data(at)) {
            Ok(d) => d,
            Err(rustix::io::Errno::NXIO) => break,
            Err(e) => return Err(e.into()),
        };
        let hole = seek(&src, SeekFrom::Hole(data))?.min(len);
        let mut off = data;
        while off < hole {
            let n = usize::try_from(hole - off).map_or(COPY_CHUNK, |n| n.min(COPY_CHUNK));
            if buf.len() < n {
                buf.resize(n, 0);
            }
            src.read_exact_at(&mut buf[..n], off)?;
            dst.write_all_at(&buf[..n], off)?;
            off += n as u64;
        }
        at = hole;
    }
    dst.set_len(len)?;
    fs::set_permissions(to, meta.permissions())
}
#[cfg(not(target_os = "linux"))]
pub fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    fs::copy(from, to).map(|_| ())
}
type Done<T> = Result<(T, Vec<FsEvent>), Fail>;
impl Inner {
    fn record(&mut self, ev: &FsEvent) -> Result<bool, Fail> {
        match self.model.record(ev) {
            Ok(r) => {
                if let Err(e) = self.feeder.release(&r.released) {
                    self.problems.push(format!("releasing {:?}: {e}", r.released));
                }
                self.names.released(&r.released);
                self.report_cleared(&r.cleared);
                Ok(r.changed)
            }
            Err(e) => {
                self.problems.push(format!("the model refused {ev:?}: {e}"));
                Err(Fail::IO)
            }
        }
    }
    fn report_cleared(&mut self, ids: &[u64]) {
        let incarnation = self.launches.saturating_sub(1);
        for &id in ids {
            if let Some(o) = &self.observer {
                o.cleared(incarnation, id);
            }
            let seq = self.seq;
            self.seq += 1;
            self.journal_record(&journal::Record::DamageCleared { seq, incarnation, id });
        }
    }
    fn journal_record(&mut self, r: &journal::Record) {
        if let Some(j) = &mut self.journal
            && let Err(e) = j.append(r)
        {
            self.problems.push(format!("journal: {e}"));
        }
    }
    fn damage(&mut self, when: crate::rot::When) -> Result<Option<crate::rot::Damaged>, String> {
        use crate::rot::{Change, Damaged, Rest};
        let incarnation = self.launches.saturating_sub(1);
        let Some(mut damager) = self.damager.take() else { return Ok(None) };
        let choice = {
            let rest = Rest::new(
                &self.model,
                self.keys.classes(),
                self.feeder.root(),
                incarnation,
                when.clone(),
            );
            damager.choose(&rest)
        };
        self.damager = Some(damager);
        let Some(c) = choice else { return Ok(None) };
        if let Change::Meta(change) = &c.change {
            return self.meta_damage(when, &c, change);
        }
        let range = c.offset..c.offset + c.change.len();
        if !self.model.is_at_rest(&c.path, range.clone()) {
            return Err(format!(
                "the damager chose {}..{} of {:?}, which is not at rest",
                range.start, range.end, c.path
            ));
        }
        if let crate::rot::When::Read { at, .. } = &when
            && at.path != c.path
        {
            return Err(format!(
                "the damager chose {:?}, not the file read, {:?}",
                c.path, at.path
            ));
        }
        if let Some(read) = when.reading()
            && (range.start < read.start || range.end > read.end)
        {
            return Err(format!(
                "the damager chose {}..{} of {:?}, outside the read of {}..{}",
                range.start, range.end, c.path, read.start, read.end
            ));
        }
        let id = self.model.next_damage_id();
        let (ev, before, after) = match (&c.change, &when) {
            (Change::Bytes(seen), crate::rot::When::Read { read, .. }) => {
                let before = self
                    .feeder
                    .read(&c.path, range.clone())
                    .map_err(|e| format!("reading {:?}: {e}", c.path))?;
                let ev = FsEvent::Misread {
                    path: c.path.clone(),
                    offset: c.offset,
                    before: before.clone(),
                    seen: seen.clone(),
                    transient: *read == types::ReadDamage::Transient,
                };
                (ev, before, seen.clone())
            }
            (Change::Unreadable(_), crate::rot::When::Read { .. }) => {
                return Err("a read's corruption cannot be an unreadable range".into());
            }
            (Change::Bytes(after), _) => {
                let ev = self
                    .feeder
                    .damage(&c.path, c.offset, after)
                    .map_err(|e| format!("damaging {:?}: {e}", c.path))?;
                let before = match &ev {
                    FsEvent::Damage { before, .. } => before.clone(),
                    _ => Vec::new(),
                };
                (ev, before, after.clone())
            }
            (Change::Unreadable(len), _) => (
                FsEvent::Unreadable { path: c.path.clone(), offset: c.offset, len: *len },
                Vec::new(),
                Vec::new(),
            ),
            (Change::Landed(_) | Change::Dropped(_), _) => {
                return Err(format!("{:?} is a write's, done with its write", c.change));
            }
            (Change::Meta(_), _) => {
                return Err("metadata damage is done on its own".into());
            }
        };
        self.record(&ev).map_err(|_| format!("the model refused the damage {ev:?}"))?;
        if self.model.next_damage_id() == id {
            return Ok(None);
        }
        let damaged = Damaged {
            id,
            incarnation,
            when,
            class: self.keys.classes().class_of(&c.path),
            path: c.path,
            offset: c.offset,
            len: range.end - range.start,
            how: c.how,
            before,
            after,
            intended: None,
        };
        self.reported(&damaged);
        Ok(Some(damaged))
    }
    fn meta_damage(
        &mut self,
        when: crate::rot::When,
        c: &crate::rot::Choice,
        change: &crate::model::MetaChange,
    ) -> Result<Option<crate::rot::Damaged>, String> {
        use crate::model::MetaChange;
        if !matches!(when, crate::rot::When::Down | crate::rot::When::Live { .. }) {
            return Err(format!("metadata damage {change:?} is no read's or write's"));
        }
        if !self.model.is_wholly_at_rest(&c.path) {
            return Err(format!("the damager chose {:?}, not wholly at rest", c.path));
        }
        let size = self.model.size_of(&c.path).unwrap_or(0);
        let io = |e: io::Error| format!("damaging {:?}'s metadata: {e}", c.path);
        let (offset, len, before, after) = match change {
            MetaChange::Vanish => {
                for name in self.model.names_of(&c.path) {
                    std::fs::remove_file(self.feeder.at(&name)).map_err(io)?;
                }
                (0, size, Vec::new(), Vec::new())
            }
            MetaChange::Unopenable => (0, size, Vec::new(), Vec::new()),
            MetaChange::Resize { size: to } if *to < size => {
                let cut = self.feeder.read(&c.path, *to..size).map_err(io)?;
                let f = std::fs::OpenOptions::new().write(true).open(self.feeder.at(&c.path));
                f.and_then(|f| f.set_len(*to)).map_err(io)?;
                (*to, size - to, cut, Vec::new())
            }
            MetaChange::Resize { size: to } if *to > size => {
                let f = std::fs::OpenOptions::new().write(true).open(self.feeder.at(&c.path));
                f.and_then(|f| f.set_len(*to)).map_err(io)?;
                let added = usize::try_from(to - size).map_err(|e| e.to_string())?;
                (size, to - size, Vec::new(), vec![0; added])
            }
            MetaChange::Resize { .. } => return Ok(None),
        };
        let id = self.model.next_damage_id();
        let ev = FsEvent::Meta { path: c.path.clone(), change: change.clone() };
        self.record(&ev).map_err(|_| format!("the model refused the damage {ev:?}"))?;
        let damaged = crate::rot::Damaged {
            id,
            incarnation: self.launches.saturating_sub(1),
            when,
            class: self.keys.classes().class_of(&c.path),
            path: c.path.clone(),
            offset,
            len,
            how: c.how,
            before,
            after,
            intended: None,
        };
        self.reported(&damaged);
        Ok(Some(damaged))
    }
    fn reported(&mut self, damaged: &crate::rot::Damaged) {
        if let Some(o) = &self.observer {
            o.damaged(damaged);
        }
        let seq = self.seq;
        self.seq += 1;
        self.journal_record(&journal::Record::Damage { seq, damaged: damaged.clone() });
    }
    fn write_choice(
        &mut self,
        when: &crate::rot::When,
    ) -> Result<Option<crate::rot::Choice>, String> {
        use crate::rot::{Change, Rest, When};
        let When::Write { at, offset, len, .. } = when else { return Ok(None) };
        let incarnation = self.launches.saturating_sub(1);
        let Some(mut damager) = self.damager.take() else { return Ok(None) };
        let choice = {
            let rest = Rest::new(
                &self.model,
                self.keys.classes(),
                self.feeder.root(),
                incarnation,
                when.clone(),
            );
            damager.choose(&rest)
        };
        self.damager = Some(damager);
        let Some(c) = choice else { return Ok(None) };
        let size = self.model.size_of(&c.path).unwrap_or(0);
        let ok = c.path == at.path
            && match c.change {
                Change::Landed(n) => {
                    n == *len
                        && c.offset + n <= size
                        && offset + len <= size
                        && (c.offset + n <= *offset || offset + len <= c.offset)
                }
                Change::Dropped(n) => n == *len && c.offset == *offset,
                _ => false,
            };
        if !ok {
            return Err(format!(
                "the damager chose {c:?} for the write {when:?}, which it cannot be"
            ));
        }
        Ok(Some(c))
    }
    fn write_damage(
        &mut self,
        when: crate::rot::When,
        c: &crate::rot::Choice,
        events: &[FsEvent],
    ) -> Result<(), String> {
        use crate::rot::{Change, When};
        let When::Write { offset: aimed, .. } = &when else { return Ok(()) };
        let Some(FsEvent::Write { path, offset, data, old }) = events.first() else {
            return Err(format!("no write was performed for {when:?}"));
        };
        let id = self.model.next_damage_id();
        let incarnation = self.launches.saturating_sub(1);
        let (ev, intended) = match c.change {
            Change::Landed(n) => {
                let kept = self
                    .feeder
                    .read(path, *aimed..aimed + n)
                    .map_err(|e| format!("reading {path:?}: {e}"))?;
                let ev = FsEvent::Misdirect {
                    path: path.clone(),
                    intended: *aimed,
                    kept,
                    landed: *offset,
                    replaced: old.clone(),
                    data: data.clone(),
                };
                (ev, Some(*aimed))
            }
            Change::Dropped(_) => {
                let mut before = old.clone();
                before.resize(data.len(), 0);
                (
                    FsEvent::Lose {
                        path: path.clone(),
                        offset: *offset,
                        before,
                        after: data.clone(),
                    },
                    None,
                )
            }
            _ => return Ok(()),
        };
        self.record(&ev).map_err(|_| format!("the model refused the damage {ev:?}"))?;
        if self.model.next_damage_id() == id {
            return Ok(());
        }
        let mut before = old.clone();
        before.resize(data.len(), 0);
        let damaged = crate::rot::Damaged {
            id,
            incarnation,
            when,
            class: self.keys.classes().class_of(path),
            path: path.clone(),
            offset: *offset,
            len: data.len() as u64,
            how: c.how,
            before,
            after: data.clone(),
            intended,
        };
        self.reported(&damaged);
        Ok(())
    }
    fn report(&self, ctx: &OpCtx, action: Action) {
        if let Some(o) = &self.observer {
            o.fault(ctx.incarnation, &ctx.key, action);
        }
    }
    fn kill_at(&mut self, at: &types::FaultKey) {
        if self.state != State::Dead {
            self.kill_anchor = Some(at.clone());
        }
        self.kill_now();
    }
    fn evict(&mut self, path: &str) -> Result<bool, Fail> {
        let runs = self.model.failed_contents(path).map_err(|_| Fail::NOENT)?;
        if runs.is_empty() {
            return Ok(false);
        }
        if let Ok(f) = OpenOptions::new().write(true).open(self.feeder.at(path)) {
            for (offset, bytes) in &runs {
                f.write_all_at(bytes, *offset).map_err(|e| Fail::from_io(&e))?;
            }
        }
        self.record(&FsEvent::Evict { path: path.to_string() })
    }
    fn settle_at_the_kill(&mut self) {
        for h in self.handles.values_mut() {
            h.settled = true;
        }
    }
    fn release_own(&mut self, ino: u64) {
        let Some(path) = self.names.model_path(ino) else { return };
        let op = FsOp::new(FsOpKind::Release, path.clone());
        let ctx = self.ctx(&op);
        let (changed, err) = match self.record(&FsEvent::Release { path }) {
            Ok(c) => (c, None),
            Err(f) => (false, Some(f)),
        };
        self.journal(&ctx, &op, Action::Pass, changed, err);
    }
    fn handles_ended(&mut self) {
        for h in self.handles.values_mut() {
            h.file = None;
        }
    }
    fn unreleased(&self) -> String {
        let each: Vec<String> = self
            .handles
            .values()
            .map(|h| {
                let path = h
                    .file
                    .as_ref()
                    .and_then(|_| self.names.model_path(h.ino))
                    .unwrap_or_else(|| "?".into());
                let settled = if h.settled { ", settled" } else { "" };
                format!("{path:?} (inode {}, launch {}{settled})", h.ino, h.launch)
            })
            .collect();
        format!("{} handle(s) open: {}", each.len(), each.join("; "))
    }
    fn kill_now(&mut self) {
        self.state = State::Dead;
        if self.model.is_dead() {
            return;
        }
        self.settle_at_the_kill();
        let _ = self.record(&FsEvent::Kill);
        match &self.killer {
            Some(k) => {
                if let Err(e) = k.kill() {
                    self.problems.push(format!("killing the store: {e}"));
                }
            }
            None => self.problems.push("a kill with no process launched".into()),
        }
    }
    fn journal(
        &mut self,
        ctx: &OpCtx,
        op: &FsOp,
        action: Action,
        changed: bool,
        err: Option<Fail>,
    ) {
        let seq = self.seq;
        self.seq += 1;
        let size = if op.kind == FsOpKind::Truncate { op.offset } else { op.len };
        let offset =
            if matches!(op.kind, FsOpKind::Read | FsOpKind::Write) { op.offset } else { 0 };
        if let Some(j) = &mut self.journal {
            let e = journal::Entry {
                seq,
                incarnation: ctx.incarnation,
                key: ctx.key.clone(),
                size,
                offset,
                action,
                phase: ctx.phase,
                changed,
                errno: err.map(|f| f.0),
            };
            if let Err(e) = j.append(&journal::Record::Op(e)) {
                self.problems.push(format!("journal: {e}"));
            }
        }
    }
    fn ctx(&mut self, op: &FsOp) -> OpCtx {
        OpCtx {
            key: self.keys.next(op.kind, &op.path),
            phase: self.phase,
            incarnation: self.launches.saturating_sub(1),
            damaged: self.model.has_active_damage(),
            grows: match op.kind {
                FsOpKind::Write | FsOpKind::Fallocate => {
                    (op.offset + op.len).saturating_sub(self.model.size_of(&op.path).unwrap_or(0))
                }
                _ => 0,
            },
        }
    }
    fn file_of(&self, ino: u64) -> Result<Arc<File>, Fail> {
        if let Some(f) = self.handles.values().filter(|h| h.ino == ino).find_map(|h| h.file.clone())
        {
            return Ok(f);
        }
        let path = self.names.model_path(ino).ok_or(Fail::NOENT)?;
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.feeder.at(&path))
            .map_err(|e| Fail::from_io(&e))?;
        Ok(Arc::new(f))
    }
    fn attr(&self, ino: u64) -> Result<Attr, Fail> {
        let meta = match self.names.path(ino) {
            Some(p) => fs::symlink_metadata(self.feeder.at(&p)),
            None => self.file_of(ino)?.metadata(),
        }
        .map_err(|e| Fail::from_io(&e))?;
        let kind = if meta.is_dir() { Kind::Dir } else { Kind::File };
        let time = |s: i64, ns: i64| {
            let ns = u32::try_from(ns).unwrap_or(0);
            match u64::try_from(s) {
                Ok(s) => SystemTime::UNIX_EPOCH + std::time::Duration::new(s, ns),
                Err(_) => SystemTime::UNIX_EPOCH,
            }
        };
        Ok(Attr {
            ino,
            kind,
            size: meta.len(),
            blocks: meta.blocks(),
            nlink: u32::try_from(meta.nlink()).unwrap_or(u32::MAX),
            perm: u16::try_from(meta.mode() & 0o7777).unwrap_or(0o600),
            uid: meta.uid(),
            gid: meta.gid(),
            atime: time(meta.atime(), meta.atime_nsec()),
            mtime: time(meta.mtime(), meta.mtime_nsec()),
            ctime: time(meta.ctime(), meta.ctime_nsec()),
        })
    }
    fn dir_path(&self, parent: u64) -> Result<String, Fail> {
        match self.names.kind(parent) {
            Some(Kind::Dir) => self.names.path(parent).ok_or(Fail::NOENT),
            Some(Kind::File) => Err(Fail::NOTDIR),
            None => Err(Fail::NOENT),
        }
    }
    fn child(&self, parent: u64, name: &str) -> Result<String, Fail> {
        let dir = self.dir_path(parent)?;
        if dir.is_empty() && (name == ORPHANS || name == STAGING) {
            return Err(Fail::ACCES);
        }
        Ok(join(&dir, name))
    }
    fn learn(&mut self, path: &str) -> Result<u64, Fail> {
        let (ident, kind) = self.identify(path)?;
        Ok(self.names.learn(ident, kind, path))
    }
    fn note(&mut self, path: &str) -> Result<u64, Fail> {
        let (ident, kind) = self.identify(path)?;
        Ok(self.names.note(ident, kind, path))
    }
    fn identify(&self, path: &str) -> Result<((u64, u64), Kind), Fail> {
        let meta = fs::symlink_metadata(self.feeder.at(path)).map_err(|e| Fail::from_io(&e))?;
        let kind = if meta.is_dir() {
            Kind::Dir
        } else if meta.is_file() {
            Kind::File
        } else {
            return Err(Fail::NOTSUP);
        };
        Ok(((meta.dev(), meta.ino()), kind))
    }
    fn handle(&mut self, ino: u64, file: File, append: bool, dentry: Option<String>) -> u64 {
        let fh = self.next_fh;
        self.next_fh += 1;
        let dentry = dentry.map(|path| Dentry { path, gone: false });
        let h = Handle {
            ino,
            file: Some(Arc::new(file)),
            launch: self.launches,
            settled: false,
            append,
            dentry,
        };
        self.handles.insert(fh, h);
        fh
    }
    fn dentries_moved(&mut self, from: &str, to: Option<&str>, victim: bool) {
        let below = format!("{from}/");
        for h in self.handles.values_mut().filter(|h| h.file.is_some()) {
            let Some(d) = h.dentry.as_mut() else { continue };
            match to {
                Some(to) if victim && d.path == to && !d.gone => d.gone = true,
                Some(to) if d.path == from && !d.gone => d.path = to.to_string(),
                Some(to) if d.path.starts_with(&below) => {
                    d.path = format!("{to}/{}", &d.path[below.len()..]);
                }
                None if d.path == from && !d.gone => d.gone = true,
                _ => {}
            }
        }
    }
}
impl Disk {
    pub fn new(
        root: &Path,
        config: Config,
        policy: Box<dyn Policy>,
        latency: Box<dyn Latency>,
    ) -> io::Result<Disk> {
        let model = scanned(root)?;
        let meta = fs::metadata(root)?;
        let journal = match &config.journal {
            Some(p) => Some(journal::Writer::new(BufWriter::new(File::create(p)?))?),
            None => None,
        };
        let inner = Inner {
            model,
            feeder: Feeder::new(root),
            names: Names::new((meta.dev(), meta.ino())),
            keys: Keys::new(config.classes),
            journal,
            state: State::Dead,
            launches: 0,
            phase: NodePhase::Recovering,
            killer: None,
            pending_kill: false,
            writeback: config.writeback,
            capacity: None,
            observer: None,
            damager: None,
            kill_anchor: None,
            last_op: None,
            killing_at: None,
            unreported: std::collections::BTreeSet::new(),
            seq: 0,
            handles: BTreeMap::new(),
            serving: 0,
            unservable: None,
            awaiting_releases: 0,
            next_fh: 1,
            problems: Vec::new(),
            misread_served: std::collections::BTreeSet::new(),
            write_damage: None,
            boundaries: None,
        };
        Ok(Disk {
            inner: Mutex::new(inner),
            changed: Condvar::new(),
            policy: Mutex::new(Armed { policy, armed: true }),
            latency: Mutex::new(latency),
            on_release: Mutex::new(None),
            boundary_group: Mutex::new(None),
        })
    }
    #[must_use]
    pub fn root(&self) -> std::path::PathBuf {
        lock(&self.inner).feeder.root().to_path_buf()
    }
    pub fn continue_at(&self, launches: u64) {
        let mut i = lock(&self.inner);
        if i.launches == 0 {
            i.launches = launches;
        }
    }
    pub fn launching(&self) {
        let mut i = lock(&self.inner);
        self.live(&mut i, None);
    }
    pub fn launch(&self, kill: Box<dyn Kill>) {
        let mut i = lock(&self.inner);
        if i.pending_kill && i.state != State::Dead {
            i.pending_kill = false;
            i.killer = Some(kill);
            self.changed.notify_all();
            return;
        }
        self.live(&mut i, Some(kill));
    }
    fn live(&self, i: &mut MutexGuard<'_, Inner>, kill: Option<Box<dyn Kill>>) {
        i.launches += 1;
        if i.model.is_dead() {
            let _ = i.record(&FsEvent::Launch);
        }
        i.state = State::Live;
        self.changed.notify_all();
        i.keys.launch();
        i.pending_kill = kill.is_none();
        i.killer = kill;
        i.phase = NodePhase::Recovering;
        i.handles_ended();
        i.kill_anchor = None;
        i.last_op = None;
        i.killing_at = None;
        i.unreported.clear();
    }
    pub fn killed(&self) {
        self.killed_at();
    }
    pub fn killed_at(&self) -> Option<types::FaultKey> {
        let mut i = lock(&self.inner);
        let anchor = i.killing_at.take().unwrap_or_else(|| i.last_op.clone());
        i.state = State::Dead;
        i.pending_kill = false;
        self.changed.notify_all();
        if !i.model.is_dead() {
            i.settle_at_the_kill();
            let _ = i.record(&FsEvent::Kill);
        }
        anchor
    }
    pub fn killing(&self) {
        let mut i = lock(&self.inner);
        if i.state == State::Live && i.killing_at.is_none() {
            i.killing_at = Some(i.last_op.clone());
        }
    }
    pub fn set_capacity(&self, capacity: Option<u64>) {
        lock(&self.inner).capacity = capacity;
    }
    pub fn set_classes(&self, classes: FileClasses) {
        lock(&self.inner).keys.set_classes(classes);
    }
    pub fn set_policy(&self, policy: Box<dyn Policy>) {
        lock(&self.policy).policy = policy;
    }
    pub fn arm(&self, armed: bool) {
        lock(&self.policy).armed = armed;
    }
    pub fn set_observer(&self, observer: Box<dyn Observer>) {
        lock(&self.inner).observer = Some(observer);
    }
    pub fn set_damager(&self, damager: Box<dyn crate::rot::Damager>) {
        lock(&self.inner).damager = Some(damager);
    }
    pub fn damage_at_rest(&self) -> Result<Option<crate::rot::Damaged>, String> {
        let mut i = lock(&self.inner);
        if i.state != State::Dead {
            return Err("damage between incarnations needs the store killed first".into());
        }
        i.damage(crate::rot::When::Down)
    }
    #[must_use]
    pub fn kill_anchor(&self) -> Option<types::FaultKey> {
        lock(&self.inner).kill_anchor.clone()
    }
    #[must_use]
    pub fn last_op(&self) -> Option<types::FaultKey> {
        lock(&self.inner).last_op.clone()
    }
    pub fn leave_phase(&self, from: NodePhase, to: NodePhase) {
        let mut i = lock(&self.inner);
        if i.phase == from {
            i.phase = to;
        }
    }
    pub fn set_phase(&self, phase: NodePhase) {
        lock(&self.inner).phase = phase;
    }
    #[must_use]
    pub fn is_dead(&self) -> bool {
        lock(&self.inner).state == State::Dead
    }
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        lock(&self.inner).problems.clone()
    }
    pub fn power_loss(
        &self,
        fs: types::FsProfile,
        sector: u32,
        rng: &mut random::Choices,
    ) -> Result<(crate::model::CrashPlan, crate::model::CrashReport), String> {
        let (planned, report) =
            self.power_loss_by(fs, sector, &mut crate::model::Drawn::new(rng))?;
        Ok((planned.plan, report))
    }
    pub fn power_loss_by(
        &self,
        fs: types::FsProfile,
        sector: u32,
        planner: &mut dyn crate::model::CrashPlanner,
    ) -> Result<(crate::model::Planned, crate::model::CrashReport), String> {
        let mut i = lock(&self.inner);
        if i.state != State::Dead {
            return Err("a power loss needs the store killed first".into());
        }
        let planned = planner.plan(&i.model, fs, sector);
        let root = i.feeder.root().to_path_buf();
        let report =
            i.model.apply(&planned.plan, &root).map_err(|e| format!("applying the crash: {e}"))?;
        let active_before: Vec<u64> = i.model.active_damage().iter().map(|a| a.id).collect();
        i.model = i.model.after(&planned.plan);
        let seq = i.seq;
        i.seq += 1;
        let incarnation = i.launches.saturating_sub(1);
        if let Some(j) = &mut i.journal {
            let record = journal::Record::Crash { seq, incarnation, report: report.clone() };
            j.append(&record).map_err(|e| format!("journal: {e}"))?;
        }
        let active_after: Vec<u64> = i.model.active_damage().iter().map(|a| a.id).collect();
        let cleared: Vec<u64> =
            active_before.into_iter().filter(|id| !active_after.contains(id)).collect();
        i.report_cleared(&cleared);
        let meta = fs::metadata(&root).map_err(|e| format!("the backing directory: {e}"))?;
        i.names = i.names.rebuilt((meta.dev(), meta.ino()));
        i.handles_ended();
        Ok((planned, report))
    }
    pub fn take_boundaries(&self, dir: std::path::PathBuf) {
        lock(&self.inner).boundaries = Some(Boundaries { dir, taken: Vec::new(), peers: None });
    }
    pub fn take_boundaries_with(
        &self,
        dir: std::path::PathBuf,
        group: Arc<Mutex<()>>,
        peers: BoundaryPeers,
    ) {
        *lock(&self.boundary_group) = Some(group);
        lock(&self.inner).boundaries =
            Some(Boundaries { dir, taken: Vec::new(), peers: Some(peers) });
    }
    fn boundary_held<R>(&self, f: impl FnOnce() -> R) -> R {
        let group = lock(&self.boundary_group).clone();
        let _held = group.as_ref().map(|g| lock(g));
        f()
    }
    pub fn take_boundary_now(&self) {
        self.boundary_held(|| lock(&self.inner).boundary(None));
    }
    #[must_use]
    pub fn boundaries(&self) -> Vec<Boundary> {
        lock(&self.inner)
            .boundaries
            .as_mut()
            .map(|b| std::mem::take(&mut b.taken))
            .unwrap_or_default()
    }
    pub fn branch(
        &self,
        fs: types::FsProfile,
        sector: u32,
        planners: &mut [&mut dyn crate::model::CrashPlanner],
        to: &[std::path::PathBuf],
    ) -> Result<Vec<(crate::model::Planned, crate::model::CrashReport)>, String> {
        let i = lock(&self.inner);
        if i.state != State::Dead {
            return Err("a branch needs the store killed first".into());
        }
        if planners.len() != to.len() {
            return Err(format!("{} planners for {} images", planners.len(), to.len()));
        }
        let root = i.feeder.root().to_path_buf();
        let mut out = Vec::with_capacity(to.len());
        for (planner, dst) in planners.iter_mut().zip(to) {
            let planned = planner.plan(&i.model, fs, sector);
            copy_tree(&root, dst).map_err(|e| format!("copying to {}: {e}", dst.display()))?;
            let report = i
                .model
                .apply(&planned.plan, dst)
                .map_err(|e| format!("applying the crash to {}: {e}", dst.display()))?;
            out.push((planned, report));
        }
        Ok(out)
    }
    pub fn wipe(&self) -> Result<(), String> {
        let mut i = lock(&self.inner);
        if i.state != State::Dead {
            return Err("a wipe needs the store ended first".into());
        }
        let root = i.feeder.root().to_path_buf();
        let io = |e: io::Error| format!("wiping {}: {e}", root.display());
        for entry in fs::read_dir(&root).map_err(io)? {
            let path = entry.map_err(io)?.path();
            let meta = fs::symlink_metadata(&path).map_err(io)?;
            if meta.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) }
                .map_err(io)?;
        }
        let seq = i.seq;
        i.seq += 1;
        let incarnation = i.launches.saturating_sub(1);
        i.journal_record(&journal::Record::Wipe { seq, incarnation });
        let cleared: Vec<u64> = i.model.active_damage().iter().map(|a| a.id).collect();
        i.report_cleared(&cleared);
        i.model = i.model.emptied();
        let meta = fs::metadata(&root).map_err(io)?;
        i.names = i.names.rebuilt((meta.dev(), meta.ino()));
        i.handles_ended();
        i.unreported.clear();
        i.kill_anchor = None;
        i.last_op = None;
        i.killing_at = None;
        Ok(())
    }
    pub fn snapshot(&self, to: &Path) -> io::Result<()> {
        let i = lock(&self.inner);
        copy_tree(i.feeder.root(), to)
    }
    #[must_use]
    pub fn open_handles(&self) -> usize {
        lock(&self.inner).handles.len()
    }
    pub fn await_released(&self) -> Result<(), String> {
        self.await_released_within(RELEASES_WAIT)
    }
    pub fn await_released_within(&self, net: std::time::Duration) -> Result<(), String> {
        let mut i = lock(&self.inner);
        i.awaiting_releases += 1;
        self.changed.notify_all();
        let (mut i, waited) = self
            .changed
            .wait_timeout_while(i, net, |i| !i.handles.is_empty() && i.unservable.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        i.awaiting_releases -= 1;
        if i.handles.is_empty() {
            return Ok(());
        }
        let why = match &i.unservable {
            Some(why) => why.clone(),
            None if waited.timed_out() => {
                format!("not released within {net:?} of every process's exit: leaked")
            }
            None => {
                unreachable!("the wait ends with the table empty, unservable, or timed out")
            }
        };
        Err(format!("{}, unserved: {why}", i.unreleased()))
    }
    pub fn serving_began(&self) -> u64 {
        let mut i = lock(&self.inner);
        i.serving += 1;
        i.unservable = None;
        i.serving
    }
    pub fn serving_ended(&self, serving: u64, why: &str) {
        let mut i = lock(&self.inner);
        if i.serving == serving && i.unservable.is_none() {
            i.unservable = Some(why.to_string());
        }
        drop(i);
        self.changed.notify_all();
    }
    pub fn ended_unserved(&self) {
        let mut i = lock(&self.inner);
        if i.handles.values().any(|h| !h.settled) {
            let left = i.unreleased();
            i.problems.push(format!("the mount ended with {left}, unserved"));
        }
    }
    pub fn problem(&self, problem: String) {
        lock(&self.inner).problems.push(problem);
    }
    pub fn on_release(&self, hook: Box<dyn FnMut() + Send>) {
        *lock(&self.on_release) = Some(hook);
    }
    pub fn await_awaiting_releases(&self) {
        let i = lock(&self.inner);
        drop(
            self.changed
                .wait_while(i, |i| i.awaiting_releases == 0)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
    pub fn await_unservable(&self) -> String {
        let i = lock(&self.inner);
        let i = self
            .changed
            .wait_while(i, |i| i.unservable.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        i.unservable.clone().unwrap_or_default()
    }
    pub fn with_model<R>(&self, f: impl FnOnce(&StableModel) -> R) -> R {
        f(&lock(&self.inner).model)
    }
    pub fn mark_call(&self, invoke: u64, end: bool) {
        let mut i = lock(&self.inner);
        let (at, incarnation) = (i.seq, i.launches.saturating_sub(1));
        i.journal_record(&journal::Record::Call { at, incarnation, invoke, end });
    }
    pub fn flush_journal(&self) -> io::Result<()> {
        match &mut lock(&self.inner).journal {
            Some(j) => j.flush(),
            None => Ok(()),
        }
    }
    fn run<T>(
        &self,
        op: impl FnOnce(&Inner) -> Result<FsOp, Fail>,
        mutates: bool,
        body: impl FnOnce(&mut Inner, &FsOp, Action) -> Done<T>,
    ) -> Result<T, Fail> {
        let (op, ctx, launch, over) = {
            let mut i = lock(&self.inner);
            let op = op(&i)?;
            let ctx = i.ctx(&op);
            let over = ctx.grows > 0 && i.capacity.is_some_and(|c| i.model.used() + ctx.grows > c);
            if i.state == State::Dead {
                i.journal(&ctx, &op, Action::Pass, false, Some(Fail::IO));
                return Err(Fail::IO);
            }
            (op, ctx, i.launches, over)
        };
        let mut action = {
            let mut p = lock(&self.policy);
            if p.armed { p.policy.decide(&op, &ctx) } else { Action::Pass }
        };
        if !action.fits(op.kind) {
            action = Action::Pass;
        }
        if over && action == Action::Pass {
            action = Action::Errno(Errno::NoSpace);
        }
        let mut wait = lock(&self.latency).delay(&op);
        if let Action::Delay(d) = action {
            wait += d;
        }
        let mut i = lock(&self.inner);
        if !wait.is_zero() {
            i = self
                .changed
                .wait_timeout_while(i, wait, |i| i.launches == launch && i.state != State::Dead)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        if action.kills() && i.pending_kill {
            i = self
                .changed
                .wait_timeout_while(i, KILL_SWITCH_WAIT, |i| {
                    i.launches == launch && i.state != State::Dead && i.pending_kill
                })
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        let was_dead = i.state == State::Dead;
        let finish = |i: &mut Inner| -> Result<T, Fail> {
            let refuse = match i.state {
                _ if i.launches != launch => Some(Fail::IO),
                State::Dead => Some(Fail::IO),
                State::ReadOnly if mutates => Some(Fail::from(Errno::ReadOnly)),
                _ => None,
            };
            if let Some(f) = refuse {
                i.journal(&ctx, &op, action, false, Some(f));
                return Err(f);
            }
            i.last_op = Some(ctx.key.clone());
            let outcome = match action {
                Action::Errno(e) => {
                    i.report(&ctx, action);
                    Err(Fail::from(e))
                }
                Action::KillBefore => {
                    i.report(&ctx, action);
                    i.kill_at(&ctx.key);
                    Err(Fail::IO)
                }
                Action::JournalFailure(then) => {
                    i.report(&ctx, action);
                    i.state = match then {
                        Then::ReadOnly => State::ReadOnly,
                        Then::Dead => State::Dead,
                    };
                    Err(Fail::IO)
                }
                Action::WritebackError(e) => {
                    i.report(&ctx, action);
                    let ev = FsEvent::WritebackError { path: op.path.clone() };
                    let changed = match i.record(&ev) {
                        Ok(c) => c,
                        Err(f) => {
                            i.journal(&ctx, &op, action, false, Some(f));
                            return Err(f);
                        }
                    };
                    match i.writeback {
                        Writeback::Keep => {
                            i.journal(&ctx, &op, action, changed, Some(Fail::from(e)));
                            return Err(Fail::from(e));
                        }
                        Writeback::Revert => {
                            let r = i.evict(&op.path).map(|_| ());
                            let f = r.err().unwrap_or(Fail::from(e));
                            i.journal(&ctx, &op, action, changed, Some(f));
                            return Err(f);
                        }
                        Writeback::NextCall => {
                            let r = body(i, &op, Action::Pass).map(|(v, _)| v);
                            if let Some(file) = i.model.file_id(&op.path) {
                                i.unreported.insert(file);
                            }
                            i.journal(&ctx, &op, action, changed, r.as_ref().err().copied());
                            return r;
                        }
                    }
                }
                Action::Evict => {
                    i.report(&ctx, action);
                    match i.evict(&op.path) {
                        Ok(_) => body(i, &op, action),
                        Err(f) => Err(f),
                    }
                }
                Action::Pass => body(i, &op, action),
                Action::Misdirect | Action::Lose => {
                    i.report(&ctx, action);
                    let how = if action == Action::Misdirect {
                        types::Rot::Misdirect
                    } else {
                        types::Rot::Lose
                    };
                    let when = crate::rot::When::Write {
                        at: ctx.key.clone(),
                        offset: op.offset,
                        len: op.len,
                        how,
                    };
                    match i.write_choice(&when) {
                        Ok(Some(c)) => i.write_damage = Some((when, c)),
                        Ok(None) => {}
                        Err(e) => i.problems.push(e),
                    }
                    body(i, &op, action)
                }
                Action::Corrupt(read) => {
                    i.report(&ctx, action);
                    let when = crate::rot::When::Read {
                        at: ctx.key.clone(),
                        offset: op.offset,
                        len: op.len,
                        read,
                    };
                    if let Err(e) = i.damage(when) {
                        i.problems.push(e);
                    }
                    body(i, &op, action)
                }
                _ => {
                    i.report(&ctx, action);
                    body(i, &op, action)
                }
            };
            let write_damage = i.write_damage.take();
            match outcome {
                Ok((value, events)) => {
                    let mut changed = false;
                    for ev in &events {
                        match i.record(ev) {
                            Ok(c) => changed |= c,
                            Err(f) => {
                                i.journal(&ctx, &op, action, changed, Some(f));
                                return Err(f);
                            }
                        }
                    }
                    i.journal(&ctx, &op, action, changed, None);
                    if let Some((when, c)) = write_damage
                        && let Err(e) = i.write_damage(when, &c, &events)
                    {
                        i.problems.push(e);
                    }
                    if action == Action::DamageAfter
                        && let Err(e) = i.damage(crate::rot::When::Live { at: ctx.key.clone() })
                    {
                        i.problems.push(e);
                    }
                    if matches!(action, Action::KillAfter | Action::TornWrite(_)) {
                        i.kill_at(&ctx.key);
                    }
                    Ok(value)
                }
                Err(f) => {
                    i.journal(&ctx, &op, action, false, Some(f));
                    Err(f)
                }
            }
        };
        let opened = i.next_fh;
        let result = finish(&mut i);
        if result.is_err() {
            drop(i.handles.split_off(&opened));
        }
        if !was_dead && i.state == State::Dead {
            self.changed.notify_all();
        }
        result
    }
    pub fn lookup(&self, parent: u64, name: &str) -> Result<Attr, Fail> {
        let name = name.to_string();
        self.run(
            |i| Ok(FsOp::new(FsOpKind::Lookup, i.child(parent, &name)?)),
            false,
            |i, op, _| {
                let ino = i.learn(&op.path)?;
                Ok((i.attr(ino)?, vec![]))
            },
        )
    }
    pub fn getattr(&self, ino: u64) -> Result<Attr, Fail> {
        self.run(
            |i| Ok(FsOp::new(FsOpKind::Getattr, i.names.model_path(ino).ok_or(Fail::NOENT)?)),
            false,
            |i, _, _| Ok((i.attr(ino)?, vec![])),
        )
    }
    pub fn forget(&self, ino: u64, count: u64) {
        lock(&self.inner).names.forget(ino, count);
    }
    pub fn setattr(&self, ino: u64, set: &SetAttr) -> Result<Attr, Fail> {
        if let Some(size) = set.size {
            self.run(
                |i| {
                    let mut op =
                        FsOp::new(FsOpKind::Truncate, i.names.model_path(ino).ok_or(Fail::NOENT)?);
                    op.offset = size;
                    Ok(op)
                },
                true,
                |i, op, _| {
                    if i.names.kind(ino) != Some(Kind::File) {
                        return Err(Fail::ISDIR);
                    }
                    let f = i.file_of(ino)?;
                    let ev =
                        i.feeder.truncate(&f, &op.path, size).map_err(|e| Fail::from_io(&e))?;
                    Ok(((), vec![ev]))
                },
            )?;
        }
        if set.perm.is_none() && set.atime.is_none() && set.mtime.is_none() {
            return self.getattr(ino);
        }
        let set = set.clone();
        self.run(
            |i| Ok(FsOp::new(FsOpKind::Setattr, i.names.model_path(ino).ok_or(Fail::NOENT)?)),
            true,
            move |i, op, _| {
                let at = i.feeder.at(&op.path);
                if let Some(p) = set.perm {
                    let kind = i.names.kind(ino).unwrap_or(Kind::File);
                    fs::set_permissions(&at, backing_perm(kind, p))
                        .map_err(|e| Fail::from_io(&e))?;
                }
                if set.atime.is_some() || set.mtime.is_some() {
                    let f = File::options()
                        .write(i.names.kind(ino) == Some(Kind::File))
                        .read(true)
                        .open(&at)
                        .map_err(|e| Fail::from_io(&e))?;
                    let mut t = fs::FileTimes::new();
                    if let Some(a) = set.atime {
                        t = t.set_accessed(a);
                    }
                    if let Some(m) = set.mtime {
                        t = t.set_modified(m);
                    }
                    f.set_times(t).map_err(|e| Fail::from_io(&e))?;
                }
                Ok((i.attr(ino)?, vec![]))
            },
        )
    }
    pub fn open(&self, ino: u64, mode: OpenMode) -> Result<u64, Fail> {
        let fh = self.run(
            |i| Ok(FsOp::new(FsOpKind::Open, i.names.model_path(ino).ok_or(Fail::NOENT)?)),
            false,
            |i, op, _| {
                if i.names.kind(ino) != Some(Kind::File) {
                    return Err(Fail::ISDIR);
                }
                if i.model.unopenable(&op.path) {
                    return Err(Fail::IO);
                }
                let at = i.feeder.at(&op.path);
                let f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&at)
                    .or_else(|_| OpenOptions::new().read(true).open(&at))
                    .map_err(|e| Fail::from_io(&e))?;
                let dentry = (i.names.name_count(ino) == 1).then(|| op.path.clone());
                Ok((i.handle(ino, f, mode.append, dentry), vec![]))
            },
        )?;
        if mode.truncate
            && let Err(f) = self.setattr(ino, &SetAttr { size: Some(0), ..SetAttr::default() })
        {
            lock(&self.inner).handles.remove(&fh);
            self.changed.notify_all();
            return Err(f);
        }
        Ok(fh)
    }
    pub fn create(
        &self,
        parent: u64,
        name: &str,
        mode: OpenMode,
        perm: u16,
    ) -> Result<(Attr, u64), Fail> {
        let name = name.to_string();
        self.run(
            |i| Ok(FsOp::new(FsOpKind::Create, i.child(parent, &name)?)),
            true,
            |i, op, _| {
                let (f, ev) = i.feeder.create(&op.path).map_err(|e| Fail::from_io(&e))?;
                f.set_permissions(backing_perm(Kind::File, perm)).map_err(|e| Fail::from_io(&e))?;
                let ino = i.learn(&op.path)?;
                let fh = i.handle(ino, f, mode.append, Some(op.path.clone()));
                Ok(((i.attr(ino)?, fh), vec![ev]))
            },
        )
    }
    fn handle_ino(i: &Inner, fh: u64) -> Result<u64, Fail> {
        i.handles.get(&fh).filter(|h| h.file.is_some()).map(|h| h.ino).ok_or(Fail::BADF)
    }
    pub fn read(&self, fh: u64, offset: u64, len: u32) -> Result<Vec<u8>, Fail> {
        self.run(
            |i| {
                let ino = Self::handle_ino(i, fh)?;
                let mut op = FsOp::new(FsOpKind::Read, i.names.model_path(ino).ok_or(Fail::NOENT)?);
                op.offset = offset;
                op.len = u64::from(len);
                Ok(op)
            },
            false,
            |i, op, _| {
                if i.model.reads_unreadable(&op.path, offset..offset + u64::from(len)) {
                    return Err(Fail::IO);
                }
                let f = i.handles.get(&fh).and_then(|h| h.file.clone()).ok_or(Fail::BADF)?;
                let mut buf = vec![0; len as usize];
                let mut n = 0;
                while n < buf.len() {
                    match f.read_at(&mut buf[n..], offset + n as u64) {
                        Ok(0) => break,
                        Ok(k) => n += k,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) => return Err(Fail::from_io(&e)),
                    }
                }
                buf.truncate(n);
                let end = offset + n as u64;
                for (id, transient, at, bytes) in i.model.misreads(&op.path, offset..end) {
                    if transient && !i.misread_served.insert(id) {
                        continue;
                    }
                    let from = usize::try_from(at - offset).unwrap_or(usize::MAX);
                    if let Some(dst) = buf.get_mut(from..from + bytes.len()) {
                        dst.copy_from_slice(&bytes);
                    }
                }
                Ok((buf, vec![]))
            },
        )
    }
    pub fn write(&self, fh: u64, offset: u64, data: &[u8]) -> Result<u32, Fail> {
        self.run(
            |i| {
                let ino = Self::handle_ino(i, fh)?;
                let mut op =
                    FsOp::new(FsOpKind::Write, i.names.model_path(ino).ok_or(Fail::NOENT)?);
                op.offset = match i.handles.get(&fh) {
                    Some(Handle { append: true, file: Some(f), .. }) => {
                        f.metadata().map_err(|e| Fail::from_io(&e))?.len()
                    }
                    _ => offset,
                };
                op.len = data.len() as u64;
                Ok(op)
            },
            true,
            |i, op, action| {
                let h = i.handles.get(&fh).ok_or(Fail::BADF)?;
                let (f, append) = (h.file.clone().ok_or(Fail::BADF)?, h.append);
                let at = if append {
                    f.metadata().map_err(|e| Fail::from_io(&e))?.len()
                } else {
                    offset
                };
                let at = match &i.write_damage {
                    Some((_, c)) if matches!(c.change, crate::rot::Change::Landed(_)) => c.offset,
                    _ => at,
                };
                let n = match action {
                    Action::ShortWrite(n) | Action::TornWrite(n) => {
                        usize::try_from(n).unwrap_or(usize::MAX).min(data.len())
                    }
                    _ => data.len(),
                };
                let ev =
                    i.feeder.write(&f, &op.path, at, &data[..n]).map_err(|e| Fail::from_io(&e))?;
                Ok((u32::try_from(n).unwrap_or(u32::MAX), vec![ev]))
            },
        )
    }
    pub fn flush(&self, fh: u64) -> Result<(), Fail> {
        {
            let mut i = lock(&self.inner);
            let live = i.state == State::Live && i.killing_at.is_none();
            let launches = i.launches;
            let own = i.handles.get(&fh).filter(|h| live && !h.settled && h.launch == launches);
            if let Some(ino) = own.map(|h| h.ino) {
                i.release_own(ino);
            }
        }
        self.run(
            |i| {
                let ino = Self::handle_ino(i, fh)?;
                Ok(FsOp::new(FsOpKind::Flush, i.names.model_path(ino).ok_or(Fail::NOENT)?))
            },
            false,
            |_, _, _| Ok(((), vec![])),
        )
    }
    pub fn release(&self, fh: u64) {
        if let Some(hook) = lock(&self.on_release).as_mut() {
            hook();
        }
        drop(lock(&self.inner).handles.remove(&fh));
        self.changed.notify_all();
    }
    pub fn fsync(&self, fh: u64, datasync: bool) -> Result<(), Fail> {
        let kind = if datasync { FsOpKind::Fdatasync } else { FsOpKind::Fsync };
        self.boundary_held(|| self.fsync_held(fh, kind, datasync))
    }
    fn fsync_held(&self, fh: u64, kind: FsOpKind, datasync: bool) -> Result<(), Fail> {
        self.run(
            |i| {
                let ino = Self::handle_ino(i, fh)?;
                Ok(FsOp::new(kind, i.names.model_path(ino).ok_or(Fail::NOENT)?))
            },
            false,
            move |i, op, _| {
                if let Some(file) = i.model.file_id(&op.path)
                    && i.unreported.remove(&file)
                {
                    return Err(Fail::IO);
                }
                i.boundary(Some(op));
                let path = op.path.clone();
                let dentry = i
                    .handles
                    .get(&fh)
                    .and_then(|h| h.dentry.clone())
                    .filter(|d| d.gone || d.path != path);
                let ev = if datasync {
                    FsEvent::Fdatasync { path, dentry }
                } else {
                    FsEvent::Fsync { path, dentry }
                };
                Ok(((), vec![ev]))
            },
        )
    }
    pub fn mkdir(&self, parent: u64, name: &str, perm: u16) -> Result<Attr, Fail> {
        let name = name.to_string();
        self.run(
            |i| Ok(FsOp::new(FsOpKind::Mkdir, i.child(parent, &name)?)),
            true,
            |i, op, _| {
                let ev = i.feeder.mkdir(&op.path).map_err(|e| Fail::from_io(&e))?;
                fs::set_permissions(i.feeder.at(&op.path), backing_perm(Kind::Dir, perm))
                    .map_err(|e| Fail::from_io(&e))?;
                let ino = i.learn(&op.path)?;
                Ok((i.attr(ino)?, vec![ev]))
            },
        )
    }
    pub fn unlink(&self, parent: u64, name: &str) -> Result<(), Fail> {
        let name = name.to_string();
        self.run(
            |i| Ok(FsOp::new(FsOpKind::Unlink, i.child(parent, &name)?)),
            true,
            |i, op, _| {
                let ino = i.names.at(&op.path).map_or_else(|| i.note(&op.path), Ok)?;
                let ev = i.feeder.unlink(&op.path).map_err(|e| Fail::from_io(&e))?;
                if let FsEvent::Unlink { saved, .. } = &ev {
                    i.names.removed(ino, &op.path, Some(saved));
                }
                i.dentries_moved(&op.path, None, false);
                Ok(((), vec![ev]))
            },
        )
    }
    pub fn rmdir(&self, parent: u64, name: &str) -> Result<(), Fail> {
        let name = name.to_string();
        self.run(
            |i| Ok(FsOp::new(FsOpKind::Rmdir, i.child(parent, &name)?)),
            true,
            |i, op, _| {
                let ino = i.names.at(&op.path);
                let ev = i.feeder.rmdir(&op.path).map_err(|e| Fail::from_io(&e))?;
                if let Some(ino) = ino {
                    i.names.removed(ino, &op.path, None);
                }
                Ok(((), vec![ev]))
            },
        )
    }
    pub fn rename(
        &self,
        parent: u64,
        name: &str,
        new_parent: u64,
        new_name: &str,
        no_replace: bool,
    ) -> Result<(), Fail> {
        let (name, new_name) = (name.to_string(), new_name.to_string());
        self.run(
            |i| {
                let mut op = FsOp::new(FsOpKind::Rename, i.child(parent, &name)?);
                op.to = Some(i.child(new_parent, &new_name)?);
                Ok(op)
            },
            true,
            move |i, op, _| {
                let to = op.to.clone().ok_or(Fail::INVAL)?;
                let from_ino = i.names.at(&op.path).map_or_else(|| i.note(&op.path), Ok)?;
                let target = match fs::symlink_metadata(i.feeder.at(&to)) {
                    Ok(_) if no_replace => return Err(Fail::EXIST),
                    Ok(_) => Some(i.names.at(&to).map_or_else(|| i.note(&to), Ok)?),
                    Err(_) => None,
                };
                let ev = i.feeder.rename(&op.path, &to).map_err(|e| Fail::from_io(&e))?;
                if let FsEvent::Rename { saved, .. } = &ev
                    && let Some(t) = target
                    && t != from_ino
                {
                    i.names.removed(t, &to, saved.as_deref());
                }
                if target != Some(from_ino) {
                    i.names.renamed(from_ino, &op.path, &to);
                    i.dentries_moved(&op.path, Some(&to), target.is_some());
                }
                Ok(((), vec![ev]))
            },
        )
    }
    pub fn link(&self, ino: u64, new_parent: u64, new_name: &str) -> Result<Attr, Fail> {
        let new_name = new_name.to_string();
        self.run(
            |i| {
                let mut op = FsOp::new(FsOpKind::Link, i.names.path(ino).ok_or(Fail::NOENT)?);
                op.to = Some(i.child(new_parent, &new_name)?);
                Ok(op)
            },
            true,
            |i, op, _| {
                let to = op.to.clone().ok_or(Fail::INVAL)?;
                let ev = i.feeder.link(&op.path, &to).map_err(|e| Fail::from_io(&e))?;
                i.names.linked(ino, &to);
                Ok((i.attr(ino)?, vec![ev]))
            },
        )
    }
    pub fn symlink(&self, parent: u64, name: &str) -> Result<Attr, Fail> {
        let name = name.to_string();
        self.run(
            |i| Ok(FsOp::new(FsOpKind::Symlink, i.child(parent, &name)?)),
            true,
            |_, _, _| Err(Fail::NOTSUP),
        )
    }
    pub fn readdir(&self, ino: u64) -> Result<Vec<DirEntry>, Fail> {
        self.run(
            |i| Ok(FsOp::new(FsOpKind::Readdir, i.dir_path(ino)?)),
            false,
            |i, op, _| {
                let mut names: Vec<String> = fs::read_dir(i.feeder.at(&op.path))
                    .map_err(|e| Fail::from_io(&e))?
                    .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
                    .filter(|n| !(op.path.is_empty() && (n == ORPHANS || n == STAGING)))
                    .collect();
                names.sort();
                let mut out = Vec::new();
                for name in names {
                    let path = join(&op.path, &name);
                    let Ok(child) = i.note(&path) else { continue };
                    let kind = i.names.kind(child).unwrap_or(Kind::File);
                    out.push(DirEntry { ino: child, kind, name });
                }
                Ok((out, vec![]))
            },
        )
    }
    pub fn fsyncdir(&self, ino: u64) -> Result<(), Fail> {
        self.boundary_held(|| {
            self.run(
                |i| Ok(FsOp::new(FsOpKind::Fsyncdir, i.dir_path(ino)?)),
                false,
                |i, op, _| {
                    i.boundary(Some(op));
                    Ok(((), vec![FsEvent::Fsyncdir { path: op.path.clone() }]))
                },
            )
        })
    }
    pub fn fallocate(&self, fh: u64, offset: u64, len: u64, mode: i32) -> Result<(), Fail> {
        if mode != 0 {
            return Err(Fail::NOTSUP);
        }
        self.run(
            |i| {
                let ino = Self::handle_ino(i, fh)?;
                let mut op =
                    FsOp::new(FsOpKind::Fallocate, i.names.model_path(ino).ok_or(Fail::NOENT)?);
                op.offset = offset;
                op.len = len;
                Ok(op)
            },
            true,
            |i, op, _| {
                let f = i.handles.get(&fh).and_then(|h| h.file.clone()).ok_or(Fail::BADF)?;
                let size = f.metadata().map_err(|e| Fail::from_io(&e))?.len();
                let end = offset.saturating_add(len);
                if end <= size {
                    return Ok(((), vec![]));
                }
                let ev = i.feeder.truncate(&f, &op.path, end).map_err(|e| Fail::from_io(&e))?;
                Ok(((), vec![ev]))
            },
        )
    }
}
fn scanned(root: &Path) -> io::Result<StableModel> {
    let mut model = StableModel::new();
    for ev in Backing::new(root).scan()? {
        model.record(&ev).map_err(|e| io::Error::other(format!("{ev:?}: {e}")))?;
    }
    Ok(model)
}
