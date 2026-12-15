use std::path::Path;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Privileges {
    pub cap_sys_admin: bool,
    pub user_namespaces: UserNamespaces,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserNamespaces {
    Allowed,
    Disabled(String),
}
impl Privileges {
    #[must_use]
    pub fn detect() -> Privileges {
        let sysctl = |p: &str| -> Option<i64> {
            std::fs::read_to_string(Path::new("/proc/sys").join(p)).ok()?.trim().parse().ok()
        };
        let user_namespaces = if sysctl("kernel/unprivileged_userns_clone") == Some(0) {
            UserNamespaces::Disabled(
                "kernel.unprivileged_userns_clone is 0 (sysctl -w kernel.unprivileged_userns_clone=1)"
                    .into(),
            )
        } else if sysctl("user/max_user_namespaces") == Some(0) {
            UserNamespaces::Disabled(
                "user.max_user_namespaces is 0 (sysctl -w user.max_user_namespaces=15000)".into(),
            )
        } else if sysctl("kernel/apparmor_restrict_unprivileged_userns") == Some(1) {
            UserNamespaces::Disabled(
                "kernel.apparmor_restrict_unprivileged_userns is 1 (sysctl -w \
                 kernel.apparmor_restrict_unprivileged_userns=0, or an AppArmor profile for the \
                 harness)"
                    .into(),
            )
        } else {
            UserNamespaces::Allowed
        };
        let cap_sys_admin = rustix::thread::capabilities(None)
            .is_ok_and(|c| c.effective.contains(rustix::thread::CapabilitySet::SYS_ADMIN));
        Privileges { cap_sys_admin, user_namespaces }
    }
    #[must_use]
    pub fn describe(&self) -> String {
        match (&self.user_namespaces, self.cap_sys_admin) {
            (UserNamespaces::Allowed, _) => {
                "disks and networks in an unprivileged user namespace".into()
            }
            (UserNamespaces::Disabled(_), true) => {
                "disks and networks with CAP_SYS_ADMIN (user namespaces are disabled)".into()
            }
            (UserNamespaces::Disabled(why), false) => {
                format!(
                    "no disk or network faults: user namespaces are disabled ({why}) and the \
                 harness lacks CAP_SYS_ADMIN"
                )
            }
        }
    }
    #[must_use]
    pub fn sufficient(&self) -> bool {
        self.cap_sys_admin || self.user_namespaces == UserNamespaces::Allowed
    }
}
