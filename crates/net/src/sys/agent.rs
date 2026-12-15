#![allow(unsafe_code)]
use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketFlags, SocketType,
};
use rustix::process::{Pid, WaitOptions};
use rustix::thread::{LinkNameSpaceType, UnshareFlags};
use std::ffi::CString;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
enum Step {
    Unshare = 1,
    Setgroups,
    UidMap,
    GidMap,
    RateLimits,
    OpenHub,
    OpenUser,
    CloseInherited,
    NewNetns,
    EnterNetns,
    Socket,
    ReturnToHub,
    Request,
}
fn step_name(code: u8) -> &'static str {
    match code {
        1 => "unshare the user and network namespaces",
        2 => "deny setgroups",
        3 => "write uid_map",
        4 => "write gid_map",
        5 => "turn off the hub's ICMP rate limits",
        6 => "open the hub's namespace",
        7 => "open the user namespace",
        8 => "close inherited descriptors",
        9 => "unshare a network namespace",
        10 => "enter the namespace",
        11 => "make the socket",
        12 => "return to the hub",
        13 => "read the request",
        _ => "report",
    }
}
const OP_NETNS: u8 = 1;
const OP_SOCKET: u8 = 2;
const REQUEST: usize = 16;
const REPORT: usize = 8;
#[derive(Debug)]
pub(crate) struct Agent {
    pid: Pid,
    socket: Option<OwnedFd>,
}
#[derive(Debug)]
pub(crate) struct Started {
    pub(crate) agent: Agent,
    pub(crate) hub: OwnedFd,
    pub(crate) user: Option<OwnedFd>,
}
struct Plan {
    unshare: UnshareFlags,
    maps: Option<(CString, CString)>,
}
fn cstring(s: String) -> io::Result<CString> {
    CString::new(s).map_err(io::Error::other)
}
impl Agent {
    pub(crate) fn start() -> io::Result<Started> {
        let root = rustix::process::geteuid().is_root();
        let (uid, gid) = (rustix::process::getuid().as_raw(), rustix::process::getgid().as_raw());
        let plan = Plan {
            unshare: if root {
                UnshareFlags::NEWNET
            } else {
                UnshareFlags::NEWUSER | UnshareFlags::NEWNET
            },
            maps: if root {
                None
            } else {
                Some((cstring(format!("0 {uid} 1"))?, cstring(format!("0 {gid} 1"))?))
            },
        };
        let (parent, child) = rustix::net::socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            serve(&plan, child.as_fd());
        }
        drop(child);
        let pid = Pid::from_raw(pid).ok_or_else(|| io::Error::other("fork returned pid 0"))?;
        let agent = Agent { pid, socket: Some(parent) };
        let mut fds = agent.receive("set up the lab")?;
        let hub = fds.pop_front().ok_or_else(|| io::Error::other("the agent sent no hub"))?;
        let user = if root {
            None
        } else {
            Some(
                fds.pop_front()
                    .ok_or_else(|| io::Error::other("the agent sent no user namespace"))?,
            )
        };
        Ok(Started { agent, hub, user })
    }
    fn socket(&self) -> io::Result<BorrowedFd<'_>> {
        self.socket.as_ref().map(AsFd::as_fd).ok_or_else(|| io::Error::other("the agent has ended"))
    }
    pub(crate) fn new_netns(&self) -> io::Result<OwnedFd> {
        self.request(OP_NETNS, [0; 3], None, "make a network namespace")
    }
    pub(crate) fn socket_in(
        &self,
        ns: BorrowedFd<'_>,
        domain: i32,
        ty: i32,
        protocol: i32,
    ) -> io::Result<OwnedFd> {
        self.request(OP_SOCKET, [domain, ty, protocol], Some(ns), "make a socket in a namespace")
    }
    fn request(
        &self,
        op: u8,
        args: [i32; 3],
        fd: Option<BorrowedFd<'_>>,
        what: &str,
    ) -> io::Result<OwnedFd> {
        let mut req = [0u8; REQUEST];
        req[0] = op;
        for (i, a) in args.iter().enumerate() {
            req[4 + 4 * i..8 + 4 * i].copy_from_slice(&a.to_ne_bytes());
        }
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        let fds;
        if let Some(fd) = fd {
            fds = [fd];
            if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
                return Err(io::Error::other("no room for the descriptor"));
            }
        }
        let sent = loop {
            match rustix::net::sendmsg(
                self.socket()?,
                &[IoSlice::new(&req)],
                &mut control,
                SendFlags::empty(),
            ) {
                Err(Errno::INTR) => {}
                r => break r?,
            }
        };
        if sent != REQUEST {
            return Err(io::Error::other("the agent took part of a request"));
        }
        let mut fds = self.receive(what)?;
        let fd =
            fds.pop_front().ok_or_else(|| io::Error::other(format!("{what}: no descriptor")))?;
        if !fds.is_empty() {
            return Err(io::Error::other(format!("{what}: more descriptors than asked for")));
        }
        Ok(fd)
    }
    fn receive(&self, what: &str) -> io::Result<std::collections::VecDeque<OwnedFd>> {
        let mut report = [0u8; REPORT];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let got = loop {
            match rustix::net::recvmsg(
                self.socket()?,
                &mut [IoSliceMut::new(&mut report)],
                &mut control,
                RecvFlags::CMSG_CLOEXEC,
            ) {
                Err(Errno::INTR) => {}
                r => break r?,
            }
        };
        let mut fds = std::collections::VecDeque::new();
        for msg in control.drain() {
            if let RecvAncillaryMessage::ScmRights(received) = msg {
                fds.extend(received);
            }
        }
        if got.bytes != REPORT {
            return Err(io::Error::other(format!(
                "{what}: the agent ended before reporting ({} of {REPORT} bytes)",
                got.bytes
            )));
        }
        if report[0] != 0 {
            let errno = i32::from_ne_bytes([report[4], report[5], report[6], report[7]]);
            let e = io::Error::from_raw_os_error(errno);
            return Err(io::Error::new(
                e.kind(),
                format!("{what}: {} failed: {e}", step_name(report[0])),
            ));
        }
        Ok(fds)
    }
    pub(crate) fn pid(&self) -> u32 {
        self.pid.as_raw_nonzero().get().unsigned_abs()
    }
}
impl Drop for Agent {
    fn drop(&mut self) {
        drop(self.socket.take());
        let _ = rustix::process::waitpid(Some(self.pid), WaitOptions::empty());
    }
}
fn report(socket: BorrowedFd<'_>, step: u8, errno: i32, fds: &[BorrowedFd<'_>]) -> bool {
    let mut r = [0u8; REPORT];
    r[0] = step;
    r[4..8].copy_from_slice(&errno.to_ne_bytes());
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !fds.is_empty() && !control.push(SendAncillaryMessage::ScmRights(fds)) {
        return false;
    }
    loop {
        match rustix::net::sendmsg(socket, &[IoSlice::new(&r)], &mut control, SendFlags::empty()) {
            Err(Errno::INTR) => {}
            r => return r == Ok(REPORT),
        }
    }
}
fn fail(socket: BorrowedFd<'_>, step: Step, e: Errno) -> ! {
    report(socket, step as u8, e.raw_os_error(), &[]);
    unsafe { libc::_exit(1) }
}
fn write_file(path: &std::ffi::CStr, data: &[u8]) -> Result<(), Errno> {
    let fd = rustix::fs::open(path, OFlags::WRONLY | OFlags::CLOEXEC, Mode::empty())?;
    let n = rustix::io::write(&fd, data)?;
    if n == data.len() { Ok(()) } else { Err(Errno::IO) }
}
fn close_all_but(keep: &mut [RawFd]) -> Result<(), Errno> {
    keep.sort_unstable();
    let mut next: u32 = 0;
    for &k in keep.iter() {
        let k = u32::try_from(k).map_err(|_| Errno::BADF)?;
        if k > next {
            close_range(next, k - 1)?;
        }
        next = k + 1;
    }
    close_range(next, u32::MAX)
}
fn close_range(first: u32, last: u32) -> Result<(), Errno> {
    let r = unsafe { libc::syscall(libc::SYS_close_range, first, last, 0u32) };
    if r == 0 {
        Ok(())
    } else {
        Err(Errno::from_raw_os_error(io::Error::last_os_error().raw_os_error().unwrap_or(5)))
    }
}
fn serve(plan: &Plan, socket: BorrowedFd<'_>) -> ! {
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
    if let Err(e) = write_file(c"/proc/sys/net/ipv4/icmp_ratemask", b"0") {
        fail(socket, Step::RateLimits, e);
    }
    let hub = match rustix::fs::open(
        c"/proc/self/ns/net",
        OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(f) => f,
        Err(e) => fail(socket, Step::OpenHub, e),
    };
    let user = if plan.maps.is_some() {
        match rustix::fs::open(
            c"/proc/self/ns/user",
            OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(f) => Some(f),
            Err(e) => fail(socket, Step::OpenUser, e),
        }
    } else {
        None
    };
    let mut keep = [socket.as_raw_fd(); 3];
    keep[1] = hub.as_raw_fd();
    let mut n = 2;
    if let Some(u) = &user {
        keep[2] = u.as_raw_fd();
        n = 3;
    }
    if let Err(e) = close_all_but(&mut keep[..n]) {
        fail(socket, Step::CloseInherited, e);
    }
    let sent = match &user {
        Some(u) => report(socket, 0, 0, &[hub.as_fd(), u.as_fd()]),
        None => report(socket, 0, 0, &[hub.as_fd()]),
    };
    drop(user);
    if !sent {
        unsafe { libc::_exit(1) }
    }
    loop {
        let mut req = [0u8; REQUEST];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let got = match rustix::net::recvmsg(
            socket,
            &mut [IoSliceMut::new(&mut req)],
            &mut control,
            RecvFlags::CMSG_CLOEXEC,
        ) {
            Ok(g) => g.bytes,
            Err(Errno::INTR) => continue,
            Err(_) => 0,
        };
        let mut attached: Option<OwnedFd> = None;
        for msg in control.drain() {
            if let RecvAncillaryMessage::ScmRights(fds) = msg {
                for fd in fds {
                    if attached.is_none() {
                        attached = Some(fd);
                    }
                }
            }
        }
        if got == 0 {
            unsafe { libc::_exit(0) }
        }
        if got != REQUEST {
            report(socket, Step::Request as u8, Errno::INVAL.raw_os_error(), &[]);
            continue;
        }
        let arg = |i: usize| {
            let at = 4 + 4 * i;
            i32::from_ne_bytes([req[at], req[at + 1], req[at + 2], req[at + 3]])
        };
        let made = match (req[0], &attached) {
            (OP_NETNS, None) => new_netns(socket, hub.as_fd()),
            (OP_SOCKET, Some(ns)) => {
                socket_in(socket, hub.as_fd(), ns.as_fd(), arg(0), arg(1), arg(2))
            }
            _ => Err((Step::Request, Errno::INVAL)),
        };
        drop(attached);
        match made {
            Ok(fd) => report(socket, 0, 0, &[fd.as_fd()]),
            Err((step, e)) => report(socket, step as u8, e.raw_os_error(), &[]),
        };
    }
}
fn return_to_hub(socket: BorrowedFd<'_>, hub: BorrowedFd<'_>) {
    if let Err(e) = rustix::thread::move_into_link_name_space(hub, Some(LinkNameSpaceType::Network))
    {
        fail(socket, Step::ReturnToHub, e);
    }
}
fn new_netns(socket: BorrowedFd<'_>, hub: BorrowedFd<'_>) -> Result<OwnedFd, (Step, Errno)> {
    unsafe { rustix::thread::unshare_unsafe(UnshareFlags::NEWNET) }
        .map_err(|e| (Step::NewNetns, e))?;
    let opened =
        rustix::fs::open(c"/proc/self/ns/net", OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty());
    return_to_hub(socket, hub);
    opened.map_err(|e| (Step::NewNetns, e))
}
fn socket_in(
    socket: BorrowedFd<'_>,
    hub: BorrowedFd<'_>,
    ns: BorrowedFd<'_>,
    domain: i32,
    ty: i32,
    protocol: i32,
) -> Result<OwnedFd, (Step, Errno)> {
    rustix::thread::move_into_link_name_space(ns, Some(LinkNameSpaceType::Network))
        .map_err(|e| (Step::EnterNetns, e))?;
    let fd = unsafe { libc::socket(domain, ty | libc::SOCK_CLOEXEC, protocol) };
    let made = if fd < 0 {
        let errno = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
        Err((Step::Socket, Errno::from_raw_os_error(errno)))
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    };
    return_to_hub(socket, hub);
    made
}
