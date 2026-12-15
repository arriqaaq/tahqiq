mod config;
mod exec;
mod generator;
use crate::keys::KeySpace;
use crate::register::Reads;
use crate::value::{self, Corrupt, Expect, Header, WorkloadCode};
use crate::workload::{Analysis, ConfigError, Execution, Workload, WorkloadState};
pub use config::{Config, Profile, Settings, Weights};
use generators::{BoxGen, GenExt, clients};
use history::Key;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;
use types::TxnId;
use wire::{Capabilities, OpKind};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Step {
    Get { key: u64 },
    GetMany { keys: Vec<u64> },
    GetLocked { key: u64 },
    Put { key: u64, pad: u32 },
    Insert { key: u64, pad: u32 },
    Cas { key: u64, pad: u32 },
    Delete { key: u64 },
    DeleteRange { lo: u64, hi: u64 },
    Scan { lo: u64, hi: u64, limit: Option<u32>, reverse: bool },
    Count { lo: u64, hi: u64 },
    Savepoint,
    RollbackTo,
    Release,
}
impl Step {
    #[must_use]
    pub fn writes(&self) -> bool {
        matches!(
            self,
            Step::Put { .. }
                | Step::Insert { .. }
                | Step::Cas { .. }
                | Step::Delete { .. }
                | Step::DeleteRange { .. }
        )
    }
    #[must_use]
    pub fn key_ids(&self) -> Vec<u64> {
        match self {
            Step::Get { key }
            | Step::GetLocked { key }
            | Step::Put { key, .. }
            | Step::Insert { key, .. }
            | Step::Cas { key, .. }
            | Step::Delete { key } => vec![*key],
            Step::GetMany { keys } => keys.clone(),
            Step::DeleteRange { lo, hi } | Step::Scan { lo, hi, .. } | Step::Count { lo, hi } => {
                (*lo..*hi).collect()
            }
            Step::Savepoint | Step::RollbackTo | Step::Release => vec![],
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub steps: Vec<Step>,
}
impl Intent {
    #[must_use]
    pub fn read_only(&self) -> bool {
        !self.steps.iter().any(Step::writes)
    }
}
#[derive(Debug)]
pub(crate) struct Inner {
    pub(crate) settings: Settings,
    pub(crate) mode: String,
    pub(crate) ops: BTreeSet<OpKind>,
    pub(crate) savepoints: bool,
}
impl Inner {
    pub(crate) fn serves(&self, k: OpKind) -> bool {
        self.ops.contains(&k)
    }
}
#[derive(Debug, Clone)]
pub struct ModelWorkload {
    inner: Arc<Inner>,
}
impl ModelWorkload {
    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.inner.settings
    }
    #[must_use]
    pub fn mode(&self) -> &str {
        &self.inner.mode
    }
    fn space(&self) -> KeySpace<'_> {
        KeySpace { prefix: &self.inner.settings.prefix }
    }
    #[must_use]
    pub fn key(&self, id: u64) -> Vec<u8> {
        self.space().key(id)
    }
    #[must_use]
    pub fn key_id(&self, key: &[u8]) -> Option<u64> {
        self.space().id(key)
    }
    pub fn decode(&self, key: &[u8], bytes: &[u8]) -> Result<Header, Corrupt> {
        let d = value::decode(bytes, Expect { workload: WorkloadCode::MODEL, key: None })?;
        if self.key(d.header.key) != key {
            return Err(Corrupt::WrongKey { found: d.header.key });
        }
        if !d.body.is_empty() {
            return Err(Corrupt::BadBody);
        }
        Ok(d.header)
    }
}
const OPTIONAL: [OpKind; 8] = [
    OpKind::GetMany,
    OpKind::GetLocked,
    OpKind::Insert,
    OpKind::Cas,
    OpKind::Delete,
    OpKind::DeleteRange,
    OpKind::Scan,
    OpKind::Count,
];
impl Workload for ModelWorkload {
    type Config = Config;
    type Intent = Intent;
    type Value = Reads;
    const NAME: &'static str = "model";
    fn smaller_values(config: &Config, intent: &Intent) -> Option<Intent> {
        let least = config.resolve().ok()?.pad_bytes[0];
        let mut out = intent.clone();
        for s in &mut out.steps {
            if let Step::Put { pad, .. } | Step::Insert { pad, .. } | Step::Cas { pad, .. } = s {
                *pad = (*pad).min(least);
            }
        }
        Some(out)
    }
    fn new(config: Config, offered: &Capabilities) -> Result<ModelWorkload, ConfigError> {
        let settings = config.resolve()?;
        let has = |k: OpKind| offered.ops.contains(&k);
        let mode = settings
            .mode
            .clone()
            .or_else(|| offered.modes.iter().next().cloned())
            .unwrap_or_else(|| "rw".into());
        let mut ops: BTreeSet<OpKind> = [OpKind::Get, OpKind::Put].into_iter().collect();
        ops.extend(OPTIONAL.into_iter().filter(|k| has(*k)));
        let savepoints = has(OpKind::Savepoint) && has(OpKind::RollbackTo) && has(OpKind::Release);
        Ok(ModelWorkload { inner: Arc::new(Inner { settings, mode, ops, savepoints }) })
    }
    fn needs(&self) -> Capabilities {
        let mut ops = self.inner.ops.clone();
        ops.extend([OpKind::Begin, OpKind::Commit, OpKind::Abort]);
        if self.inner.savepoints {
            ops.extend([OpKind::Savepoint, OpKind::RollbackTo, OpKind::Release]);
        }
        Capabilities {
            ops,
            autocommit: Default::default(),
            modes: [self.inner.mode.clone()].into_iter().collect(),
            controls: Default::default(),
        }
    }
    fn contract_mode(&self) -> String {
        self.inner.mode.clone()
    }
    fn clients(&self) -> Option<u32> {
        Some(1)
    }
    fn generator(&self, _clients: u32) -> BoxGen<Intent> {
        clients(generator::ModelGen::new(Arc::clone(&self.inner))).boxed()
    }
    fn resumed(&self, clients_n: u32, _made: &[Intent]) -> Option<BoxGen<Intent>> {
        Some(self.generator(clients_n))
    }
    fn keys(&self, intent: &Intent) -> Vec<Key> {
        let ids: BTreeSet<u64> = intent.steps.iter().flat_map(Step::key_ids).collect();
        ids.into_iter().map(|id| Key(self.key(id))).collect()
    }
    fn recovery(&self, _: &WorkloadState) -> Vec<Intent> {
        let n = u64::from(self.inner.settings.keys);
        let steps = if self.inner.serves(OpKind::Scan) {
            vec![Step::Scan { lo: 0, hi: n, limit: None, reverse: false }]
        } else {
            (0..n).map(|key| Step::Get { key }).collect()
        };
        vec![Intent { steps }]
    }
    fn read_only(&self, intent: &Intent) -> bool {
        intent.read_only()
    }
    fn execute<S: crate::session::Session>(
        &self,
        session: &mut S,
        txn: TxnId,
        intent: &Intent,
    ) -> impl Future<Output = Execution<Reads>> + Send {
        exec::execute(self, session, txn, intent)
    }
    fn analysis(&self) -> Analysis {
        Analysis {
            analyzers: ["register", "survival", "values", "model", "scans"]
                .map(String::from)
                .to_vec(),
            check_models: self.inner.settings.check_models.clone(),
        }
    }
}
