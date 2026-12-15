use crate::exit::Status;
use crate::spec::Spec;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, WaitOptions};
use std::io;
use std::process::Command;
use std::time::Duration;
#[derive(Debug)]
pub(crate) struct Handle;
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn configure(_cmd: &mut Command, _spec: &Spec) -> io::Result<()> {
    Ok(())
}
pub(crate) fn std_sets_cwd(_spec: &Spec) -> bool {
    true
}
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn track(_pid: u32) -> io::Result<Handle> {
    Ok(Handle)
}
pub(crate) fn signal(_handle: &Handle, pid: u32, signal: Signal) -> io::Result<()> {
    Ok(rustix::process::kill_process(to_pid(pid)?, signal)?)
}
pub(crate) fn exited(_handle: &Handle, pid: u32) -> io::Result<bool> {
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    let status = rustix::process::waitid(WaitId::Pid(to_pid(pid)?), options)?;
    Ok(status.is_some_and(|s| s.exited() || s.killed() || s.dumped()))
}
pub(crate) fn try_reap(_handle: &Handle, pid: u32) -> io::Result<Option<Status>> {
    let Some((_, status)) = rustix::process::waitpid(Some(to_pid(pid)?), WaitOptions::NOHANG)?
    else {
        return Ok(None);
    };
    if let Some(code) = status.exit_status() {
        return Ok(Some(Status::Code(code)));
    }
    if let Some(sig) = status.terminating_signal() {
        return Ok(Some(Status::Signal(sig)));
    }
    Ok(None)
}
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn wait_exited(_handle: &Handle, _pid: u32, timeout: Duration) -> io::Result<bool> {
    std::thread::sleep(timeout.min(Duration::from_millis(2)));
    Ok(false)
}
pub(crate) fn stopped(_handle: &Handle, _pid: u32) -> Option<bool> {
    None
}
pub(crate) fn state(_handle: &Handle, _pid: u32) -> Option<char> {
    None
}
pub(crate) fn gone(_handle: &Handle, pid: u32) -> bool {
    let Ok(p) = to_pid(pid) else { return true };
    matches!(rustix::process::test_kill_process(p), Err(Errno::SRCH))
}
pub(crate) fn group_empty(pgid: u32) -> bool {
    let Ok(p) = to_pid(pgid) else { return true };
    matches!(rustix::process::test_kill_process_group(p), Err(Errno::SRCH))
}
pub(crate) fn to_pid(pid: u32) -> io::Result<Pid> {
    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("bad pid {pid}")))
}
