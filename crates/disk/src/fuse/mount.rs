#![allow(unsafe_code)]
use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;
use rustix::mount::{MountFlags, MountPropagationFlags, UnmountFlags};
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketFlags, SocketType,
};
use rustix::process::{Pid, WaitOptions};
use rustix::thread::UnshareFlags;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
enum Step {
    Unshare = 1,
    Setgroups,
    UidMap,
    GidMap,
    Private,
    OpenDevice,
    Options,
    Mount,
    CloseInherited,
    EnterUser,
}
impl Step {
    fn name(code: u8) -> &'static str {
        match code {
            1 => "unshare",
            2 => "deny setgroups",
            3 => "write uid_map",
            4 => "write gid_map",
            5 => "make mounts private",
            6 => "open /dev/fuse",
            7 => "build the mount options",
            8 => "mount",
            9 => "close inherited descriptors",
            10 => "enter the lab's user namespace",
            _ => "report",
        }
    }
}
#[derive(Debug)]
struct Holder {
    pid: Pid,
    socket: Option<OwnedFd>,
}
impl Drop for Holder {
    fn drop(&mut self) {
        drop(self.socket.take());
        let _ = rustix::process::waitpid(Some(self.pid), WaitOptions::empty());
    }
}
#[derive(Debug)]
pub struct Mount {
    holder: Holder,
    user: Option<File>,
    mnt: File,
    mountpoint: PathBuf,
    owner: (u32, u32),
}
struct Plan<'a> {
    enter: Option<BorrowedFd<'a>>,
    unshare: UnshareFlags,
    maps: Option<(CString, CString)>,
    mountpoint: CString,
    options_tail: CString,
}
const OPTIONS: usize = 192;
fn cstring(bytes: impl Into<Vec<u8>>) -> io::Result<CString> {
    CString::new(bytes).map_err(io::Error::other)
}
impl Mount {
    pub fn new(mountpoint: &Path) -> io::Result<(Mount, OwnedFd)> {
        Mount::new_in(mountpoint, None)
    }
    pub fn new_in(mountpoint: &Path, user: Option<BorrowedFd<'_>>) -> io::Result<(Mount, OwnedFd)> {
        let root = rustix::process::geteuid().is_root();
        if root && user.is_some() {
            return Err(io::Error::other("a root harness mounts without a user namespace"));
        }
        let (uid, gid) = (rustix::process::getuid().as_raw(), rustix::process::getgid().as_raw());
        let (owner, group) = if root { (uid, gid) } else { (0, 0) };
        let plan = Plan {
            enter: user,
            unshare: if root || user.is_some() {
                UnshareFlags::NEWNS
            } else {
                UnshareFlags::NEWUSER | UnshareFlags::NEWNS
            },
            maps: if root || user.is_some() {
                None
            } else {
                Some((cstring(format!("0 {uid} 1"))?, cstring(format!("0 {gid} 1"))?))
            },
            mountpoint: cstring(mountpoint.as_os_str().as_bytes())?,
            options_tail: cstring(format!(",rootmode=40000,user_id={owner},group_id={group}"))?,
        };
        if plan.options_tail.as_bytes().len() + 24 > OPTIONS {
            return Err(io::Error::other("mount options too long"));
        }
        let (parent, child) = rustix::net::socketpair(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )?;
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            hold(&plan, child.as_fd());
        }
        drop(child);
        let pid = Pid::from_raw(pid).ok_or_else(|| io::Error::other("fork returned pid 0"))?;
        let holder = Holder { pid, socket: Some(parent) };
        let socket = holder.socket.as_ref().ok_or_else(|| io::Error::other("no socket"))?;
        let (status, device) = receive(socket.as_fd())?;
        if status[0] != 0 {
            let errno = i32::from_le_bytes([status[1], status[2], status[3], status[4]]);
            let e = io::Error::from_raw_os_error(errno);
            return Err(io::Error::new(
                e.kind(),
                format!("mounting the disk: {} failed: {e}", Step::name(status[0])),
            ));
        }
        let device = device.ok_or_else(|| io::Error::other("the holder sent no FUSE device"))?;
        let ns = |kind: &str| File::open(format!("/proc/{}/ns/{kind}", pid.as_raw_nonzero()));
        let mnt = ns("mnt")?;
        let user = if root { None } else { Some(ns("user")?) };
        Ok((
            Mount {
                holder,
                user,
                mnt,
                mountpoint: mountpoint.to_path_buf(),
                owner: (owner, group),
            },
            device,
        ))
    }
    #[must_use]
    pub fn user_ns(&self) -> Option<BorrowedFd<'_>> {
        self.user.as_ref().map(AsFd::as_fd)
    }
    #[must_use]
    pub fn mnt_ns(&self) -> BorrowedFd<'_> {
        self.mnt.as_fd()
    }
    #[must_use]
    pub fn mountpoint(&self) -> &Path {
        &self.mountpoint
    }
    #[must_use]
    pub fn owner(&self) -> (u32, u32) {
        self.owner
    }
    #[must_use]
    pub fn holder(&self) -> u32 {
        self.holder.pid.as_raw_nonzero().get().unsigned_abs()
    }
    pub fn others(&self) -> io::Result<Vec<u32>> {
        let ns = rustix::fs::fstat(&self.mnt)?;
        let holder = self.holder();
        let mut out = Vec::new();
        for e in std::fs::read_dir("/proc")? {
            let Ok(e) = e else { continue };
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
            if pid == holder || pid == std::process::id() {
                continue;
            }
            if in_ns(pid, &ns) {
                out.push(pid);
            }
        }
        out.sort_unstable();
        Ok(out)
    }
    #[must_use]
    pub fn has(&self, pid: u32) -> bool {
        pid != self.holder()
            && pid != std::process::id()
            && rustix::fs::fstat(&self.mnt).is_ok_and(|ns| in_ns(pid, &ns))
    }
}
fn in_ns(pid: u32, ns: &rustix::fs::Stat) -> bool {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return false };
    tasks.flatten().any(|t| {
        rustix::fs::stat(t.path().join("ns/mnt"))
            .is_ok_and(|m| (m.st_dev, m.st_ino) == (ns.st_dev, ns.st_ino))
    })
}
fn receive(socket: BorrowedFd<'_>) -> io::Result<([u8; 5], Option<OwnedFd>)> {
    let mut status = [0u8; 5];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let got = loop {
        match rustix::net::recvmsg(
            socket,
            &mut [IoSliceMut::new(&mut status)],
            &mut control,
            RecvFlags::CMSG_CLOEXEC,
        ) {
            Err(Errno::INTR) => {}
            r => break r?,
        }
    };
    if got.bytes != status.len() {
        return Err(io::Error::other(format!(
            "the holder ended before reporting ({} of 5 bytes)",
            got.bytes
        )));
    }
    let mut device = None;
    for msg in control.drain() {
        if let RecvAncillaryMessage::ScmRights(fds) = msg {
            for fd in fds {
                device.get_or_insert(fd);
            }
        }
    }
    Ok((status, device))
}
fn fail(socket: BorrowedFd<'_>, step: Step, e: Errno) -> ! {
    let mut status = [step as u8, 0, 0, 0, 0];
    status[1..].copy_from_slice(&e.raw_os_error().to_le_bytes());
    let _ = rustix::io::write(socket, &status);
    unsafe { libc::_exit(1) }
}
fn close_range(first: u32, last: u32) -> Result<(), Errno> {
    if first > last {
        return Ok(());
    }
    let r = unsafe { libc::syscall(libc::SYS_close_range, first, last, 0u32) };
    if r == 0 {
        Ok(())
    } else {
        Err(Errno::from_raw_os_error(io::Error::last_os_error().raw_os_error().unwrap_or(5)))
    }
}
fn close_all_but(keep: [i32; 2]) -> Result<(), Errno> {
    let mut k = keep.map(|f| u32::try_from(f).unwrap_or(u32::MAX));
    k.sort_unstable();
    if k[0] > 0 {
        close_range(0, k[0] - 1)?;
    }
    close_range(k[0] + 1, k[1].saturating_sub(1))?;
    close_range(k[1] + 1, u32::MAX)
}
fn options(buf: &mut [u8; OPTIONS], fd: i32, tail: &CStr) -> Option<usize> {
    let mut n = 0;
    let mut put = |b: &[u8]| -> Option<()> {
        let end = n + b.len();
        buf.get_mut(n..end)?.copy_from_slice(b);
        n = end;
        Some(())
    };
    put(b"fd=")?;
    let mut digits = [0u8; 10];
    let mut v = u32::try_from(fd).ok()?;
    let mut i = digits.len();
    loop {
        i -= 1;
        digits[i] = b'0' + u8::try_from(v % 10).ok()?;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    put(&digits[i..])?;
    put(tail.to_bytes_with_nul())?;
    Some(n)
}
fn hold(plan: &Plan<'_>, socket: BorrowedFd<'_>) -> ! {
    if let Some(user) = plan.enter
        && let Err(e) = rustix::thread::move_into_link_name_space(
            user,
            Some(rustix::thread::LinkNameSpaceType::User),
        )
    {
        fail(socket, Step::EnterUser, e);
    }
    if let Err(e) = unsafe { rustix::thread::unshare_unsafe(plan.unshare) } {
        fail(socket, Step::Unshare, e);
    }
    if let Some((uid_map, gid_map)) = &plan.maps {
        if let Err(e) = write_file(c"/proc/self/setgroups", b"deny") {
            fail(socket, Step::Setgroups, e);
        }
        if let Err(e) = write_file(c"/proc/self/uid_map", uid_map.as_bytes()) {
            fail(socket, Step::UidMap, e);
        }
        if let Err(e) = write_file(c"/proc/self/gid_map", gid_map.as_bytes()) {
            fail(socket, Step::GidMap, e);
        }
    }
    if let Err(e) = rustix::mount::mount_change(
        c"/",
        MountPropagationFlags::PRIVATE | MountPropagationFlags::REC,
    ) {
        fail(socket, Step::Private, e);
    }
    let device = match rustix::fs::open(c"/dev/fuse", OFlags::RDWR | OFlags::CLOEXEC, Mode::empty())
    {
        Ok(d) => d,
        Err(e) => fail(socket, Step::OpenDevice, e),
    };
    let mut buf = [0u8; OPTIONS];
    let Some(len) = options(&mut buf, device.as_raw_fd(), &plan.options_tail) else {
        fail(socket, Step::Options, Errno::NAMETOOLONG)
    };
    let Ok(data) = CStr::from_bytes_with_nul(&buf[..len]) else {
        fail(socket, Step::Options, Errno::INVAL)
    };
    if let Err(e) = rustix::mount::mount(
        c"tahqiq",
        plan.mountpoint.as_c_str(),
        c"fuse.tahqiq",
        MountFlags::NOSUID | MountFlags::NODEV,
        Some(data),
    ) {
        fail(socket, Step::Mount, e);
    }
    if let Err(e) = close_all_but([socket.as_raw_fd(), device.as_raw_fd()]) {
        fail(socket, Step::CloseInherited, e);
    }
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let fds = [device.as_fd()];
    let sent = control.push(SendAncillaryMessage::ScmRights(&fds))
        && rustix::net::sendmsg(socket, &[IoSlice::new(&[0; 5])], &mut control, SendFlags::empty())
            == Ok(5);
    drop(device);
    if !sent {
        unsafe { libc::_exit(1) }
    }
    let mut byte = [0u8; 1];
    while rustix::io::read(socket, &mut byte) == Err(Errno::INTR) {}
    let _ = rustix::mount::unmount(plan.mountpoint.as_c_str(), UnmountFlags::DETACH);
    unsafe { libc::_exit(0) }
}
fn write_file(path: &CStr, data: &[u8]) -> Result<(), Errno> {
    let fd = rustix::fs::open(path, OFlags::WRONLY | OFlags::CLOEXEC, Mode::empty())?;
    let n = rustix::io::write(&fd, data)?;
    if n == data.len() { Ok(()) } else { Err(Errno::IO) }
}
