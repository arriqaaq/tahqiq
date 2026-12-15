use crate::{CONFLICT, CORRUPT, IN_DOUBT, IO, UNREADABLE, WRITE_FAILED, defects};
use driver::Refusals;
use driver::wire::{Capabilities, Certainty, ControlKind, FileClassSpec, Hello, OpKind, Value};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use types::{
    Contract, Damage, FaultClass, FileClass, Model, Response, Scope, Survival, SurvivalClause,
    TimestampOrder,
};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncMode {
    Always,
    EveryN,
    Never,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Isolation {
    Snapshot,
    Serializable,
    ReadCommitted,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Records {
    Plain,
    Located,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub sync: SyncMode,
    pub sync_every: u32,
    pub isolation: Isolation,
    pub records: Records,
    pub checkpoint_every: u64,
    pub stall_ms: u64,
}
impl Default for Options {
    fn default() -> Options {
        Options {
            sync: SyncMode::Always,
            sync_every: 8,
            isolation: Isolation::Snapshot,
            records: Records::Plain,
            checkpoint_every: 0,
            stall_ms: 60_000,
        }
    }
}
pub const PROGRESS: Duration = Duration::from_secs(30);
pub const MODE: &str = "rw";
impl Options {
    pub fn from_engine(engine: &Value) -> Result<Options, String> {
        let o: Options = if engine.is_null() {
            Options::default()
        } else {
            engine.deserialized().map_err(|e| format!("toykv options: {e}"))?
        };
        if o.sync_every == 0 {
            return Err("toykv options: sync_every must be at least 1".into());
        }
        Ok(o)
    }
    #[must_use]
    pub fn located(&self) -> bool {
        self.records == Records::Located
    }
    #[must_use]
    pub fn contract(&self) -> Contract {
        let model = match self.isolation {
            Isolation::Snapshot => Model::StrongSnapshotIsolation,
            Isolation::Serializable => Model::StrictSerializable,
            Isolation::ReadCommitted => Model::ReadCommitted,
        };
        let always = self.sync == SyncMode::Always;
        let clause = |fault, level, may_refuse_open| SurvivalClause {
            fault,
            scope: Scope::One,
            level,
            may_refuse_open,
        };
        let unsynced = |fault| {
            if always {
                clause(fault, Survival::Synced, false)
            } else {
                clause(fault, Survival::Prefix, self.located())
            }
        };
        let power = unsynced(FaultClass::PowerLoss);
        let detect = |yes: bool| {
            if yes { Response::Detect } else { Response::Undefined }
        };
        Contract {
            consistency: vec![("autocommit".into(), model), (MODE.into(), model)],
            survival: vec![
                clause(FaultClass::Kill, Survival::Synced, false),
                power,
                unsynced(FaultClass::IoError),
                clause(FaultClass::DiskFull, Survival::Synced, false),
            ],
            damage: vec![
                (Damage::BitFlip, detect(always)),
                (Damage::Torn, detect(always)),
                (Damage::Misdirected, detect(self.located())),
                (Damage::Stale, detect(self.located() && always)),
                (Damage::Unreadable, Response::Detect),
                (Damage::Metadata, detect(always)),
            ],
            timestamps: TimestampOrder::Strict,
            progress: Some(PROGRESS),
        }
    }
    #[must_use]
    pub fn hello(&self) -> Hello {
        let data = [
            OpKind::Get,
            OpKind::GetMany,
            OpKind::Put,
            OpKind::Insert,
            OpKind::Cas,
            OpKind::Delete,
            OpKind::DeleteRange,
            OpKind::Scan,
            OpKind::Count,
            OpKind::Timestamp,
        ];
        let txn = [
            OpKind::Begin,
            OpKind::Commit,
            OpKind::Abort,
            OpKind::Savepoint,
            OpKind::RollbackTo,
            OpKind::Release,
            OpKind::Publish,
            OpKind::AwaitAck,
        ];
        let class = |class: &str, glob: &str| FileClassSpec {
            class: FileClass(class.into()),
            glob: glob.into(),
        };
        Hello {
            product: "toykv".into(),
            version: crate::VERSION.into(),
            capabilities: Capabilities {
                ops: data.into_iter().chain(txn).collect(),
                autocommit: data.into_iter().collect(),
                modes: [MODE.to_string()].into_iter().collect(),
                controls: [ControlKind::Verify, ControlKind::Maintain, ControlKind::Status]
                    .into_iter()
                    .collect(),
            },
            contract: self.contract(),
            options: Value::serialized(self).unwrap_or(Value::Null),
            refusals: refusals().specs(),
            file_classes: vec![
                class("wal", "store/wal"),
                class("snapshot", "store/snapshot"),
                class("mark", "store/mark"),
                class("checkpoint", "store/*.tmp"),
                class("staging", "staging/**"),
            ],
            maintenance: vec!["checkpoint".into()],
            option_ranges: option_ranges(),
            can_abandon: true,
            log_patterns: vec!["^toykv: corrupt".into(), "^toykv: truncated".into()],
            buggify: defects::ALL.iter().map(|d| (*d).to_string()).collect(),
            ..Hello::default()
        }
    }
}
#[must_use]
pub fn refusals() -> Refusals {
    Refusals::new()
        .definite(CONFLICT)
        .definite(WRITE_FAILED)
        .restarting(IN_DOUBT, Certainty::Indefinite)
        .definite(CORRUPT)
        .definite(UNREADABLE)
        .definite(IO)
}
fn option_ranges() -> Value {
    let text = |s: &str| Value::Text(s.into());
    let ints = |xs: &[u64]| Value::Array(xs.iter().map(|x| Value::Integer((*x).into())).collect());
    let pick = |v: Value| Value::Map(vec![(text("pick"), v)]);
    let texts = |xs: &[&str]| Value::Array(xs.iter().map(|x| text(x)).collect());
    Value::Map(vec![
        (text("sync"), pick(texts(&["always", "every-n", "never"]))),
        (
            text("sync_every"),
            Value::Map(vec![(text("range"), ints(&[1, 64])), (text("favour"), text("edges"))]),
        ),
        (text("isolation"), pick(texts(&["snapshot", "serializable", "read-committed"]))),
        (text("records"), pick(texts(&["plain", "located"]))),
        (text("checkpoint_every"), pick(ints(&[0, 1, 16, 256]))),
    ])
}
