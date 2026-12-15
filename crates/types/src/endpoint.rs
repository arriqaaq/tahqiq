use crate::ids::{ClientId, NodeId};
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Endpoint {
    Node(NodeId),
    Client(ClientId),
}
impl Endpoint {
    #[must_use]
    pub fn id(self) -> u32 {
        match self {
            Endpoint::Node(n) => n.0,
            Endpoint::Client(c) => c.0,
        }
    }
    #[must_use]
    pub fn is_node(self) -> bool {
        matches!(self, Endpoint::Node(_))
    }
    #[must_use]
    pub fn node(self) -> Option<NodeId> {
        match self {
            Endpoint::Node(n) => Some(n),
            Endpoint::Client(_) => None,
        }
    }
}
impl From<NodeId> for Endpoint {
    fn from(n: NodeId) -> Endpoint {
        Endpoint::Node(n)
    }
}
impl From<ClientId> for Endpoint {
    fn from(c: ClientId) -> Endpoint {
        Endpoint::Client(c)
    }
}
impl core::fmt::Display for Endpoint {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Endpoint::Node(n) => write!(f, "node {n}"),
            Endpoint::Client(c) => write!(f, "client {c}"),
        }
    }
}
