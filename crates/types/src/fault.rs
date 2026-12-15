use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scope {
    One,
    MinorityThird,
    Minority,
    Majority,
    All,
    Primaries,
}
impl Scope {
    #[must_use]
    pub fn size(self, n: usize) -> Option<usize> {
        let k = match self {
            Scope::One => n.min(1),
            Scope::MinorityThird => n.saturating_sub(1) / 3,
            Scope::Minority => n.saturating_sub(1) / 2,
            Scope::Majority => {
                if n == 0 {
                    0
                } else {
                    n / 2 + 1
                }
            }
            Scope::All => n,
            Scope::Primaries => return None,
        };
        Some(k)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    Setup,
    Drive,
    Anytime,
    Quiet,
    Heal,
    Final,
    Recovery,
    Settle,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NodePhase {
    Recovering,
    Serving,
    ShuttingDown,
    Maintaining,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[allow(missing_docs)]
pub enum FsOpKind {
    Lookup,
    Getattr,
    Setattr,
    Open,
    Create,
    Read,
    Write,
    Flush,
    Release,
    Fsync,
    Fdatasync,
    Truncate,
    Fallocate,
    Mkdir,
    Rmdir,
    Unlink,
    Rename,
    Link,
    Symlink,
    Readdir,
    Fsyncdir,
}
impl FsOpKind {
    #[must_use]
    pub fn is_namespace(self) -> bool {
        matches!(
            self,
            FsOpKind::Create
                | FsOpKind::Mkdir
                | FsOpKind::Rmdir
                | FsOpKind::Unlink
                | FsOpKind::Rename
                | FsOpKind::Link
                | FsOpKind::Symlink
        )
    }
    #[must_use]
    pub fn is_sync(self) -> bool {
        matches!(self, FsOpKind::Fsync | FsOpKind::Fdatasync | FsOpKind::Fsyncdir)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FileClass(pub String);
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FaultKey {
    pub op: FsOpKind,
    pub path: String,
    pub class: Option<FileClass>,
    pub nth: u64,
}
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum FsProfile {
    #[default]
    Ext4Ordered,
    Strict,
    Durable,
    Btrfs,
}
pub const BTRFS_DEFERRED: &str = "[disk] fs \"btrfs\": the btrfs profile is not yet verified \
     against real Btrfs; use \"ext4-ordered\" or \"strict\"";
impl FsProfile {
    pub fn usable(self) -> Result<FsProfile, &'static str> {
        match self {
            FsProfile::Btrfs => Err(BTRFS_DEFERRED),
            FsProfile::Ext4Ordered | FsProfile::Strict | FsProfile::Durable => Ok(self),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Rot {
    Bit,
    Byte,
    Junk,
    Zero,
    Revert,
    Unreadable,
    Misdirect,
    Lose,
    Vanish,
    Unopenable,
    Short,
    Long,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReadDamage {
    Sticky,
    Transient,
}
impl Rot {
    pub const ALL: [Rot; 6] =
        [Rot::Bit, Rot::Byte, Rot::Junk, Rot::Zero, Rot::Revert, Rot::Unreadable];
    pub const WRITES: [Rot; 2] = [Rot::Misdirect, Rot::Lose];
    pub const META: [Rot; 4] = [Rot::Vanish, Rot::Unopenable, Rot::Short, Rot::Long];
    #[must_use]
    pub fn on_meta(self) -> bool {
        matches!(self, Rot::Vanish | Rot::Unopenable | Rot::Short | Rot::Long)
    }
    #[must_use]
    pub fn on_write(self) -> bool {
        matches!(self, Rot::Misdirect | Rot::Lose)
    }
    #[must_use]
    pub fn damage(self) -> crate::contract::Damage {
        use crate::contract::Damage;
        match self {
            Rot::Bit | Rot::Byte => Damage::BitFlip,
            Rot::Junk | Rot::Zero => Damage::Torn,
            Rot::Revert | Rot::Lose => Damage::Stale,
            Rot::Unreadable => Damage::Unreadable,
            Rot::Misdirect => Damage::Misdirected,
            Rot::Vanish | Rot::Unopenable | Rot::Short | Rot::Long => Damage::Metadata,
        }
    }
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Rot::Bit => "bit",
            Rot::Byte => "byte",
            Rot::Junk => "junk",
            Rot::Zero => "zero",
            Rot::Revert => "revert",
            Rot::Unreadable => "unreadable",
            Rot::Misdirect => "misdirect",
            Rot::Lose => "lose",
            Rot::Vanish => "vanish",
            Rot::Unopenable => "unopenable",
            Rot::Short => "short",
            Rot::Long => "long",
        }
    }
}
