mod config;
mod exec;
mod generator;
use crate::keys::KeySpace;
use crate::session::Session;
use crate::value::{self, Corrupt, CorruptRead, Expect, Header, WorkloadCode};
use crate::workload::{Analysis, ConfigError, Execution, Workload, WorkloadState};
pub use config::{Config, Profile, Settings, Shape};
use generators::{BoxGen, GenExt, clients};
use history::{Bytes, Key};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use types::TxnId;
use wire::{Capabilities, OpKind};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prior {
    pub value: Option<Bytes>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Call {
    Get {
        key: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saw: Option<Prior>,
    },
    Put {
        key: u64,
        prior: Prior,
        pad: u32,
    },
    Cas {
        key: u64,
        prior: Prior,
        pad: u32,
    },
    Delete {
        key: u64,
    },
    BlindPut {
        key: u64,
        pad: u32,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Step {
    Read { key: u64 },
    Write { key: u64, pad: u32 },
    Delete { key: u64 },
    BlindWrite { key: u64, pad: u32 },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "kebab-case")]
pub enum Intent {
    Txn { steps: Vec<Step> },
    Call { call: Call },
}
impl Intent {
    #[must_use]
    pub fn read_only(&self) -> bool {
        match self {
            Intent::Txn { steps } => steps.iter().all(|s| matches!(s, Step::Read { .. })),
            Intent::Call { call } => matches!(call, Call::Get { .. }),
        }
    }
    #[must_use]
    pub fn key_ids(&self) -> Vec<u64> {
        match self {
            Intent::Txn { steps } => steps
                .iter()
                .map(|s| match *s {
                    Step::Read { key }
                    | Step::Write { key, .. }
                    | Step::Delete { key }
                    | Step::BlindWrite { key, .. } => key,
                })
                .collect(),
            Intent::Call { call } => {
                vec![match *call {
                    Call::Get { key, .. }
                    | Call::Put { key, .. }
                    | Call::Cas { key, .. }
                    | Call::Delete { key }
                    | Call::BlindPut { key, .. } => key,
                }]
            }
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadValue {
    pub key: Key,
    pub value: Option<Bytes>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reads {
    pub reads: Vec<ReadValue>,
    pub corrupt: Option<CorruptRead>,
}
#[derive(Debug)]
pub(crate) struct Inner {
    pub(crate) settings: Settings,
    pub(crate) shape: Shape,
    pub(crate) mode: String,
    pub(crate) cas: f64,
}
#[derive(Debug, Clone)]
pub struct Register {
    inner: Arc<Inner>,
}
impl Register {
    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.inner.settings
    }
    #[must_use]
    pub fn shape(&self) -> Shape {
        self.inner.shape
    }
    #[must_use]
    pub fn mode(&self) -> &str {
        &self.inner.mode
    }
    #[must_use]
    pub fn cas_share(&self) -> f64 {
        self.inner.cas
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
        let d = value::decode(bytes, Expect { workload: WorkloadCode::REGISTER, key: None })?;
        if self.key(d.header.key) != key {
            return Err(Corrupt::WrongKey { found: d.header.key });
        }
        if !d.body.is_empty() {
            return Err(Corrupt::BadBody);
        }
        Ok(d.header)
    }
    #[must_use]
    pub fn encode(&self, header: &Header, pad: u32) -> Vec<u8> {
        value::encode(header, &[], pad)
    }
}
#[must_use]
pub fn lowest_pads(intent: &Intent, least: u32) -> Intent {
    let mut out = intent.clone();
    match &mut out {
        Intent::Txn { steps } => {
            for s in steps {
                if let Step::Write { pad, .. } | Step::BlindWrite { pad, .. } = s {
                    *pad = (*pad).min(least);
                }
            }
        }
        Intent::Call { call } => {
            if let Call::Put { pad, .. } | Call::Cas { pad, .. } | Call::BlindPut { pad, .. } = call
            {
                *pad = (*pad).min(least);
            }
        }
    }
    out
}
impl Workload for Register {
    type Config = Config;
    type Intent = Intent;
    type Value = Reads;
    const NAME: &'static str = "register";
    fn smaller_values(config: &Config, intent: &Intent) -> Option<Intent> {
        Some(lowest_pads(intent, config.resolve().ok()?.pad_bytes[0]))
    }
    fn new(config: Config, offered: &Capabilities) -> Result<Register, ConfigError> {
        let settings = config.resolve()?;
        let transactional = [OpKind::Begin, OpKind::Commit, OpKind::Get, OpKind::Put]
            .iter()
            .all(|k| offered.ops.contains(k));
        let shape = settings.shape.unwrap_or(if transactional {
            Shape::Transactions
        } else {
            Shape::Autocommit
        });
        let mode = settings
            .mode
            .clone()
            .or_else(|| offered.modes.iter().next().cloned())
            .unwrap_or_else(|| "rw".into());
        let cas = if shape == Shape::Autocommit && offered.autocommit.contains(&OpKind::Cas) {
            settings.cas
        } else {
            0.0
        };
        Ok(Register { inner: Arc::new(Inner { settings, shape, mode, cas }) })
    }
    fn needs(&self) -> Capabilities {
        use OpKind::*;
        let s = &self.inner.settings;
        let mut data: std::collections::BTreeSet<OpKind> = [Get, Put].into_iter().collect();
        if s.deletes > 0.0 {
            data.insert(Delete);
        }
        match self.inner.shape {
            Shape::Transactions => {
                data.extend([Begin, Commit, Abort]);
                Capabilities {
                    ops: data,
                    autocommit: Default::default(),
                    modes: [self.inner.mode.clone()].into_iter().collect(),
                    controls: Default::default(),
                }
            }
            Shape::Autocommit => {
                if self.inner.cas > 0.0 {
                    data.insert(Cas);
                }
                Capabilities {
                    ops: Default::default(),
                    autocommit: data,
                    modes: Default::default(),
                    controls: Default::default(),
                }
            }
        }
    }
    fn contract_mode(&self) -> String {
        match self.inner.shape {
            Shape::Transactions => self.inner.mode.clone(),
            Shape::Autocommit => "autocommit".into(),
        }
    }
    fn clients(&self) -> Option<u32> {
        self.inner.settings.clients
    }
    fn generator(&self, _clients: u32) -> BoxGen<Intent> {
        clients(generator::RegisterGen::new(Arc::clone(&self.inner))).boxed()
    }
    fn resumed(&self, clients_n: u32, _made: &[Intent]) -> Option<BoxGen<Intent>> {
        Some(self.generator(clients_n))
    }
    fn keys(&self, intent: &Intent) -> Vec<Key> {
        intent.key_ids().into_iter().map(|id| Key(self.key(id))).collect()
    }
    fn settle(&self) -> Option<Intent> {
        Some(match self.inner.shape {
            Shape::Transactions => Intent::Txn { steps: vec![Step::Read { key: 0 }] },
            Shape::Autocommit => Intent::Call { call: Call::Get { key: 0, saw: None } },
        })
    }
    fn recovery(&self, state: &WorkloadState) -> Vec<Intent> {
        let ids: Vec<u64> = state.keys().iter().filter_map(|k| self.key_id(&k.0)).collect();
        match self.inner.shape {
            Shape::Transactions => ids
                .chunks(self.inner.settings.recovery_batch as usize)
                .map(|c| Intent::Txn { steps: c.iter().map(|&key| Step::Read { key }).collect() })
                .collect(),
            Shape::Autocommit => ids
                .into_iter()
                .map(|key| Intent::Call { call: Call::Get { key, saw: None } })
                .collect(),
        }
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
    fn completed(&self, intent: &Intent, value: &Reads) -> Intent {
        match intent {
            Intent::Call { call: Call::Get { key, saw: None } } => {
                let want = Key(self.key(*key));
                let saw = value
                    .reads
                    .iter()
                    .find(|r| r.key == want)
                    .map(|r| Prior { value: r.value.clone() });
                Intent::Call { call: Call::Get { key: *key, saw } }
            }
            other => other.clone(),
        }
    }
    fn replayed(&self, recorded: &Intent, last: Option<&Intent>) -> Option<Intent> {
        let saw = |key: u64| match last {
            Some(Intent::Call { call: Call::Get { key: k, saw: Some(p) } }) if *k == key => {
                Some(p.clone())
            }
            _ => None,
        };
        match recorded {
            Intent::Call { call: Call::Put { key, pad, .. } } => {
                Some(Intent::Call { call: Call::Put { key: *key, prior: saw(*key)?, pad: *pad } })
            }
            Intent::Call { call: Call::Cas { key, pad, .. } } => {
                Some(Intent::Call { call: Call::Cas { key: *key, prior: saw(*key)?, pad: *pad } })
            }
            other => Some(other.clone()),
        }
    }
    fn analysis(&self) -> Analysis {
        let first = match self.inner.shape {
            Shape::Transactions => "register",
            Shape::Autocommit => "linearizability",
        };
        Analysis {
            analyzers: [first, "survival", "values"].map(String::from).to_vec(),
            check_models: self.inner.settings.check_models.clone(),
        }
    }
}
