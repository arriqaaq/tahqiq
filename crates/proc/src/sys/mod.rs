#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::*;
#[cfg(not(target_os = "linux"))]
mod other;
#[cfg(not(target_os = "linux"))]
pub(crate) use other::*;
pub(crate) fn signal_group(pgid: u32, signal: rustix::process::Signal) -> std::io::Result<()> {
    match rustix::process::kill_process_group(to_pid(pgid)?, signal) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
        #[cfg(not(target_os = "linux"))]
        Err(rustix::io::Errno::PERM) => Ok(()),
        Err(e) => Err(e.into()),
    }
}
