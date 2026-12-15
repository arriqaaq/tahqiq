mod check;
mod config;
mod exec;
mod generator;
use crate::keys::KeySpace;
use crate::value::{self, Corrupt, CorruptRead, Expect, Header, WorkloadCode};
use crate::workload::{Analysis, ConfigError, Execution, Workload, WorkloadState};
pub use check::{Rules, Violation, check};
pub use config::{Config, Profile, Settings, Weights};
use generators::{BoxGen, GenExt, clients};
use history::Key;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use types::TxnId;
use wire::{Capabilities, OpKind};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Step {
    Get { key: u64 },
    Put { key: u64, pad: u32 },
    Delete { key: u64 },
    DeleteRange { lo: u64, hi: u64 },
    Scan { lo: u64, hi: u64 },
    Savepoint,
    RollbackTo,
    Release,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub steps: Vec<Step>,
}
impl Intent {
    #[must_use]
    pub fn read_only(&self) -> bool {
        self.steps.iter().all(|s| {
            matches!(
                s,
                Step::Get { .. }
                    | Step::Scan { .. }
                    | Step::Savepoint
                    | Step::RollbackTo
                    | Step::Release
            )
        })
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Ver {
    pub writer: TxnId,
    pub seq: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Traced {
    Read { key: u64, saw: Option<Ver> },
    Wrote { key: u64, version: Ver },
    Deleted { key: u64 },
    DeletedRange { lo: u64, hi: u64 },
    Scanned { lo: u64, hi: u64, rows: Vec<(u64, Ver)> },
    Savepoint,
    RolledBack,
    Released,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reads {
    pub trace: Vec<Traced>,
    pub corrupt: Option<CorruptRead>,
}
#[derive(Debug)]
pub(crate) struct Inner {
    pub(crate) settings: Settings,
    pub(crate) mode: String,
    pub(crate) delete_range: bool,
    pub(crate) savepoints: bool,
}
#[derive(Debug, Clone)]
pub struct Internal {
    inner: Arc<Inner>,
}
impl Internal {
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
        let d = value::decode(bytes, Expect { workload: WorkloadCode::INTERNAL, key: None })?;
        if self.key(d.header.key) != key {
            return Err(Corrupt::WrongKey { found: d.header.key });
        }
        if !d.body.is_empty() {
            return Err(Corrupt::BadBody);
        }
        Ok(d.header)
    }
}
impl Workload for Internal {
    type Config = Config;
    type Intent = Intent;
    type Value = Reads;
    const NAME: &'static str = "internal";
    fn smaller_values(config: &Config, intent: &Intent) -> Option<Intent> {
        let least = config.resolve().ok()?.pad_bytes[0];
        let mut out = intent.clone();
        for s in &mut out.steps {
            if let Step::Put { pad, .. } = s {
                *pad = (*pad).min(least);
            }
        }
        Some(out)
    }
    fn new(config: Config, offered: &Capabilities) -> Result<Internal, ConfigError> {
        let settings = config.resolve()?;
        let mode = settings
            .mode
            .clone()
            .or_else(|| offered.modes.iter().next().cloned())
            .unwrap_or_else(|| "rw".into());
        let has = |k: OpKind| offered.ops.contains(&k);
        let savepoints = has(OpKind::Savepoint) && has(OpKind::RollbackTo) && has(OpKind::Release);
        let delete_range = has(OpKind::DeleteRange);
        Ok(Internal { inner: Arc::new(Inner { settings, mode, delete_range, savepoints }) })
    }
    fn needs(&self) -> Capabilities {
        use OpKind::*;
        let mut ops: std::collections::BTreeSet<OpKind> =
            [Begin, Commit, Abort, Get, Put, Delete, Scan].into_iter().collect();
        if self.inner.delete_range {
            ops.insert(DeleteRange);
        }
        if self.inner.savepoints {
            ops.extend([Savepoint, RollbackTo, Release]);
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
        clients(generator::InternalGen::new(Arc::clone(&self.inner))).boxed()
    }
    fn resumed(&self, clients_n: u32, _made: &[Intent]) -> Option<BoxGen<Intent>> {
        Some(self.generator(clients_n))
    }
    fn keys(&self, intent: &Intent) -> Vec<Key> {
        let mut ids: Vec<u64> = intent
            .steps
            .iter()
            .flat_map(|s| match *s {
                Step::Get { key } | Step::Put { key, .. } | Step::Delete { key } => {
                    vec![key]
                }
                Step::DeleteRange { lo, hi } | Step::Scan { lo, hi } => (lo..hi).collect(),
                Step::Savepoint | Step::RollbackTo | Step::Release => vec![],
            })
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter().map(|id| Key(self.key(id))).collect()
    }
    fn recovery(&self, _: &WorkloadState) -> Vec<Intent> {
        let n = u64::from(self.inner.settings.keys);
        vec![Intent { steps: vec![Step::Scan { lo: 0, hi: n }] }]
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
            analyzers: ["register", "survival", "values", "internal", "scans"]
                .map(String::from)
                .to_vec(),
            check_models: self.inner.settings.check_models.clone(),
        }
    }
}
