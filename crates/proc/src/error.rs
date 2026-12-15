use crate::exit::Exit;
use std::io;
use std::path::PathBuf;
use std::time::Duration;
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("cannot launch {name}: {source}")]
    Spawn { name: String, source: io::Error },
    #[error("cannot open {path} for the stderr of {name}: {source}")]
    Stderr { name: String, path: PathBuf, source: io::Error },
    #[error("{op} on {name} (pid {pid}): {source}")]
    Os { op: &'static str, name: String, pid: u32, source: io::Error },
    #[error("{name}: the launch got pid {pid}, the pid of the process it replaces")]
    PidReused { name: String, pid: u32 },
    #[error("{name} (pid {pid}) not reaped {waited:?} after SIGKILL")]
    NotReaped { name: String, pid: u32, waited: Duration },
    #[error("{name} (pid {pid}) still exists after it was killed and reaped")]
    Survived { name: String, pid: u32 },
    #[error("{name} (pid {pid}): process group still has live members {waited:?} after SIGKILL")]
    GroupSurvived { name: String, pid: u32, waited: Duration },
    #[error("{name} (pid {pid}) is not {expected} {waited:?} after the signal (state {state:?})")]
    NotVerified { name: String, pid: u32, expected: &'static str, state: char, waited: Duration },
    #[error("{name} (pid {pid}) has already exited: {exit}")]
    Exited { name: String, pid: u32, exit: Exit },
    #[error("the launcher is shut down; {name} was not launched")]
    ShutDown { name: String },
    #[error("the spawner thread is gone")]
    SpawnerGone,
    #[error("cannot install the shutdown signal handlers: {0}")]
    Signals(io::Error),
}
