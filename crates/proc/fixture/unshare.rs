#![allow(unsafe_code)]
use rustix::mount::MountFlags;
use rustix::thread::UnshareFlags;
use std::io::{BufRead, Write};
use std::path::Path;
pub(crate) fn hold(dir: &Path) {
    let uid = rustix::process::getuid().as_raw();
    let gid = rustix::process::getgid().as_raw();
    let flags = UnshareFlags::NEWUSER | UnshareFlags::NEWNS | UnshareFlags::NEWNET;
    unsafe { rustix::thread::unshare_unsafe(flags) }.expect("unshare");
    std::fs::write("/proc/self/setgroups", "deny").expect("setgroups");
    std::fs::write("/proc/self/uid_map", format!("0 {uid} 1")).expect("uid_map");
    std::fs::write("/proc/self/gid_map", format!("0 {gid} 1")).expect("gid_map");
    rustix::mount::mount("tmpfs", dir, "tmpfs", MountFlags::empty(), None).expect("mount tmpfs");
    std::fs::write(dir.join("marker"), "here").expect("marker");
    println!("ready");
    let _ = std::io::stdout().flush();
    for line in std::io::stdin().lock().lines() {
        if line.is_err() {
            break;
        }
    }
}
