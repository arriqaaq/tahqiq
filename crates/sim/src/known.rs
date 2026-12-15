use crate::config::Config;
use history::{Bytes, Completion, Entry, Key};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use types::{Model, Survival, TxnId, Validity};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Step {
    Read { key: Key },
    Append { key: Key },
    Delete { key: Key },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub steps: Vec<Step>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Element {
    pub writer: TxnId,
    pub seq: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadList {
    pub key: Key,
    pub list: Option<Vec<Element>>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reads {
    pub reads: Vec<ReadList>,
    pub corrupt: Option<()>,
}
impl Reads {
    #[must_use]
    pub fn decode(completion: &Completion) -> Option<Reads> {
        if completion.value.0.is_empty() {
            return None;
        }
        ciborium::from_reader(&completion.value.0[..]).ok()
    }
    pub(crate) fn encode(&self) -> Bytes {
        Bytes(cbor(self))
    }
}
pub(crate) fn cbor<T: Serialize>(value: &T) -> Vec<u8> {
    let mut out = Vec::new();
    ciborium::into_writer(value, &mut out).expect("encoding into memory cannot fail");
    out
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[allow(missing_docs)]
pub enum Anomaly {
    G0,
    G1a,
    G1b,
    G1c,
    Internal,
    LostUpdate,
    IncompatibleOrder,
    GSingle,
    GNonadjacent,
    G2Item,
    G1cRealtime,
    GSingleRealtime,
    G2ItemRealtime,
}
impl Anomaly {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Anomaly::G0 => "G0",
            Anomaly::G1a => "G1a",
            Anomaly::G1b => "G1b",
            Anomaly::G1c => "G1c",
            Anomaly::Internal => "internal",
            Anomaly::LostUpdate => "lost-update",
            Anomaly::IncompatibleOrder => "incompatible-order",
            Anomaly::GSingle => "G-single",
            Anomaly::GNonadjacent => "G-nonadjacent",
            Anomaly::G2Item => "G2-item",
            Anomaly::G1cRealtime => "G1c-realtime",
            Anomaly::GSingleRealtime => "G-single-realtime",
            Anomaly::G2ItemRealtime => "G2-item-realtime",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[allow(missing_docs)]
pub enum SurvivalClass {
    LostWrite,
    Hole,
    TornTransaction,
    LostDependency,
    Resurrected,
    AbortedSurvived,
    Refused,
}
impl SurvivalClass {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            SurvivalClass::LostWrite => "lost-write",
            SurvivalClass::Hole => "hole",
            SurvivalClass::TornTransaction => "torn-transaction",
            SurvivalClass::LostDependency => "lost-dependency",
            SurvivalClass::Resurrected => "resurrected",
            SurvivalClass::AbortedSurvived => "aborted-survived",
            SurvivalClass::Refused => "refused",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Fate {
    pub txn: TxnId,
    pub invoked_ns: u64,
    pub acked_ns: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Window {
    pub incarnation: u32,
    pub lost: Vec<Fate>,
    pub survived: Vec<Fate>,
    pub torn: Vec<TxnId>,
    pub resurrected: Vec<TxnId>,
    pub aborted_survived: Vec<TxnId>,
    pub lost_reads: Vec<(TxnId, TxnId, bool)>,
    pub refused: bool,
}
impl Window {
    #[must_use]
    pub fn classes(&self, level: Survival, may_refuse_open: bool) -> Vec<SurvivalClass> {
        let mut out = Vec::new();
        if !self.torn.is_empty() {
            out.push(SurvivalClass::TornTransaction);
        }
        if !self.resurrected.is_empty() && level == Survival::Synced {
            out.push(SurvivalClass::Resurrected);
        }
        if !self.aborted_survived.is_empty() {
            out.push(SurvivalClass::AbortedSurvived);
        }
        let dependency = self
            .lost_reads
            .iter()
            .any(|&(_, _, read_only)| !read_only || level == Survival::Synced);
        if dependency {
            out.push(SurvivalClass::LostDependency);
        }
        if level == Survival::Synced && !self.lost.is_empty() {
            out.push(SurvivalClass::LostWrite);
        }
        if level == Survival::Prefix
            && self.lost.iter().any(|m| self.survived.iter().any(|t| m.acked_ns < t.invoked_ns))
        {
            out.push(SurvivalClass::Hole);
        }
        if self.refused && !may_refuse_open {
            out.push(SurvivalClass::Refused);
        }
        out.sort();
        out.dedup();
        out
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub model: Model,
    pub validity: Validity,
    pub by_model: BTreeMap<Model, Validity>,
    pub anomalies: Vec<Anomaly>,
    pub survival: Vec<SurvivalClass>,
    pub windows: Vec<Window>,
    pub info_took_effect: BTreeMap<TxnId, bool>,
}
pub const MODELS: [Model; 6] = [
    Model::ReadUncommitted,
    Model::ReadCommitted,
    Model::SnapshotIsolation,
    Model::StrongSnapshotIsolation,
    Model::Serializable,
    Model::StrictSerializable,
];
#[derive(Debug, Clone, PartialEq)]
pub struct Sim {
    pub config: Config,
    pub entries: Vec<Entry>,
    pub known: Known,
}
impl Sim {
    #[must_use]
    pub fn survival_under(&self, level: Survival, may_refuse_open: bool) -> Vec<SurvivalClass> {
        let mut out: Vec<SurvivalClass> =
            self.known.windows.iter().flat_map(|w| w.classes(level, may_refuse_open)).collect();
        out.sort();
        out.dedup();
        out
    }
}
