mod config;
mod exec;
mod generator;
use crate::keys::KeySpace;
use crate::script::{Script, Scripts};
use crate::value::{self, Corrupt, CorruptRead, Expect, Header, WorkloadCode};
use crate::workload::{Analysis, ConfigError, Execution, Workload, WorkloadState};
pub use config::{Config, Settings};
pub use exec::UNACKNOWLEDGED;
use generators::{BoxGen, GenExt, clients};
use history::Key;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use types::TxnId;
use wire::{Capabilities, OpKind};
pub const SLOTS: u8 = 3;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Ack {
    Now,
    Later,
    Never,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pair {
    pub pair: u64,
    pub ack: Ack,
    pub reader_writes: bool,
    pub reader_two_step: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Begin,
    Read(u8),
    Write(u8),
    Publish,
    AwaitAck,
    Commit,
}
pub const WRITER: u8 = 0;
pub const READER: u8 = 1;
impl Pair {
    #[must_use]
    pub fn script(&self) -> Vec<(u8, Step)> {
        let mut s = vec![
            (WRITER, Step::Begin),
            (WRITER, Step::Write(0)),
            (WRITER, Step::Write(1)),
            (WRITER, Step::Publish),
        ];
        if self.ack == Ack::Now {
            s.push((WRITER, Step::AwaitAck));
        }
        s.extend([(READER, Step::Begin), (READER, Step::Read(0)), (READER, Step::Read(1))]);
        if self.reader_writes {
            s.push((READER, Step::Write(2)));
        }
        if self.reader_two_step {
            s.extend([(READER, Step::Publish), (READER, Step::AwaitAck)]);
        } else {
            s.push((READER, Step::Commit));
        }
        if self.ack == Ack::Later {
            s.push((WRITER, Step::AwaitAck));
        }
        s
    }
    #[must_use]
    pub fn steps_of(&self, role: u8) -> Vec<(usize, Step)> {
        self.script()
            .into_iter()
            .enumerate()
            .filter(|(_, (r, _))| *r == role)
            .map(|(i, (_, s))| (i, s))
            .collect()
    }
    #[must_use]
    pub fn writes(&self, role: u8) -> bool {
        self.steps_of(role).iter().any(|(_, s)| matches!(s, Step::Write(_)))
    }
    fn cursor(&self) -> Script {
        Script::new(self.script().iter().map(|(r, _)| *r).collect())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "kebab-case")]
pub enum Recovery {
    Scan,
    Get(Vec<u64>),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "intent", rename_all = "kebab-case")]
pub enum Intent {
    Writer(Pair),
    Reader(Pair),
    Recover(Recovery),
}
impl Intent {
    #[must_use]
    pub fn part(&self) -> Option<(Pair, u8)> {
        match self {
            Intent::Writer(p) => Some((*p, WRITER)),
            Intent::Reader(p) => Some((*p, READER)),
            Intent::Recover(_) => None,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Ver {
    pub writer: TxnId,
    pub seq: u32,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reads {
    pub reads: Vec<(u8, Option<Ver>)>,
    pub ticket: Option<u64>,
    pub acknowledged: bool,
    pub corrupt: Option<CorruptRead>,
}
#[derive(Debug)]
pub(crate) struct Inner {
    pub(crate) settings: Settings,
    pub(crate) mode: String,
    pub(crate) scans: bool,
    pub(crate) scripts: Scripts,
}
#[derive(Debug, Clone)]
pub struct Acks {
    inner: Arc<Inner>,
}
impl Acks {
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
    #[must_use]
    pub fn id(pair: u64, slot: u8) -> u64 {
        pair * u64::from(SLOTS) + u64::from(slot)
    }
    pub(crate) fn patience(&self) -> Duration {
        Duration::from_millis(self.inner.settings.patience_ms)
    }
    pub fn decode(&self, key: &[u8], bytes: &[u8]) -> Result<Header, Corrupt> {
        let d = value::decode(bytes, Expect { workload: WorkloadCode::ACKS, key: None })?;
        if self.key(d.header.key) != key {
            return Err(Corrupt::WrongKey { found: d.header.key });
        }
        if !d.body.is_empty() {
            return Err(Corrupt::BadBody);
        }
        Ok(d.header)
    }
    fn read_only_intent(intent: &Intent) -> bool {
        match intent {
            Intent::Writer(_) => false,
            Intent::Reader(p) => !p.reader_writes,
            Intent::Recover(_) => true,
        }
    }
}
impl Workload for Acks {
    type Config = Config;
    type Intent = Intent;
    type Value = Reads;
    const NAME: &'static str = "acks";
    fn new(config: Config, offered: &Capabilities) -> Result<Acks, ConfigError> {
        let settings = config.resolve()?;
        let mode = settings
            .mode
            .clone()
            .or_else(|| offered.modes.iter().next().cloned())
            .unwrap_or_else(|| "rw".into());
        let scans = offered.ops.contains(&OpKind::Scan);
        Ok(Acks { inner: Arc::new(Inner { settings, mode, scans, scripts: Scripts::default() }) })
    }
    fn needs(&self) -> Capabilities {
        use OpKind::*;
        let mut ops: std::collections::BTreeSet<OpKind> =
            [Begin, Commit, Abort, Get, Put, Publish, AwaitAck].into_iter().collect();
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
        clients(generator::AcksGen::new(Arc::clone(&self.inner), clients_n)).boxed()
    }
    fn keys(&self, intent: &Intent) -> Vec<Key> {
        let ids: Vec<u64> = match intent {
            Intent::Recover(Recovery::Get(ids)) => ids.clone(),
            Intent::Recover(Recovery::Scan) => Vec::new(),
            Intent::Writer(p) | Intent::Reader(p) => {
                (0..SLOTS).map(|s| Acks::id(p.pair, s)).collect()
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
        Acks::read_only_intent(intent)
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
            analyzers: ["register", "survival", "values", "scans"].map(String::from).to_vec(),
            check_models: self.inner.settings.check_models.clone(),
        }
    }
}
