mod catalogue;
mod check;
mod config;
mod exec;
mod generator;
use crate::keys::KeySpace;
use crate::script::Scripts;
use crate::value::{self, Corrupt, CorruptRead, Expect, Header, WorkloadCode};
use crate::workload::{Analysis, ConfigError, Execution, Workload, WorkloadState};
pub use catalogue::{Kind, SLOTS, Shown, Step};
pub use check::{Judged, Observation, check, together};
pub use config::{Config, Settings};
pub use exec::ABORTED;
use generators::{BoxGen, GenExt, clients};
use history::Key;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use types::TxnId;
use wire::{Capabilities, OpKind};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "kebab-case")]
pub enum Recovery {
    Scan,
    Get(Vec<u64>),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "intent", rename_all = "kebab-case")]
pub enum Intent {
    Setup { probe: u64, kind: Kind },
    Role { probe: u64, kind: Kind, role: u8 },
    Final { probe: u64, kind: Kind },
    Recover(Recovery),
}
impl Intent {
    #[must_use]
    pub fn probe(&self) -> Option<u64> {
        match self {
            Intent::Setup { probe, .. }
            | Intent::Role { probe, .. }
            | Intent::Final { probe, .. } => Some(*probe),
            Intent::Recover(_) => None,
        }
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
    Read { slot: u8, saw: Option<Ver> },
    Wrote { slot: u8, version: Ver, prev: Option<Ver> },
    Scanned { rows: Vec<(u8, Ver)> },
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
    pub(crate) kinds: Vec<Kind>,
    pub(crate) scans: bool,
    pub(crate) scripts: Scripts,
}
#[derive(Debug, Clone)]
pub struct Probes {
    inner: Arc<Inner>,
}
impl Probes {
    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.inner.settings
    }
    #[must_use]
    pub fn mode(&self) -> &str {
        &self.inner.mode
    }
    #[must_use]
    pub fn kinds(&self) -> &[Kind] {
        &self.inner.kinds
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
    pub(crate) fn patience(&self) -> Duration {
        Duration::from_millis(self.inner.settings.patience_ms)
    }
    pub fn decode(&self, key: &[u8], bytes: &[u8]) -> Result<Header, Corrupt> {
        let d = value::decode(bytes, Expect { workload: WorkloadCode::PROBES, key: None })?;
        if self.key(d.header.key) != key {
            return Err(Corrupt::WrongKey { found: d.header.key });
        }
        if !d.body.is_empty() {
            return Err(Corrupt::BadBody);
        }
        Ok(d.header)
    }
    fn read_only_intent(&self, intent: &Intent) -> bool {
        match intent {
            Intent::Setup { .. } => false,
            Intent::Role { kind, role, .. } => !kind.writes(*role),
            Intent::Final { .. } | Intent::Recover(_) => true,
        }
    }
}
impl Workload for Probes {
    type Config = Config;
    type Intent = Intent;
    type Value = Reads;
    const NAME: &'static str = "probes";
    fn new(config: Config, offered: &Capabilities) -> Result<Probes, ConfigError> {
        let settings = config.resolve()?;
        let mode = settings
            .mode
            .clone()
            .or_else(|| offered.modes.iter().next().cloned())
            .unwrap_or_else(|| "rw".into());
        let served = offered.ops.contains(&OpKind::Scan);
        let kinds: Vec<Kind> = match &settings.kinds {
            Some(k) => k.clone(),
            None => Kind::ALL.into_iter().filter(|k| served || !k.scans()).collect(),
        };
        let scans = served || kinds.iter().any(|k| k.scans());
        Ok(Probes {
            inner: Arc::new(Inner { settings, mode, kinds, scans, scripts: Scripts::default() }),
        })
    }
    fn needs(&self) -> Capabilities {
        use OpKind::*;
        let mut ops: std::collections::BTreeSet<OpKind> =
            [Begin, Commit, Abort, Get, Put].into_iter().collect();
        if self.inner.scans {
            ops.insert(Scan);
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
    fn generator(&self, clients_n: u32) -> BoxGen<Intent> {
        clients(generator::ProbesGen::new(Arc::clone(&self.inner), clients_n)).boxed()
    }
    fn keys(&self, intent: &Intent) -> Vec<Key> {
        let ids: Vec<u64> = match intent {
            Intent::Recover(Recovery::Get(ids)) => ids.clone(),
            Intent::Recover(Recovery::Scan) => Vec::new(),
            other => {
                let first = other.probe().unwrap_or(0) * u64::from(SLOTS);
                (first..first + u64::from(SLOTS)).collect()
            }
        };
        ids.into_iter().map(|id| Key(self.key(id))).collect()
    }
    fn recovery(&self, state: &WorkloadState) -> Vec<Intent> {
        if self.inner.scans {
            return vec![Intent::Recover(Recovery::Scan)];
        }
        let ids = state.keys().iter().filter_map(|k| self.key_id(&k.0)).collect();
        vec![Intent::Recover(Recovery::Get(ids))]
    }
    fn read_only(&self, intent: &Intent) -> bool {
        self.read_only_intent(intent)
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
            analyzers: ["register", "survival", "values", "probes", "scans"]
                .map(String::from)
                .to_vec(),
            check_models: self.inner.settings.check_models.clone(),
        }
    }
}
