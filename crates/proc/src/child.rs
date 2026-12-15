use crate::error::Error;
use crate::exit::{Exit, Killer};
use crate::launcher::Registry;
use crate::sys;
use rustix::io::Errno;
use rustix::process::Signal;
use std::io;
use std::process::{ChildStdin, ChildStdout};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
const REAP_TIMEOUT: Duration = Duration::from_secs(10);
const GROUP_TIMEOUT: Duration = Duration::from_secs(5);
const VERIFY_TIMEOUT: Duration = Duration::from_secs(5);
#[derive(Debug)]
pub(crate) struct Shared {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) pid: u32,
    handle: sys::Handle,
    registry: Arc<Registry>,
    inner: Mutex<Inner>,
}
#[derive(Debug, Default)]
struct Inner {
    marked: Option<Killer>,
    exit: Option<Exit>,
}
impl Shared {
    pub(crate) fn new(
        id: u64,
        name: String,
        pid: u32,
        handle: sys::Handle,
        registry: Arc<Registry>,
    ) -> Shared {
        Shared { id, name, pid, handle, registry, inner: Mutex::new(Inner::default()) }
    }
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn os(&self, op: &'static str, source: io::Error) -> Error {
        Error::Os { op, name: self.name.clone(), pid: self.pid, source }
    }
    fn reap_locked(&self, inner: &mut Inner) -> Result<Option<Exit>, Error> {
        if let Some(exit) = inner.exit {
            return Ok(Some(exit));
        }
        if !sys::exited(&self.handle, self.pid).map_err(|e| self.os("waitid", e))? {
            return Ok(None);
        }
        sys::signal_group(self.pid, Signal::KILL).map_err(|e| self.os("killpg", e))?;
        let Some(status) = sys::try_reap(&self.handle, self.pid).map_err(|e| self.os("wait", e))?
        else {
            return Ok(None);
        };
        let exit = Exit::attribute(status, inner.marked);
        inner.exit = Some(exit);
        self.registry.reaped(self.id, &self.name, self.pid);
        Ok(Some(exit))
    }
    pub(crate) fn try_wait(&self) -> Result<Option<Exit>, Error> {
        self.reap_locked(&mut self.lock())
    }
    pub(crate) fn send_kill(&self, killer: Killer) -> Result<Option<Exit>, Error> {
        let mut inner = self.lock();
        if let Some(exit) = self.reap_locked(&mut inner)? {
            return Ok(Some(exit));
        }
        inner.marked.get_or_insert(killer);
        match sys::signal(&self.handle, self.pid, Signal::KILL) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(Errno::SRCH.raw_os_error()) => {}
            Err(e) => return Err(self.os("kill", e)),
        }
        sys::signal_group(self.pid, Signal::KILL).map_err(|e| self.os("killpg", e))?;
        Ok(None)
    }
    pub(crate) fn wait_until(&self, deadline: Option<Instant>) -> Result<Option<Exit>, Error> {
        loop {
            if let Some(exit) = self.try_wait()? {
                return Ok(Some(exit));
            }
            let slice = match deadline {
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        return Ok(None);
                    }
                    (d - now).min(Duration::from_millis(100))
                }
                None => Duration::from_millis(100),
            };
            sys::wait_exited(&self.handle, self.pid, slice).map_err(|e| self.os("poll", e))?;
        }
    }
    pub(crate) fn finish_kill(&self) -> Result<Exit, Error> {
        let Some(exit) = self.wait_until(Some(Instant::now() + REAP_TIMEOUT))? else {
            return Err(Error::NotReaped {
                name: self.name.clone(),
                pid: self.pid,
                waited: REAP_TIMEOUT,
            });
        };
        if !sys::gone(&self.handle, self.pid) {
            return Err(Error::Survived { name: self.name.clone(), pid: self.pid });
        }
        let deadline = Instant::now() + GROUP_TIMEOUT;
        while !sys::group_empty(self.pid) {
            if Instant::now() >= deadline {
                return Err(Error::GroupSurvived {
                    name: self.name.clone(),
                    pid: self.pid,
                    waited: GROUP_TIMEOUT,
                });
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(exit)
    }
    pub(crate) fn kill(&self, killer: Killer) -> Result<Exit, Error> {
        self.send_kill(killer)?;
        self.finish_kill()
    }
    fn terminate(&self) -> Result<(), Error> {
        let mut inner = self.lock();
        if let Some(exit) = self.reap_locked(&mut inner)? {
            return Err(Error::Exited { name: self.name.clone(), pid: self.pid, exit });
        }
        sys::signal(&self.handle, self.pid, Signal::TERM).map_err(|e| self.os("terminate", e))?;
        sys::signal_group(self.pid, Signal::TERM).map_err(|e| self.os("terminate", e))
    }
    fn stop_or_continue(&self, signal: Signal, stopped: bool) -> Result<(), Error> {
        let op = if stopped { "pause" } else { "resume" };
        {
            let mut inner = self.lock();
            if let Some(exit) = self.reap_locked(&mut inner)? {
                return Err(Error::Exited { name: self.name.clone(), pid: self.pid, exit });
            }
            sys::signal(&self.handle, self.pid, signal).map_err(|e| self.os(op, e))?;
            sys::signal_group(self.pid, signal).map_err(|e| self.os(op, e))?;
        }
        let deadline = Instant::now() + VERIFY_TIMEOUT;
        loop {
            {
                let mut inner = self.lock();
                if let Some(exit) = self.reap_locked(&mut inner)? {
                    return Err(Error::Exited { name: self.name.clone(), pid: self.pid, exit });
                }
                match sys::stopped(&self.handle, self.pid) {
                    Some(s) if s == stopped => return Ok(()),
                    Some(_) => {}
                    None => return Ok(()),
                }
                if Instant::now() >= deadline {
                    return Err(Error::NotVerified {
                        name: self.name.clone(),
                        pid: self.pid,
                        expected: if stopped { "stopped" } else { "running" },
                        state: sys::state(&self.handle, self.pid).unwrap_or('?'),
                        waited: VERIFY_TIMEOUT,
                    });
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
#[derive(Debug)]
pub struct Child {
    shared: Arc<Shared>,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
}
impl Child {
    pub(crate) fn new(
        shared: Arc<Shared>,
        stdin: Option<ChildStdin>,
        stdout: Option<ChildStdout>,
    ) -> Child {
        Child { shared, stdin, stdout }
    }
    #[must_use]
    pub fn name(&self) -> &str {
        &self.shared.name
    }
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.shared.pid
    }
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.stdin.take()
    }
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.stdout.take()
    }
    #[must_use]
    pub fn kill_switch(&self) -> KillSwitch {
        KillSwitch { shared: Arc::clone(&self.shared) }
    }
    pub fn kill(&self) -> Result<Exit, Error> {
        self.shared.kill(Killer::Harness)
    }
    pub fn terminate(&self) -> Result<(), Error> {
        self.shared.terminate()
    }
    pub fn pause(&self) -> Result<(), Error> {
        self.shared.stop_or_continue(Signal::STOP, true)
    }
    pub fn resume(&self) -> Result<(), Error> {
        self.shared.stop_or_continue(Signal::CONT, false)
    }
    pub fn wait(&self) -> Result<Exit, Error> {
        loop {
            if let Some(exit) = self.shared.wait_until(None)? {
                return Ok(exit);
            }
        }
    }
    pub fn wait_timeout(&self, timeout: Duration) -> Result<Option<Exit>, Error> {
        self.shared.wait_until(Some(Instant::now() + timeout))
    }
    pub fn try_wait(&self) -> Result<Option<Exit>, Error> {
        self.shared.try_wait()
    }
    #[must_use]
    pub fn exit(&self) -> Option<Exit> {
        self.shared.lock().exit
    }
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn pidfd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.shared.handle.pidfd()
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        if self.exit().is_none() {
            let _ = self.shared.kill(Killer::Harness);
        }
    }
}
#[derive(Debug, Clone)]
pub struct KillSwitch {
    shared: Arc<Shared>,
}
impl KillSwitch {
    pub fn kill(&self, killer: Killer) -> Result<(), Error> {
        self.shared.send_kill(killer).map(|_| ())
    }
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.shared.pid
    }
    #[must_use]
    pub fn name(&self) -> &str {
        &self.shared.name
    }
}
