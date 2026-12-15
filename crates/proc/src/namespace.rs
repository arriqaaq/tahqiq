use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::sync::Arc;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NamespaceKind {
    User,
    Mount,
    Net,
}
impl NamespaceKind {
    #[must_use]
    pub fn proc_name(self) -> &'static str {
        match self {
            NamespaceKind::User => "user",
            NamespaceKind::Mount => "mnt",
            NamespaceKind::Net => "net",
        }
    }
}
#[derive(Debug, Clone)]
pub struct Namespace {
    kind: NamespaceKind,
    fd: Arc<OwnedFd>,
}
impl Namespace {
    #[must_use]
    pub fn from_fd(kind: NamespaceKind, fd: OwnedFd) -> Namespace {
        Namespace { kind, fd: Arc::new(fd) }
    }
    pub fn open(kind: NamespaceKind, path: impl AsRef<Path>) -> io::Result<Namespace> {
        let file = File::open(path)?;
        Ok(Namespace::from_fd(kind, OwnedFd::from(file)))
    }
    pub fn of_process(pid: u32, kind: NamespaceKind) -> io::Result<Namespace> {
        Namespace::open(kind, format!("/proc/{pid}/ns/{}", kind.proc_name()))
    }
    #[must_use]
    pub fn kind(&self) -> NamespaceKind {
        self.kind
    }
    #[must_use]
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
    pub(crate) fn shared_fd(&self) -> Arc<OwnedFd> {
        Arc::clone(&self.fd)
    }
}
