use serde::{Deserialize, Serialize};
pub(crate) const SIGKILL: i32 = 9;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Code(i32),
    Signal(i32),
}
impl core::fmt::Display for Status {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Status::Code(c) => write!(f, "exit code {c}"),
            Status::Signal(s) => match signal_name(*s) {
                Some(name) => write!(f, "signal {s} ({name})"),
                None => write!(f, "signal {s}"),
            },
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Killer {
    Harness,
    Disk,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Exit {
    pub status: Status,
    pub killed_by: Option<Killer>,
}
impl Exit {
    #[must_use]
    pub fn attribute(status: Status, marked: Option<Killer>) -> Exit {
        let killed_by = match status {
            Status::Signal(SIGKILL) => marked,
            _ => None,
        };
        Exit { status, killed_by }
    }
    #[must_use]
    pub fn by_itself(&self) -> bool {
        self.killed_by.is_none()
    }
    #[must_use]
    pub fn success(&self) -> bool {
        self.status == Status::Code(0)
    }
}
impl core::fmt::Display for Exit {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.killed_by {
            Some(Killer::Harness) => write!(f, "{}, killed by the harness", self.status),
            Some(Killer::Disk) => write!(f, "{}, killed by the disk", self.status),
            None => write!(f, "{}, by itself", self.status),
        }
    }
}
fn signal_name(signal: i32) -> Option<&'static str> {
    Some(match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        6 => "SIGABRT",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        _ => return None,
    })
}
