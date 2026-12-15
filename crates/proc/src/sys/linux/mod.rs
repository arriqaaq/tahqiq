mod pre_exec;
use crate::exit::Status;
use crate::procfs;
use crate::spec::Spec;
use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, Signal, WaitId, WaitIdOptions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::process::Command;
use std::time::Duration;
#[derive(Debug)]
pub(crate) struct Handle {
    pidfd: OwnedFd,
    start: Option<u64>,
}
impl Handle {
    pub(crate) fn pidfd(&self) -> BorrowedFd<'_> {
        self.pidfd.as_fd()
    }
}
pub(crate) fn configure(cmd: &mut Command, spec: &Spec) -> io::Result<()> {
    pre_exec::install(cmd, &spec.namespaces, spec.cwd.as_deref(), rustix::process::getpid())
}
pub(crate) fn std_sets_cwd(spec: &Spec) -> bool {
    !spec.namespaces.iter().any(|n| n.kind() == crate::NamespaceKind::Mount)
}
pub(crate) fn track(pid: u32) -> io::Result<Handle> {
    let p = to_pid(pid)?;
    let pidfd = rustix::process::pidfd_open(p, PidfdFlags::empty())?;
    Ok(Handle { pidfd, start: procfs::read_stat(pid).map(|s| s.start) })
}
pub(crate) fn signal(handle: &Handle, _pid: u32, signal: Signal) -> io::Result<()> {
    Ok(rustix::process::pidfd_send_signal(&handle.pidfd, signal)?)
}
pub(crate) fn exited(handle: &Handle, _pid: u32) -> io::Result<bool> {
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    let status = rustix::process::waitid(WaitId::PidFd(handle.pidfd.as_fd()), options)?;
    Ok(status.is_some_and(|s| s.exited() || s.killed() || s.dumped()))
}
pub(crate) fn try_reap(handle: &Handle, _pid: u32) -> io::Result<Option<Status>> {
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG;
    let Some(status) = rustix::process::waitid(WaitId::PidFd(handle.pidfd.as_fd()), options)?
    else {
        return Ok(None);
    };
    if let Some(code) = status.exit_status() {
        return Ok(Some(Status::Code(code)));
    }
    if let Some(sig) = status.terminating_signal() {
        return Ok(Some(Status::Signal(sig)));
    }
    Err(io::Error::other(format!("waitid reported neither an exit nor a signal: {status:?}")))
}
pub(crate) fn wait_exited(handle: &Handle, _pid: u32, timeout: Duration) -> io::Result<bool> {
    let ts = Timespec {
        tv_sec: i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(timeout.subsec_nanos()),
    };
    let mut fds = [PollFd::new(&handle.pidfd, PollFlags::IN)];
    match rustix::event::poll(&mut fds, Some(&ts)) {
        Ok(n) => Ok(n > 0),
        Err(Errno::INTR) => Ok(false),
        Err(e) => Err(e.into()),
    }
}
pub(crate) fn state(_handle: &Handle, pid: u32) -> Option<char> {
    procfs::read_stat(pid).map(|s| s.state)
}
pub(crate) fn stopped(_handle: &Handle, pid: u32) -> Option<bool> {
    procfs::read_stat(pid).map(|s| s.stopped())
}
pub(crate) fn gone(handle: &Handle, pid: u32) -> bool {
    match (procfs::read_stat(pid), handle.start) {
        (None, _) => true,
        (Some(now), Some(start)) => now.start != start,
        (Some(_), None) => false,
    }
}
pub(crate) fn group_empty(pgid: u32) -> bool {
    let Ok(p) = to_pid(pgid) else { return true };
    match rustix::process::test_kill_process_group(p) {
        Err(Errno::SRCH) => true,
        _ => !procfs::group_has_live_members(pgid),
    }
}
pub(crate) fn to_pid(pid: u32) -> io::Result<Pid> {
    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("bad pid {pid}")))
}
