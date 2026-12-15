use serde::{Deserialize, Serialize};
use std::fmt;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
}
pub const CURRENT: Version = Version { major: 1, minor: 2 };
pub const METADATA_DAMAGE: u16 = 2;
impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("wire version mismatch: harness speaks {harness}, driver speaks {driver}")]
pub struct VersionMismatch {
    pub harness: Version,
    pub driver: Version,
}
pub fn negotiate(harness: Version, driver: Version) -> Result<Version, VersionMismatch> {
    if harness.major == driver.major {
        Ok(Version { major: harness.major, minor: harness.minor.min(driver.minor) })
    } else {
        Err(VersionMismatch { harness, driver })
    }
}
pub fn downgrade(contract: &mut types::Contract, version: Version) {
    if version.minor < METADATA_DAMAGE {
        contract.damage.retain(|(d, _)| *d != types::Damage::Metadata);
    }
}
