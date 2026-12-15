#![allow(unsafe_code)]
use crate::namespace::{Namespace, NamespaceKind};
use rustix::io::Errno;
use rustix::process::{Pid, Signal};
use rustix::thread::LinkNameSpaceType;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
pub(crate) fn install(
    cmd: &mut Command,
    namespaces: &[Namespace],
    cwd: Option<&Path>,
    parent: Pid,
) -> io::Result<()> {
    let enter: Vec<(LinkNameSpaceType, Arc<OwnedFd>)> =
        namespaces.iter().map(|n| (link_type(n.kind()), n.shared_fd())).collect();
    let enters_mount = namespaces.iter().any(|n| n.kind() == NamespaceKind::Mount);
    let inherited =
        if enters_mount && cwd.is_none() { Some(std::env::current_dir()?) } else { None };
    let cwd = match cwd.or(inherited.as_deref()) {
        Some(dir) if enters_mount => Some(
            CString::new(dir.as_os_str().as_bytes())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?,
        ),
        _ => None,
    };
    let steps = move || -> io::Result<()> {
        for (kind, fd) in &enter {
            rustix::thread::move_into_link_name_space(fd.as_fd(), Some(*kind))?;
        }
        if let Some(dir) = &cwd {
            rustix::process::chdir(dir.as_c_str())?;
        }
        rustix::process::set_parent_process_death_signal(Some(Signal::KILL))?;
        if rustix::process::getppid() != Some(parent) {
            return Err(Errno::SRCH.into());
        }
        Ok(())
    };
    unsafe {
        cmd.pre_exec(steps);
    }
    Ok(())
}
fn link_type(kind: NamespaceKind) -> LinkNameSpaceType {
    match kind {
        NamespaceKind::User => LinkNameSpaceType::User,
        NamespaceKind::Mount => LinkNameSpaceType::Mount,
        NamespaceKind::Net => LinkNameSpaceType::Network,
    }
}
