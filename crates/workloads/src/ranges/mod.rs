mod config;
mod exec;
mod generator;
use crate::keys::KeySpace;
use crate::register::Reads;
use crate::session::Session;
use crate::value::{self, Corrupt, Expect, Header, WorkloadCode};
use crate::workload::{Analysis, ConfigError, Execution, Workload, WorkloadState};
pub use config::{Config, Profile, Settings, Weights};
use generators::{BoxGen, GenExt, clients};
use history::Key;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use types::TxnId;
use wire::{Capabilities, OpKind};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Step {
    Get { key: u64 },
    Put { key: u64, pad: u32 },
    Insert { key: u64, pad: u32 },
    Delete { key: u64 },
    DeleteRange { lo: u64, hi: u64 },
    Scan { lo: u64, hi: u64, limit: Option<u32>, reverse: bool },
    Count { lo: u64, hi: u64 },
}
impl Step {
    #[must_use]
    pub fn read_only(&self) -> bool {
        matches!(self, Step::Get { .. } | Step::Scan { .. } | Step::Count { .. })
    }
    #[must_use]
    pub fn key_ids(&self) -> Vec<u64> {
        match *self {
            Step::Get { key }
            | Step::Put { key, .. }
            | Step::Insert { key, .. }
            | Step::Delete { key } => vec![key],
            Step::DeleteRange { lo, hi } | Step::Scan { lo, hi, .. } | Step::Count { lo, hi } => {
                (lo..hi).collect()
            }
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
        self.steps.iter().all(Step::read_only)
    }
}
#[derive(Debug)]
pub(crate) struct Inner {
    pub(crate) settings: Settings,
    pub(crate) mode: String,
    pub(crate) delete_range: bool,
}
#[derive(Debug, Clone)]
pub struct Ranges {
    inner: Arc<Inner>,
}
impl Ranges {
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
        let d = value::decode(bytes, Expect { workload: WorkloadCode::RANGES, key: None })?;
        if self.key(d.header.key) != key {
            return Err(Corrupt::WrongKey { found: d.header.key });
        }
        if !d.body.is_empty() {
            return Err(Corrupt::BadBody);
        }
        Ok(d.header)
    }
}
impl Workload for Ranges {
    type Config = Config;
    type Intent = Intent;
    type Value = Reads;
    const NAME: &'static str = "ranges";
    fn smaller_values(config: &Config, intent: &Intent) -> Option<Intent> {
        let least = config.resolve().ok()?.pad_bytes[0];
        let mut out = intent.clone();
        for s in &mut out.steps {
            if let Step::Put { pad, .. } | Step::Insert { pad, .. } = s {
                *pad = (*pad).min(least);
            }
        }
        Some(out)
    }
    fn new(config: Config, offered: &Capabilities) -> Result<Ranges, ConfigError> {
        let mut settings = config.resolve()?;
        let mode = settings
            .mode
            .clone()
            .or_else(|| offered.modes.iter().next().cloned())
            .unwrap_or_else(|| "rw".into());
        let has = |k: OpKind| offered.ops.contains(&k);
        if !has(OpKind::Insert) {
            settings.weights.insert = 0.0;
        }
        if !has(OpKind::Count) {
            settings.weights.count = 0.0;
        }
        let delete_range = has(OpKind::DeleteRange);
        Ok(Ranges { inner: Arc::new(Inner { settings, mode, delete_range }) })
    }
    fn needs(&self) -> Capabilities {
        use OpKind::*;
        let w = &self.inner.settings.weights;
        let mut ops: std::collections::BTreeSet<OpKind> =
            [Begin, Commit, Abort, Get, Scan].into_iter().collect();
        if w.put > 0.0 {
            ops.insert(Put);
        }
        if w.insert > 0.0 {
            ops.insert(Insert);
        }
        if w.delete > 0.0 || (w.delete_range > 0.0 && !self.inner.delete_range) {
            ops.insert(Delete);
        }
        if w.delete_range > 0.0 && self.inner.delete_range {
            ops.insert(DeleteRange);
        }
        if w.count > 0.0 {
            ops.insert(Count);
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
        self.inner.settings.clients
    }
    fn generator(&self, _clients: u32) -> BoxGen<Intent> {
        clients(generator::RangesGen::new(Arc::clone(&self.inner))).boxed()
    }
    fn resumed(&self, clients_n: u32, _made: &[Intent]) -> Option<BoxGen<Intent>> {
        Some(self.generator(clients_n))
    }
    fn keys(&self, intent: &Intent) -> Vec<Key> {
        let mut ids: Vec<u64> = intent.steps.iter().flat_map(Step::key_ids).collect();
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter().map(|id| Key(self.key(id))).collect()
    }
    fn recovery(&self, _: &WorkloadState) -> Vec<Intent> {
        let n = u64::from(self.inner.settings.keys);
        let mut steps = vec![Step::Scan { lo: 0, hi: n, limit: None, reverse: false }];
        steps.extend((0..n).map(|key| Step::Get { key }));
        vec![Intent { steps }]
    }
    fn read_only(&self, intent: &Intent) -> bool {
        intent.read_only()
    }
    fn execute<S: Session>(
        &self,
        session: &mut S,
        txn: TxnId,
        intent: &Intent,
    ) -> impl Future<Output = Execution<Reads>> + Send {
        exec::execute(self, session, txn, intent)
    }
    fn analysis(&self) -> Analysis {
        Analysis {
            analyzers: ["register", "scans", "survival", "values"].map(String::from).to_vec(),
            check_models: self.inner.settings.check_models.clone(),
        }
    }
}
