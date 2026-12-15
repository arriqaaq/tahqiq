use serde::{Deserialize, Serialize};
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Validity {
    #[default]
    Valid,
    Unknown,
    Invalid,
}
impl Validity {
    #[must_use]
    pub fn merge(self, other: Validity) -> Validity {
        self.max(other)
    }
    pub fn merge_all(all: impl IntoIterator<Item = Validity>) -> Validity {
        all.into_iter().fold(Validity::Valid, Validity::merge)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClassFamily {
    Cycle,
    Direct,
    Survival,
    Value,
    Lifecycle,
    Linearizability,
    Harness,
}
impl ClassFamily {
    #[must_use]
    pub fn fixed(class: &str) -> Option<ClassFamily> {
        match class {
            REFUSED => Some(ClassFamily::Lifecycle),
            GARBAGE | CORRUPT_VALUE | SERVED_CORRUPT => Some(ClassFamily::Value),
            _ => None,
        }
    }
    #[must_use]
    pub fn of(class: &str, family: ClassFamily) -> ClassFamily {
        ClassFamily::fixed(class).unwrap_or(family)
    }
}
pub const REFUSED: &str = "refused";
pub const GARBAGE: &str = "garbage";
pub const CORRUPT_VALUE: &str = "corrupt-value";
pub const SERVED_CORRUPT: &str = "served-corrupt";
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(from = "RawFingerprint")]
pub struct Fingerprint {
    pub source: String,
    pub clause: String,
    pub class: String,
    pub family: ClassFamily,
}
#[derive(Deserialize)]
struct RawFingerprint {
    source: String,
    clause: String,
    class: String,
    family: ClassFamily,
}
impl From<RawFingerprint> for Fingerprint {
    fn from(r: RawFingerprint) -> Fingerprint {
        Fingerprint::new(r.source, r.clause, r.class, r.family)
    }
}
impl Fingerprint {
    pub fn new(
        source: impl Into<String>,
        clause: impl Into<String>,
        class: impl Into<String>,
        family: ClassFamily,
    ) -> Self {
        let class = class.into();
        let family = ClassFamily::of(&class, family);
        Fingerprint { source: source.into(), clause: clause.into(), class, family }
    }
    #[must_use]
    pub fn same_failure(&self, other: &Fingerprint) -> bool {
        self.source == other.source
            && self.clause == other.clause
            && ClassFamily::of(&self.class, self.family)
                == ClassFamily::of(&other.class, other.family)
    }
    #[must_use]
    pub fn unjudged(&self) -> bool {
        self.family == ClassFamily::Harness && self.class != NO_DEPENDENCIES
    }
}
pub const NO_DEPENDENCIES: &str = "no-dependencies";
impl core::fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}/{}/{}", self.source, self.clause, self.class)
    }
}
