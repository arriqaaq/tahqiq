use crate::{Bytes, Capabilities, Certainty, Op, Outcome, Value, Version};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use types::{Contract, FileClass, NodeId, SessionId};
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Down {
    Init(Init),
    Call { id: u64, session: SessionId, op: Op },
    Control { id: u64, action: Control },
    Abandon { session: SessionId },
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Init {
    pub wire: Version,
    pub role: Role,
    pub node: Option<NodeId>,
    pub data_dir: Option<PathBuf>,
    pub endpoints: Vec<Endpoint>,
    pub sessions: u32,
    pub engine: Value,
    pub buggify: BTreeMap<String, f64>,
    pub seed: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Embedded,
    Client,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Endpoint {
    pub node: NodeId,
    pub addr: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Control {
    Open,
    Verify { page: u32, after: Option<Bytes> },
    Shutdown,
    Maintain { name: String },
    Status,
    Setup,
    Join { node: NodeId },
    Leave { node: NodeId },
    Endpoints { endpoints: Vec<Endpoint> },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[allow(missing_docs)]
pub enum ControlKind {
    Open,
    Verify,
    Shutdown,
    Maintain,
    Status,
    Setup,
    Join,
    Leave,
    Endpoints,
}
impl ControlKind {
    pub const ALL: [ControlKind; 9] = [
        ControlKind::Open,
        ControlKind::Verify,
        ControlKind::Shutdown,
        ControlKind::Maintain,
        ControlKind::Status,
        ControlKind::Setup,
        ControlKind::Join,
        ControlKind::Leave,
        ControlKind::Endpoints,
    ];
    #[must_use]
    pub fn always_served(self) -> bool {
        matches!(self, ControlKind::Open | ControlKind::Shutdown)
    }
}
impl Control {
    #[must_use]
    pub fn kind(&self) -> ControlKind {
        match self {
            Control::Open => ControlKind::Open,
            Control::Verify { .. } => ControlKind::Verify,
            Control::Shutdown => ControlKind::Shutdown,
            Control::Maintain { .. } => ControlKind::Maintain,
            Control::Status => ControlKind::Status,
            Control::Setup => ControlKind::Setup,
            Control::Join { .. } => ControlKind::Join,
            Control::Leave { .. } => ControlKind::Leave,
            Control::Endpoints { .. } => ControlKind::Endpoints,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Up {
    Hello(Box<Hello>),
    Ready,
    Refused { name: String, detail: String },
    Failed { msg: String },
    Reply { id: u64, outcome: Outcome },
    Restart { reason: String },
    Note { kind: String, detail: Value },
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub wire: Version,
    pub pid: u32,
    pub product: String,
    pub version: String,
    pub capabilities: Capabilities,
    pub contract: Contract,
    pub options: Value,
    pub refusals: Vec<RefusalSpec>,
    pub file_classes: Vec<FileClassSpec>,
    pub maintenance: Vec<String>,
    pub option_ranges: Value,
    pub can_abandon: bool,
    pub retries: Retries,
    pub log_patterns: Vec<String>,
    #[serde(default)]
    pub buggify: Vec<String>,
}
impl Default for Hello {
    fn default() -> Hello {
        Hello {
            wire: crate::CURRENT,
            pid: 0,
            product: String::new(),
            version: String::new(),
            capabilities: Capabilities::default(),
            contract: Contract::default(),
            options: Value::Null,
            refusals: Vec::new(),
            file_classes: Vec::new(),
            maintenance: Vec::new(),
            option_ranges: Value::Null,
            can_abandon: false,
            retries: Retries::None,
            log_patterns: Vec::new(),
            buggify: Vec::new(),
        }
    }
}
impl Hello {
    #[must_use]
    pub fn refusal(&self, name: &str) -> Option<&RefusalSpec> {
        self.refusals.iter().find(|r| r.name == name)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RefusalSpec {
    pub name: String,
    pub certainty: Certainty,
    pub restart: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FileClassSpec {
    pub class: FileClass,
    pub glob: String,
}
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Retries {
    #[default]
    None,
    Reads,
    Writes,
}
