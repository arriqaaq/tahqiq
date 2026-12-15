use serde::{Deserialize, Serialize};
macro_rules! id {
    ($(#[$doc:meta])* $name:ident ($inner:ty)) => {
        $(#[$doc])* #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash,
        Default, Serialize, Deserialize,)] #[serde(transparent)] pub struct $name (pub
        $inner); impl From <$inner > for $name { fn from(v : $inner) -> Self { Self(v) }
        } impl core::fmt::Display for $name { fn fmt(& self, f : & mut
        core::fmt::Formatter <'_ >) -> core::fmt::Result { write!(f, "{}", self.0) } }
    };
}
id!(NodeId(u32));
id!(WorkerId(u32));
id!(ProcessId(u64));
id!(Incarnation(u32));
id!(TxnId(u64));
id!(SessionId(u32));
id!(ClientId(u32));
impl ProcessId {
    #[must_use]
    pub fn worker(self, workers: u32) -> WorkerId {
        WorkerId(u32::try_from(self.0 % u64::from(workers.max(1))).unwrap_or(0))
    }
    #[must_use]
    pub fn renumbered(self, workers: u32) -> ProcessId {
        ProcessId(self.0 + u64::from(workers))
    }
}
