use crate::observed::{Key, VersionRef};
use serde::{Deserialize, Serialize};
use types::{Incarnation, NodeId, ProcessId};
pub const FORMAT: u32 = 1;
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct OpRef(pub u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Label {
    Ww,
    Wr,
    Rw,
    Wwp,
    Wrp,
    Rwp,
    Process,
    Realtime,
}
impl Label {
    pub const ALL: [Label; 8] = [
        Label::Ww,
        Label::Wr,
        Label::Rw,
        Label::Wwp,
        Label::Wrp,
        Label::Rwp,
        Label::Process,
        Label::Realtime,
    ];
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Label::Ww => "ww",
            Label::Wr => "wr",
            Label::Rw => "rw",
            Label::Wwp => "wwp",
            Label::Wrp => "wrp",
            Label::Rwp => "rwp",
            Label::Process => "process",
            Label::Realtime => "realtime",
        }
    }
    #[must_use]
    pub fn is_anti(self) -> bool {
        matches!(self, Label::Rw | Label::Rwp)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CycleBase {
    G0,
    G1c,
    #[serde(rename = "G-single")]
    GSingle,
    #[serde(rename = "G-nonadjacent")]
    GNonadjacent,
    G2,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OrderKind {
    None,
    Process,
    Realtime,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CycleClass {
    pub base: CycleBase,
    pub item: bool,
    pub order: OrderKind,
}
impl CycleClass {
    #[must_use]
    pub fn name(&self) -> String {
        let base = match self.base {
            CycleBase::G0 => "G0",
            CycleBase::G1c => "G1c",
            CycleBase::GSingle => "G-single",
            CycleBase::GNonadjacent => "G-nonadjacent",
            CycleBase::G2 => "G2",
        };
        let item = if self.item && !matches!(self.base, CycleBase::G0 | CycleBase::G1c) {
            "-item"
        } else {
            ""
        };
        let order = match self.order {
            OrderKind::None => "",
            OrderKind::Process => "-process",
            OrderKind::Realtime => "-realtime",
        };
        format!("{base}{item}{order}")
    }
}
impl core::fmt::Display for CycleClass {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.name())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OrderBasis {
    Predecessor,
    Chain { via: Vec<VersionRef> },
    Root,
    Listed { by: OpRef, mop: u32 },
    Unlisted { by: OpRef, mop: u32 },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Return {
    Completion { index: u64 },
    Observed { index: u64, by: OpRef, version: VersionRef },
    Reap { index: u64, node: NodeId, incarnation: Incarnation },
}
impl Return {
    #[must_use]
    pub fn index(&self) -> u64 {
        match self {
            Return::Completion { index }
            | Return::Observed { index, .. }
            | Return::Reap { index, .. } => *index,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Evidence {
    Ww {
        key: Key,
        before: VersionRef,
        after: VersionRef,
        from_mop: u32,
        to_mop: u32,
        basis: OrderBasis,
    },
    Wr {
        key: Key,
        version: VersionRef,
        write_mop: u32,
        read_mop: u32,
    },
    Rw {
        key: Key,
        read: Option<VersionRef>,
        after: VersionRef,
        read_mop: u32,
        write_mop: u32,
        basis: OrderBasis,
    },
    WwDeleted {
        key: Key,
        before: VersionRef,
        from_mop: u32,
        seen_mop: u32,
        delete_mop: u32,
    },
    RwDeleted {
        key: Key,
        read: VersionRef,
        read_mop: u32,
        seen_mop: u32,
        delete_mop: u32,
    },
    Predicate {
        scan_mop: u32,
        item: Box<Evidence>,
    },
    Process {
        process: ProcessId,
    },
    Realtime {
        returned: Return,
        invoked: u64,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CycleEdge {
    pub from: OpRef,
    pub to: OpRef,
    pub label: Label,
    pub evidence: Evidence,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub open: u64,
    pub recovery: u64,
    pub close: u64,
    pub synced: bool,
    #[serde(default)]
    pub prefix: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Attestation {
    Observed { by: OpRef, version: VersionRef },
    Acknowledged,
    Deleted { by: OpRef, version: VersionRef },
    DeletedRead { by: OpRef, version: VersionRef },
    ReadBy { by: OpRef },
    ReadOnly { of: Vec<OpRef> },
    Prefix { after: OpRef },
    Then { era: u32, before: Box<Attestation>, after: Box<Attestation> },
    Chosen,
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ViewCut {
    pub era: u32,
    pub windows: Vec<Window>,
    pub present: Vec<(OpRef, Attestation)>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CycleCertificate {
    pub view: ViewCut,
    pub class: CycleClass,
    pub edges: Vec<CycleEdge>,
    pub keys: Vec<Key>,
    pub dirty_keys: Vec<Key>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DirectKind {
    G1a,
    G1b,
    Internal,
    Garbage,
    LostUpdate,
    DirtyUpdate,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectCertificate {
    pub kind: DirectKind,
    pub key: Key,
    pub op: OpRef,
    pub mop: u32,
    pub version: Option<VersionRef>,
    pub expected: Option<VersionRef>,
    pub got: Option<VersionRef>,
    pub other: Option<OpRef>,
    pub other_mop: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<ViewCut>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Finding {
    Cycle(CycleCertificate),
    Direct(DirectCertificate),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Certificate {
    pub format: u32,
    pub embedded: bool,
    pub finding: Finding,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InfoChoice {
    Committed { returned: Option<Return> },
    Aborted,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReplayScope {
    #[serde(default)]
    pub scans: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OrderRequirements {
    #[serde(default)]
    pub process: bool,
    #[serde(default)]
    pub realtime: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnapStep {
    Begin(OpRef),
    Commit(OpRef),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Schedule {
    Serial { order: Vec<OpRef> },
    Snapshot { steps: Vec<SnapStep> },
    Dependency { order: Vec<OpRef>, reads_from_earlier: bool },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewWitness {
    pub view: ViewCut,
    pub info: Vec<(OpRef, InfoChoice)>,
    pub require: OrderRequirements,
    pub schedule: Schedule,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConformanceWitness {
    pub format: u32,
    pub embedded: bool,
    #[serde(default)]
    pub scope: ReplayScope,
    pub views: Vec<ViewWitness>,
}
