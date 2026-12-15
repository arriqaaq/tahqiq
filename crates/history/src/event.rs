use crate::bytes::{Bytes, Payload};
use crate::observed::{Completion, Observed};
use random::Decision;
use serde::{Deserialize, Serialize};
use types::{
    FaultClass, FaultKey, FileClass, FsProfile, Incarnation, NodeId, Phase, ProcessId, ReadDamage,
    Rot, Scope, WorkerId,
};
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub index: u64,
    pub time_ns: u64,
    pub event: Event,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BinaryId(pub String);
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StreamName(pub String);
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FaultKind(pub String);
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DecisionValue {
    Draw(Decision),
    Data(Payload),
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FaultOp {
    pub kind: FaultKind,
    pub step: FaultStep,
    #[serde(default)]
    pub nodes: Vec<NodeId>,
    #[serde(default)]
    pub detail: Payload,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FaultStep {
    Invoke,
    Complete { invoke: u64 },
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KillCause {
    Timer,
    DiskOp,
    ReadyTimeout,
    Heal,
    Abandon,
    Maintain,
    Shutdown,
    Other(String),
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Event {
    Launch {
        node: NodeId,
        incarnation: Incarnation,
        binary: BinaryId,
    },
    Ready {
        node: NodeId,
        incarnation: Incarnation,
    },
    Refused {
        node: NodeId,
        incarnation: Incarnation,
        refusal: String,
    },
    Invoke {
        worker: WorkerId,
        process: ProcessId,
        node: Option<NodeId>,
        intent: Bytes,
        phase: Phase,
        #[serde(default)]
        scheduled_ns: Option<u64>,
    },
    Complete {
        invoke: u64,
        completion: Completion,
        observed: Observed,
    },
    Abandon {
        invoke: u64,
        deadline_ns: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        recorded: Vec<crate::observed::Mop>,
    },
    Late {
        invoke: u64,
        completion: Completion,
        observed: Observed,
    },
    FaultOp {
        op: FaultOp,
        scope: Scope,
    },
    Fault {
        node: NodeId,
        incarnation: Incarnation,
        key: FaultKey,
        action: Payload,
        #[serde(default)]
        failed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        class: Option<FaultClass>,
    },
    Kill {
        node: NodeId,
        incarnation: Incarnation,
        cause: KillCause,
        anchor: Option<FaultKey>,
    },
    Pause {
        node: NodeId,
        resumed: bool,
    },
    Partition {
        grudge: Payload,
        healed: bool,
    },
    Netem {
        node: NodeId,
        spec: Option<Payload>,
    },
    Clock {
        node: NodeId,
        offset_ns: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rate_ppb: Option<i64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        drifted: bool,
    },
    Exit {
        node: NodeId,
        incarnation: Incarnation,
        by_disk: bool,
        code: Option<i32>,
        signal: Option<i32>,
    },
    Restart {
        node: NodeId,
        incarnation: Incarnation,
        reason: String,
    },
    PowerLoss {
        node: NodeId,
        incarnation: Incarnation,
        seed: u64,
        sector: u64,
        fs: FsProfile,
        image: Payload,
    },
    Damage {
        node: NodeId,
        incarnation: Incarnation,
        id: u64,
        how: Rot,
        path: String,
        class: Option<FileClass>,
        offset: u64,
        len: u64,
        before: Bytes,
        after: Bytes,
        anchor: Option<FaultKey>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read: Option<ReadDamage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        intended: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        intact: Option<u32>,
    },
    DamageCleared {
        node: NodeId,
        incarnation: Incarnation,
        id: u64,
    },
    Wipe {
        node: NodeId,
        incarnation: Incarnation,
    },
    Replace {
        old: NodeId,
        new: NodeId,
    },
    Verify {
        node: NodeId,
        incarnation: Incarnation,
        outcome: Payload,
    },
    Note {
        node: Option<NodeId>,
        kind: String,
        detail: Payload,
    },
    Decision {
        stream: StreamName,
        value: DecisionValue,
    },
    Phase {
        phase: Phase,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[allow(missing_docs)]
pub enum EventKind {
    Launch,
    Ready,
    Refused,
    Invoke,
    Complete,
    Abandon,
    Late,
    FaultOp,
    Fault,
    Kill,
    Pause,
    Partition,
    Netem,
    Clock,
    Exit,
    Restart,
    PowerLoss,
    Damage,
    DamageCleared,
    Wipe,
    Replace,
    Verify,
    Note,
    Decision,
    Phase,
}
impl EventKind {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            EventKind::Launch => "launch",
            EventKind::Ready => "ready",
            EventKind::Refused => "refused",
            EventKind::Invoke => "invoke",
            EventKind::Complete => "complete",
            EventKind::Abandon => "abandon",
            EventKind::Late => "late",
            EventKind::FaultOp => "fault-op",
            EventKind::Fault => "fault",
            EventKind::Kill => "kill",
            EventKind::Pause => "pause",
            EventKind::Partition => "partition",
            EventKind::Netem => "netem",
            EventKind::Clock => "clock",
            EventKind::Exit => "exit",
            EventKind::Restart => "restart",
            EventKind::PowerLoss => "power-loss",
            EventKind::Damage => "damage",
            EventKind::DamageCleared => "damage-cleared",
            EventKind::Wipe => "wipe",
            EventKind::Replace => "replace",
            EventKind::Verify => "verify",
            EventKind::Note => "note",
            EventKind::Decision => "decision",
            EventKind::Phase => "phase",
        }
    }
}
fn legacy_fault_class(action: &Payload) -> Option<Option<FaultClass>> {
    use ciborium::Value;
    let field = |v: &Value, name: &str| -> Option<Value> {
        v.as_map()?.iter().find(|(k, _)| k.as_text() == Some(name)).map(|(_, v)| v.clone())
    };
    let inner = field(&action.0, "action")?;
    let variant = field(&inner, "action")?.as_text()?.to_string();
    let arg = field(&inner, "arg");
    let full =
        arg.as_ref().and_then(Value::as_text).is_some_and(|e| e == "no-space" || e == "quota");
    match variant.as_str() {
        "errno" | "writeback-error" if full => Some(Some(FaultClass::DiskFull)),
        "errno" | "writeback-error" | "journal-failure" | "short-write" | "evict" => {
            Some(Some(FaultClass::IoError))
        }
        "kill-before" | "kill-after" | "torn-write" => Some(Some(FaultClass::Kill)),
        "pass" | "delay" | "damage-after" | "corrupt" | "misdirect" | "lose" => Some(None),
        _ => None,
    }
}
impl Event {
    #[must_use]
    pub fn fault_classes(&self) -> Vec<FaultClass> {
        let Event::Fault { class, action, .. } = self else { return Vec::new() };
        if let Some(c) = class {
            return vec![*c];
        }
        match legacy_fault_class(action) {
            Some(read) => read.into_iter().collect(),
            None => vec![FaultClass::IoError, FaultClass::DiskFull],
        }
    }
    #[must_use]
    pub fn kind(&self) -> EventKind {
        match self {
            Event::Launch { .. } => EventKind::Launch,
            Event::Ready { .. } => EventKind::Ready,
            Event::Refused { .. } => EventKind::Refused,
            Event::Invoke { .. } => EventKind::Invoke,
            Event::Complete { .. } => EventKind::Complete,
            Event::Abandon { .. } => EventKind::Abandon,
            Event::Late { .. } => EventKind::Late,
            Event::FaultOp { .. } => EventKind::FaultOp,
            Event::Fault { .. } => EventKind::Fault,
            Event::Kill { .. } => EventKind::Kill,
            Event::Pause { .. } => EventKind::Pause,
            Event::Partition { .. } => EventKind::Partition,
            Event::Netem { .. } => EventKind::Netem,
            Event::Clock { .. } => EventKind::Clock,
            Event::Exit { .. } => EventKind::Exit,
            Event::Restart { .. } => EventKind::Restart,
            Event::PowerLoss { .. } => EventKind::PowerLoss,
            Event::Damage { .. } => EventKind::Damage,
            Event::DamageCleared { .. } => EventKind::DamageCleared,
            Event::Wipe { .. } => EventKind::Wipe,
            Event::Replace { .. } => EventKind::Replace,
            Event::Verify { .. } => EventKind::Verify,
            Event::Note { .. } => EventKind::Note,
            Event::Decision { .. } => EventKind::Decision,
            Event::Phase { .. } => EventKind::Phase,
        }
    }
    #[must_use]
    pub fn node(&self) -> Option<NodeId> {
        match self {
            Event::Launch { node, .. }
            | Event::Ready { node, .. }
            | Event::Refused { node, .. }
            | Event::Fault { node, .. }
            | Event::Kill { node, .. }
            | Event::Pause { node, .. }
            | Event::Netem { node, .. }
            | Event::Clock { node, .. }
            | Event::Exit { node, .. }
            | Event::Restart { node, .. }
            | Event::PowerLoss { node, .. }
            | Event::Damage { node, .. }
            | Event::DamageCleared { node, .. }
            | Event::Wipe { node, .. }
            | Event::Verify { node, .. } => Some(*node),
            Event::Replace { old, .. } => Some(*old),
            Event::Invoke { node, .. } | Event::Note { node, .. } => *node,
            Event::Complete { .. }
            | Event::Abandon { .. }
            | Event::Late { .. }
            | Event::FaultOp { .. }
            | Event::Partition { .. }
            | Event::Decision { .. }
            | Event::Phase { .. } => None,
        }
    }
    #[must_use]
    pub fn incarnation(&self) -> Option<(NodeId, Incarnation)> {
        match self {
            Event::Launch { node, incarnation, .. }
            | Event::Ready { node, incarnation }
            | Event::Refused { node, incarnation, .. }
            | Event::Fault { node, incarnation, .. }
            | Event::Kill { node, incarnation, .. }
            | Event::Exit { node, incarnation, .. }
            | Event::Restart { node, incarnation, .. }
            | Event::PowerLoss { node, incarnation, .. }
            | Event::Damage { node, incarnation, .. }
            | Event::DamageCleared { node, incarnation, .. }
            | Event::Wipe { node, incarnation }
            | Event::Verify { node, incarnation, .. } => Some((*node, *incarnation)),
            _ => None,
        }
    }
    #[must_use]
    pub fn invoke_index(&self) -> Option<u64> {
        match self {
            Event::Complete { invoke, .. }
            | Event::Abandon { invoke, .. }
            | Event::Late { invoke, .. } => Some(*invoke),
            Event::FaultOp { op: FaultOp { step: FaultStep::Complete { invoke }, .. }, .. } => {
                Some(*invoke)
            }
            _ => None,
        }
    }
}
