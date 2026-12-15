use proc::{KillSwitch, Spec};
use std::fmt::Debug;
use std::io;
use std::path::{Path, PathBuf};
use types::FsProfile;
pub trait Storage: Send + Sync + Debug {
    fn data_dir(&self) -> io::Result<PathBuf>;
    fn prepare(&self, spec: Spec) -> Spec;
    fn launching(&self);
    fn launched(&self, kill: KillSwitch);
    fn killing(&self);
    fn ended(&self);
    fn snapshot(&self, to: &Path) -> io::Result<()>;
    fn wipe(&self) -> io::Result<()>;
    fn crash(&self) -> Option<&dyn Crash>;
    fn accepted(&self, hello: &wire::Hello);
    fn recovered(&self);
    fn control_answered(&self);
    fn end(&self) -> io::Result<()>;
}
pub trait Crash {
    fn power_loss(&self, planner: &mut dyn disk::model::CrashPlanner) -> Result<PowerLoss, String>;
    fn branch(
        &self,
        planners: &mut [&mut dyn disk::model::CrashPlanner],
        to: &[PathBuf],
    ) -> Result<Vec<PowerLoss>, String>;
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerLoss {
    pub sector: u32,
    pub fs: FsProfile,
    pub plan: disk::model::CrashPlan,
    pub choices: Option<disk::model::CrashChoices>,
    pub planning: disk::model::Planning,
    pub report: disk::model::CrashReport,
}
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFiles;
fn no_files() -> io::Error {
    io::Error::other("a client driver has no files")
}
impl Storage for NoFiles {
    fn data_dir(&self) -> io::Result<PathBuf> {
        Err(no_files())
    }
    fn prepare(&self, spec: Spec) -> Spec {
        spec
    }
    fn launching(&self) {}
    fn launched(&self, _: KillSwitch) {}
    fn killing(&self) {}
    fn ended(&self) {}
    fn snapshot(&self, _: &Path) -> io::Result<()> {
        Err(no_files())
    }
    fn wipe(&self) -> io::Result<()> {
        Err(no_files())
    }
    fn crash(&self) -> Option<&dyn Crash> {
        None
    }
    fn accepted(&self, _hello: &wire::Hello) {}
    fn recovered(&self) {}
    fn control_answered(&self) {}
    fn end(&self) -> io::Result<()> {
        Ok(())
    }
}
#[derive(Debug, Clone)]
pub struct Directory {
    path: PathBuf,
}
impl Directory {
    pub fn new(path: impl Into<PathBuf>) -> Directory {
        Directory { path: path.into() }
    }
}
impl Storage for Directory {
    fn data_dir(&self) -> io::Result<PathBuf> {
        std::fs::create_dir_all(&self.path)?;
        std::fs::canonicalize(&self.path)
    }
    fn prepare(&self, spec: Spec) -> Spec {
        spec
    }
    fn launching(&self) {}
    fn launched(&self, _: KillSwitch) {}
    fn killing(&self) {}
    fn ended(&self) {}
    fn snapshot(&self, to: &Path) -> io::Result<()> {
        std::fs::create_dir_all(&self.path)?;
        disk::serve::copy_tree(&self.path, to)
    }
    fn wipe(&self) -> io::Result<()> {
        if self.path.exists() {
            std::fs::remove_dir_all(&self.path)?;
        }
        std::fs::create_dir_all(&self.path)
    }
    fn crash(&self) -> Option<&dyn Crash> {
        None
    }
    fn accepted(&self, _hello: &wire::Hello) {}
    fn recovered(&self) {}
    fn control_answered(&self) {}
    fn end(&self) -> io::Result<()> {
        Ok(())
    }
}
#[cfg(target_os = "linux")]
pub use self::fuse::FuseDisk;
#[cfg(target_os = "linux")]
mod fuse {
    use super::{Crash, PowerLoss, Storage};
    use disk::fuse::Mounted;
    use disk::serve::{Disk, Kill};
    use proc::{KillSwitch, Killer, Namespace, NamespaceKind, Spec};
    use std::io;
    use std::os::fd::BorrowedFd;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use types::FsProfile;
    #[derive(Debug)]
    pub struct FuseDisk {
        disk: Arc<Disk>,
        mounted: Mutex<Mounted>,
        mountpoint: PathBuf,
        fs: FsProfile,
        sector: u32,
    }
    struct ByDisk(KillSwitch);
    impl Kill for ByDisk {
        fn kill(&self) -> io::Result<()> {
            self.0.kill(Killer::Disk).map_err(io::Error::other)
        }
    }
    impl FuseDisk {
        pub fn new(
            disk: Arc<Disk>,
            mountpoint: &Path,
            threads: usize,
            fs: FsProfile,
            sector: u32,
        ) -> io::Result<FuseDisk> {
            FuseDisk::new_in(disk, mountpoint, threads, fs, sector, None)
        }
        pub fn new_in(
            disk: Arc<Disk>,
            mountpoint: &Path,
            threads: usize,
            fs: FsProfile,
            sector: u32,
            user: Option<BorrowedFd<'_>>,
        ) -> io::Result<FuseDisk> {
            let fs = fs.usable().map_err(io::Error::other)?;
            let mounted = Mounted::new_in(disk.clone(), mountpoint, threads, user)?;
            let mountpoint = mounted.mount().mountpoint().to_path_buf();
            Ok(FuseDisk { disk, mounted: Mutex::new(mounted), mountpoint, fs, sector })
        }
        #[must_use]
        pub fn disk(&self) -> &Arc<Disk> {
            &self.disk
        }
        fn mounted(&self) -> MutexGuard<'_, Mounted> {
            self.mounted.lock().unwrap_or_else(PoisonError::into_inner)
        }
        fn ns(fd: BorrowedFd<'_>, kind: NamespaceKind) -> Option<Namespace> {
            fd.try_clone_to_owned().ok().map(|fd| Namespace::from_fd(kind, fd))
        }
    }
    impl Storage for FuseDisk {
        fn data_dir(&self) -> io::Result<PathBuf> {
            match self.mounted().try_mount() {
                Some(_) => Ok(self.mountpoint.clone()),
                None => Err(io::Error::other("the disk's mount has ended")),
            }
        }
        fn prepare(&self, spec: Spec) -> Spec {
            let mounted = self.mounted();
            let Some(m) = mounted.try_mount() else { return spec };
            let mut spec = spec;
            if let Some(ns) = Self::ns(m.mnt_ns(), NamespaceKind::Mount) {
                spec = spec.enter(ns);
            }
            if let Some(user) = m.user_ns().and_then(|u| Self::ns(u, NamespaceKind::User)) {
                spec = spec.enter(user);
            }
            spec
        }
        fn launching(&self) {
            self.disk().launching();
        }
        fn launched(&self, kill: KillSwitch) {
            self.disk().launch(Box::new(ByDisk(kill)));
        }
        fn killing(&self) {
            self.disk().killing();
        }
        fn ended(&self) {
            if let Err(e) = self.mounted().outlived() {
                self.disk().problem(e);
            }
            self.disk().killed();
        }
        fn snapshot(&self, to: &Path) -> io::Result<()> {
            self.disk().snapshot(to)
        }
        fn wipe(&self) -> io::Result<()> {
            self.disk().killed();
            self.disk().wipe().map_err(io::Error::other)
        }
        fn crash(&self) -> Option<&dyn Crash> {
            Some(self)
        }
        fn accepted(&self, hello: &wire::Hello) {
            self.disk().set_classes(disk::classes::FileClasses::new(&hello.file_classes));
        }
        fn recovered(&self) {
            self.disk().set_phase(types::NodePhase::Serving);
        }
        fn control_answered(&self) {
            self.disk().leave_phase(types::NodePhase::Maintaining, types::NodePhase::Serving);
        }
        fn end(&self) -> io::Result<()> {
            let mut errors = Vec::new();
            if let Err(e) = self.mounted().end() {
                errors.push(e.to_string());
            }
            if let Err(e) = self.disk().flush_journal() {
                errors.push(format!("journal: {e}"));
            }
            errors.extend(self.disk().problems());
            if errors.is_empty() { Ok(()) } else { Err(io::Error::other(errors.join("; "))) }
        }
    }
    impl Crash for FuseDisk {
        fn power_loss(
            &self,
            planner: &mut dyn disk::model::CrashPlanner,
        ) -> Result<PowerLoss, String> {
            self.disk().killed();
            let (p, report) = self.disk().power_loss_by(self.fs, self.sector, planner)?;
            Ok(PowerLoss {
                sector: self.sector,
                fs: self.fs,
                plan: p.plan,
                choices: p.choices,
                planning: p.planning,
                report,
            })
        }
        fn branch(
            &self,
            planners: &mut [&mut dyn disk::model::CrashPlanner],
            to: &[PathBuf],
        ) -> Result<Vec<PowerLoss>, String> {
            self.disk().killed();
            let made = self.disk().branch(self.fs, self.sector, planners, to)?;
            Ok(made
                .into_iter()
                .map(|(p, report)| PowerLoss {
                    sector: self.sector,
                    fs: self.fs,
                    plan: p.plan,
                    choices: p.choices,
                    planning: p.planning,
                    report,
                })
                .collect())
        }
    }
}
