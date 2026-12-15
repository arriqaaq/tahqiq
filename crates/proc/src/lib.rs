mod child;
mod error;
mod exit;
mod launcher;
#[cfg(target_os = "linux")]
mod namespace;
#[cfg(target_os = "linux")]
mod privileges;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod procfs;
mod spec;
mod sys;
pub use child::{Child, KillSwitch};
pub use error::Error;
pub use exit::{Exit, Killer, Status};
pub use launcher::{HookOutcome, Killed, Launcher, ShutdownGuard, ShutdownReport};
#[cfg(target_os = "linux")]
pub use namespace::{Namespace, NamespaceKind};
#[cfg(target_os = "linux")]
pub use privileges::{Privileges, UserNamespaces};
pub use spec::Spec;
