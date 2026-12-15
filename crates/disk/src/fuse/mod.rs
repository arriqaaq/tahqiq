mod mount;
pub use self::mount::Mount;
use crate::serve::{Attr, DirEntry, Disk, Fail, Kind, OpenMode, ROOT, SetAttr};
use fuser::{
    BackgroundSession, Config, Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags,
    Generation, INodeNo, LockOwner, OpenFlags, RenameFlags, ReplyAttr, ReplyCreate, ReplyData,
    ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request, Session,
    SessionACL, TimeOrNow, WriteFlags,
};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};
const TTL: Duration = Duration::ZERO;
const _: () = assert!(ROOT == INodeNo::ROOT.0, "the disk's root is FUSE's root");
fn errno(f: Fail) -> Errno {
    Errno::from_i32(f.0)
}
fn name(n: &OsStr) -> Result<&str, Errno> {
    n.to_str().ok_or(Errno::EINVAL)
}
fn file_attr(a: &Attr, (uid, gid): (u32, u32)) -> FileAttr {
    FileAttr {
        ino: INodeNo(a.ino),
        size: a.size,
        blocks: a.blocks,
        atime: a.atime,
        mtime: a.mtime,
        ctime: a.ctime,
        crtime: a.ctime,
        kind: file_type(a.kind),
        perm: a.perm,
        nlink: a.nlink,
        uid,
        gid,
        rdev: 0,
        blksize: 4096,
        flags: 0,
    }
}
fn file_type(k: Kind) -> FileType {
    match k {
        Kind::File => FileType::RegularFile,
        Kind::Dir => FileType::Directory,
    }
}
fn perm(mode: u32, umask: u32) -> u16 {
    u16::try_from(mode & !umask & 0o7777).unwrap_or(0o600)
}
fn open_mode(flags: i32) -> OpenMode {
    OpenMode { append: flags & libc::O_APPEND != 0, truncate: flags & libc::O_TRUNC != 0 }
}
fn time(t: TimeOrNow) -> SystemTime {
    match t {
        TimeOrNow::SpecificTime(t) => t,
        TimeOrNow::Now => SystemTime::now(),
    }
}
fn reply_empty(reply: ReplyEmpty, r: Result<(), Fail>) {
    match r {
        Ok(()) => reply.ok(),
        Err(f) => reply.error(errno(f)),
    }
}
struct Fs {
    disk: Arc<Disk>,
    owner: (u32, u32),
    dirs: Mutex<BTreeMap<u64, Option<Arc<Vec<DirEntry>>>>>,
    next_dir: AtomicU64,
    serving: u64,
}
struct Serving<'a>(&'a Fs);
impl Drop for Serving<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.disk.serving_ended(self.0.serving, "a serving thread panicked");
        }
    }
}
impl Fs {
    fn serving(&self) -> Serving<'_> {
        Serving(self)
    }
    fn attr(&self, a: &Attr) -> FileAttr {
        file_attr(a, self.owner)
    }
    fn reply_entry(&self, reply: ReplyEntry, r: Result<Attr, Fail>) {
        match r {
            Ok(a) => reply.entry(&TTL, &self.attr(&a), Generation(0)),
            Err(f) => reply.error(errno(f)),
        }
    }
    fn listing(&self, fh: u64) -> Option<Arc<Vec<DirEntry>>> {
        self.dirs.lock().unwrap_or_else(PoisonError::into_inner).get(&fh).cloned().flatten()
    }
    fn set_listing(&self, fh: u64, l: Arc<Vec<DirEntry>>) {
        let mut dirs = self.dirs.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = dirs.get_mut(&fh) {
            *slot = Some(l);
        }
    }
}
impl Filesystem for Fs {
    fn destroy(&mut self) {
        self.disk.serving_ended(self.serving, "the session ended");
    }
    fn lookup(&self, _req: &Request, parent: INodeNo, n: &OsStr, reply: ReplyEntry) {
        let _serving = self.serving();
        match name(n) {
            Ok(n) => self.reply_entry(reply, self.disk.lookup(parent.0, n)),
            Err(e) => reply.error(e),
        }
    }
    fn forget(&self, _req: &Request, ino: INodeNo, nlookup: u64) {
        let _serving = self.serving();
        self.disk.forget(ino.0, nlookup);
    }
    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        let _serving = self.serving();
        match self.disk.getattr(ino.0) {
            Ok(a) => reply.attr(&TTL, &self.attr(&a)),
            Err(f) => reply.error(errno(f)),
        }
    }
    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        _fh: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<fuser::BsdFileFlags>,
        reply: ReplyAttr,
    ) {
        let _serving = self.serving();
        if uid.is_some() || gid.is_some() {
            reply.error(Errno::EPERM);
            return;
        }
        let set = SetAttr {
            size,
            perm: mode.map(|m| u16::try_from(m & 0o7777).unwrap_or(0)),
            atime: atime.map(time),
            mtime: mtime.map(time),
        };
        match self.disk.setattr(ino.0, &set) {
            Ok(a) => reply.attr(&TTL, &self.attr(&a)),
            Err(f) => reply.error(errno(f)),
        }
    }
    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        n: &OsStr,
        mode: u32,
        umask: u32,
        reply: ReplyEntry,
    ) {
        let _serving = self.serving();
        match name(n) {
            Ok(n) => {
                self.reply_entry(reply, self.disk.mkdir(parent.0, n, perm(mode, umask)));
            }
            Err(e) => reply.error(e),
        }
    }
    fn unlink(&self, _req: &Request, parent: INodeNo, n: &OsStr, reply: ReplyEmpty) {
        let _serving = self.serving();
        match name(n) {
            Ok(n) => reply_empty(reply, self.disk.unlink(parent.0, n)),
            Err(e) => reply.error(e),
        }
    }
    fn rmdir(&self, _req: &Request, parent: INodeNo, n: &OsStr, reply: ReplyEmpty) {
        let _serving = self.serving();
        match name(n) {
            Ok(n) => reply_empty(reply, self.disk.rmdir(parent.0, n)),
            Err(e) => reply.error(e),
        }
    }
    fn symlink(
        &self,
        _req: &Request,
        parent: INodeNo,
        link_name: &OsStr,
        _target: &Path,
        reply: ReplyEntry,
    ) {
        let _serving = self.serving();
        match name(link_name) {
            Ok(n) => self.reply_entry(reply, self.disk.symlink(parent.0, n)),
            Err(e) => reply.error(e),
        }
    }
    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        n: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        reply: ReplyEmpty,
    ) {
        let _serving = self.serving();
        if !(flags - RenameFlags::RENAME_NOREPLACE).is_empty() {
            reply.error(Errno::EINVAL);
            return;
        }
        let no_replace = flags.contains(RenameFlags::RENAME_NOREPLACE);
        match (name(n), name(newname)) {
            (Ok(n), Ok(new)) => {
                reply_empty(reply, self.disk.rename(parent.0, n, newparent.0, new, no_replace));
            }
            (Err(e), _) | (_, Err(e)) => reply.error(e),
        }
    }
    fn link(
        &self,
        _req: &Request,
        ino: INodeNo,
        newparent: INodeNo,
        newname: &OsStr,
        reply: ReplyEntry,
    ) {
        let _serving = self.serving();
        match name(newname) {
            Ok(n) => self.reply_entry(reply, self.disk.link(ino.0, newparent.0, n)),
            Err(e) => reply.error(e),
        }
    }
    fn open(&self, _req: &Request, ino: INodeNo, flags: OpenFlags, reply: ReplyOpen) {
        let _serving = self.serving();
        match self.disk.open(ino.0, open_mode(flags.0)) {
            Ok(fh) => reply.opened(FileHandle(fh), FopenFlags::FOPEN_DIRECT_IO),
            Err(f) => reply.error(errno(f)),
        }
    }
    fn read(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let _serving = self.serving();
        match self.disk.read(fh.0, offset, size) {
            Ok(data) => reply.data(&data),
            Err(f) => reply.error(errno(f)),
        }
    }
    fn write(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let _serving = self.serving();
        match self.disk.write(fh.0, offset, data) {
            Ok(n) => reply.written(n),
            Err(f) => reply.error(errno(f)),
        }
    }
    fn flush(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _lock_owner: LockOwner,
        reply: ReplyEmpty,
    ) {
        let _serving = self.serving();
        reply_empty(reply, self.disk.flush(fh.0));
    }
    fn release(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        let _serving = self.serving();
        self.disk.release(fh.0);
        reply.ok();
    }
    fn fsync(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        datasync: bool,
        reply: ReplyEmpty,
    ) {
        let _serving = self.serving();
        reply_empty(reply, self.disk.fsync(fh.0, datasync));
    }
    fn opendir(&self, _req: &Request, _ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        let _serving = self.serving();
        let fh = self.next_dir.fetch_add(1, Ordering::Relaxed);
        self.dirs.lock().unwrap_or_else(PoisonError::into_inner).insert(fh, None);
        reply.opened(FileHandle(fh), FopenFlags::empty());
    }
    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let _serving = self.serving();
        let listing = match self.listing(fh.0).filter(|_| offset > 0) {
            Some(l) => l,
            None => match self.disk.readdir(ino.0) {
                Ok(l) => {
                    let l = Arc::new(l);
                    self.set_listing(fh.0, l.clone());
                    l
                }
                Err(f) => {
                    reply.error(errno(f));
                    return;
                }
            },
        };
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        for (i, e) in listing.iter().enumerate().skip(start) {
            if reply.add(INodeNo(e.ino), i as u64 + 1, file_type(e.kind), &e.name) {
                break;
            }
        }
        reply.ok();
    }
    fn releasedir(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        reply: ReplyEmpty,
    ) {
        let _serving = self.serving();
        self.dirs.lock().unwrap_or_else(PoisonError::into_inner).remove(&fh.0);
        reply.ok();
    }
    fn fsyncdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        let _serving = self.serving();
        reply_empty(reply, self.disk.fsyncdir(ino.0));
    }
    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        let _serving = self.serving();
        match rustix::fs::statvfs(self.disk.root()) {
            Ok(s) => {
                let u32_of = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
                reply.statfs(
                    s.f_blocks,
                    s.f_bfree,
                    s.f_bavail,
                    s.f_files,
                    s.f_ffree,
                    u32_of(s.f_bsize),
                    u32_of(s.f_namemax),
                    u32_of(s.f_frsize),
                );
            }
            Err(e) => reply.error(Errno::from_i32(e.raw_os_error())),
        }
    }
    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        n: &OsStr,
        mode: u32,
        umask: u32,
        flags: i32,
        reply: ReplyCreate,
    ) {
        let _serving = self.serving();
        let n = match name(n) {
            Ok(n) => n,
            Err(e) => {
                reply.error(e);
                return;
            }
        };
        match self.disk.create(parent.0, n, open_mode(flags), perm(mode, umask)) {
            Ok((a, fh)) => {
                reply.created(
                    &TTL,
                    &self.attr(&a),
                    Generation(0),
                    FileHandle(fh),
                    FopenFlags::FOPEN_DIRECT_IO,
                );
            }
            Err(f) => reply.error(errno(f)),
        }
    }
    fn fallocate(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        length: u64,
        mode: i32,
        reply: ReplyEmpty,
    ) {
        let _serving = self.serving();
        reply_empty(reply, self.disk.fallocate(fh.0, offset, length, mode));
    }
}
#[derive(Debug)]
pub struct Mounted {
    disk: Arc<Disk>,
    mount: Option<Mount>,
    session: Option<BackgroundSession>,
    serving: u64,
}
impl Mounted {
    pub fn new(disk: Arc<Disk>, mountpoint: &Path, threads: usize) -> io::Result<Mounted> {
        Mounted::new_in(disk, mountpoint, threads, None)
    }
    pub fn new_in(
        disk: Arc<Disk>,
        mountpoint: &Path,
        threads: usize,
        user: Option<std::os::fd::BorrowedFd<'_>>,
    ) -> io::Result<Mounted> {
        if threads == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "serving on no thread"));
        }
        let (mount, fuse) = Mount::new_in(mountpoint, user)?;
        let mut config = Config::default();
        config.n_threads = Some(threads);
        config.clone_fd = threads > 1;
        config.acl = SessionACL::All;
        let fs = Fs {
            disk: disk.clone(),
            owner: mount.owner(),
            dirs: Mutex::new(BTreeMap::new()),
            next_dir: AtomicU64::new(1),
            serving: disk.serving_began(),
        };
        let serving = fs.serving;
        let session = Session::from_fd(fs, fuse, SessionACL::All, config)?.spawn()?;
        Ok(Mounted { disk, mount: Some(mount), session: Some(session), serving })
    }
    #[must_use]
    pub fn disk(&self) -> &Arc<Disk> {
        &self.disk
    }
    #[must_use]
    pub fn mount(&self) -> &Mount {
        self.mount.as_ref().unwrap_or_else(|| panic!("the mount was ended"))
    }
    #[must_use]
    pub fn try_mount(&self) -> Option<&Mount> {
        self.mount.as_ref()
    }
    pub fn outlived(&self) -> Result<(), String> {
        self.mount.as_ref().map_or(Ok(()), outlived)
    }
    pub fn unmount(mut self) -> io::Result<()> {
        self.end()
    }
    pub fn end(&mut self) -> io::Result<()> {
        let mut errors = Vec::new();
        if let Some(mount) = &self.mount {
            if let Err(e) = outlived(mount) {
                errors.push(e);
            }
            if let Err(e) = watch_holder(&self.disk, self.serving, mount) {
                errors.push(e);
            }
            if let Err(e) = self.disk.await_released() {
                errors.push(e);
            }
        }
        drop(self.mount.take());
        if let Some(s) = self.session.take()
            && let Err(e) = s.join()
        {
            errors.push(e.to_string());
        }
        if errors.is_empty() { Ok(()) } else { Err(io::Error::other(errors.join("; "))) }
    }
}
fn outlived(mount: &Mount) -> Result<(), String> {
    let mut found = std::collections::BTreeSet::new();
    loop {
        let others = mount.others().map_err(|e| format!("listing the mount's processes: {e}"))?;
        if others.is_empty() {
            break;
        }
        for pid in others {
            let p = i32::try_from(pid)
                .ok()
                .and_then(rustix::process::Pid::from_raw)
                .ok_or_else(|| format!("pid {pid} out of range"))?;
            let fd = match rustix::process::pidfd_open(p, rustix::process::PidfdFlags::empty()) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::SRCH) => continue,
                Err(e) => return Err(format!("opening pid {pid}: {e}")),
            };
            if !mount.has(pid) {
                continue;
            }
            found.insert(pid);
            match rustix::process::pidfd_send_signal(&fd, rustix::process::Signal::KILL) {
                Ok(()) | Err(rustix::io::Errno::SRCH) => {}
                Err(e) => return Err(format!("killing pid {pid}: {e}")),
            }
            let mut fds = [rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN)];
            while rustix::event::poll(&mut fds, None) == Err(rustix::io::Errno::INTR) {}
        }
    }
    if found.is_empty() {
        return Ok(());
    }
    Err(format!("processes outlived the store's kill in the mount's namespace: {found:?}"))
}
fn watch_holder(disk: &Arc<Disk>, serving: u64, mount: &Mount) -> Result<(), String> {
    let disk = disk.clone();
    let pid = i32::try_from(mount.holder())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .ok_or_else(|| format!("the holder's pid {} is out of range", mount.holder()))?;
    let fd = rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty())
        .map_err(|e| format!("watching the mount's holder: {e}"))?;
    std::thread::spawn(move || {
        let mut fds = [rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN)];
        while rustix::event::poll(&mut fds, None) == Err(rustix::io::Errno::INTR) {}
        disk.serving_ended(serving, "the mount's holder exited");
    });
    Ok(())
}
impl Drop for Mounted {
    fn drop(&mut self) {
        if self.mount.is_some() {
            self.disk.ended_unserved();
        }
        drop(self.mount.take());
        drop(self.session.take());
    }
}
