mod arith;
mod config;
mod exec;
mod generator;
use crate::keys::prefix_end;
use crate::value::{self, Corrupt, CorruptRead, Expect, Header, WorkloadCode};
use crate::workload::{Analysis, ConfigError, Execution, Workload, WorkloadState};
pub use arith::{Rules, Violation, check};
pub use config::{Config, MAX_SUBS, Profile, Settings, Weights};
use generators::{BoxGen, GenExt, clients};
use history::Key;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use types::TxnId;
use wire::{Capabilities, OpKind};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opening {
    pub account: u64,
    pub subs: Vec<i64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Intent {
    Setup { accounts: Vec<Opening>, pairs: Vec<[u64; 2]>, vault: u64, prefix: String },
    Transfer { from: u64, to: u64, amount: u32, locked: bool },
    Withdraw { from: u64, other: u64, amount: u32, vault: u64 },
    Snapshot,
}
impl Intent {
    #[must_use]
    pub fn read_only(&self) -> bool {
        matches!(self, Intent::Snapshot)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub account: u64,
    pub sub: u64,
    pub amount: i64,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reads {
    pub rows: Vec<Row>,
    pub corrupt: Option<CorruptRead>,
}
#[derive(Debug)]
pub(crate) struct Inner {
    pub(crate) settings: Settings,
    pub(crate) mode: String,
    pub(crate) delete_range: bool,
    pub(crate) locked: bool,
}
#[derive(Debug, Clone)]
pub struct Bank {
    inner: Arc<Inner>,
}
impl Bank {
    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.inner.settings
    }
    #[must_use]
    pub fn mode(&self) -> &str {
        &self.inner.mode
    }
    #[must_use]
    pub fn key(&self, account: u64, sub: u64) -> Vec<u8> {
        let mut k = self.inner.settings.prefix.as_bytes().to_vec();
        k.extend_from_slice(format!("{account:016x}/{sub:016x}").as_bytes());
        k
    }
    #[must_use]
    pub fn key_of(&self, key: &[u8]) -> Option<(u64, u64)> {
        let rest = key.strip_prefix(self.inner.settings.prefix.as_bytes())?;
        let s = std::str::from_utf8(rest).ok()?;
        let (a, b) = s.split_once('/')?;
        let (account, sub) = (u64::from_str_radix(a, 16).ok()?, u64::from_str_radix(b, 16).ok()?);
        (self.key(account, sub) == key).then_some((account, sub))
    }
    #[must_use]
    pub fn account_range(&self, account: u64) -> (Vec<u8>, Vec<u8>) {
        let mut lo = self.inner.settings.prefix.as_bytes().to_vec();
        lo.extend_from_slice(format!("{account:016x}/").as_bytes());
        let hi = prefix_end(&lo).unwrap_or_default();
        (lo, hi)
    }
    #[must_use]
    pub fn range(&self) -> (Vec<u8>, Vec<u8>) {
        let p = self.inner.settings.prefix.as_bytes();
        (p.to_vec(), prefix_end(p).unwrap_or_default())
    }
    #[must_use]
    pub fn encode(header: &Header, sub: u64, amount: i64, pad: u32) -> Vec<u8> {
        let mut body = amount.to_le_bytes().to_vec();
        body.extend_from_slice(&sub.to_le_bytes());
        value::encode(header, &body, pad)
    }
    pub fn decode(&self, key: &[u8], bytes: &[u8]) -> Result<(Header, Row), Corrupt> {
        let d = value::decode(bytes, Expect { workload: WorkloadCode::BANK, key: None })?;
        let (amount, sub) = match d.body.split_first_chunk::<8>() {
            Some((a, rest)) if rest.len() == 8 => {
                let s: [u8; 8] = rest.try_into().map_err(|_| Corrupt::BadBody)?;
                (i64::from_le_bytes(*a), u64::from_le_bytes(s))
            }
            _ => return Err(Corrupt::BadBody),
        };
        if self.key(d.header.key, sub) != key {
            return Err(Corrupt::WrongKey { found: d.header.key });
        }
        Ok((d.header, Row { account: d.header.key, sub, amount }))
    }
    #[must_use]
    pub fn opening(&self) -> Intent {
        let s = &self.inner.settings;
        let share = i64::from(s.balance) / i64::from(s.subs);
        let first = i64::from(s.balance) - share * (i64::from(s.subs) - 1);
        let accounts = (0..s.vault())
            .map(|account| Opening {
                account,
                subs: (0..s.subs).map(|n| if n == 0 { first } else { share }).collect(),
            })
            .collect();
        Intent::Setup { accounts, pairs: s.pair_ids(), vault: s.vault(), prefix: s.prefix.clone() }
    }
}
impl Workload for Bank {
    type Config = Config;
    type Intent = Intent;
    type Value = Reads;
    const NAME: &'static str = "bank";
    fn new(config: Config, offered: &Capabilities) -> Result<Bank, ConfigError> {
        let settings = config.resolve()?;
        let mode = settings
            .mode
            .clone()
            .or_else(|| offered.modes.iter().next().cloned())
            .unwrap_or_else(|| "rw".into());
        let has = |k: OpKind| offered.ops.contains(&k);
        let (delete_range, locked) = (has(OpKind::DeleteRange), has(OpKind::GetLocked));
        Ok(Bank { inner: Arc::new(Inner { settings, mode, delete_range, locked }) })
    }
    fn needs(&self) -> Capabilities {
        use OpKind::*;
        let mut ops: std::collections::BTreeSet<OpKind> =
            [Begin, Commit, Abort, Get, Put, Scan].into_iter().collect();
        ops.insert(if self.inner.delete_range { DeleteRange } else { Delete });
        if self.inner.locked && self.inner.settings.locked > 0.0 {
            ops.insert(GetLocked);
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
        clients(generator::BankGen::new(Arc::clone(&self.inner))).boxed()
    }
    fn resumed(&self, clients_n: u32, _made: &[Intent]) -> Option<BoxGen<Intent>> {
        Some(self.generator(clients_n))
    }
    fn keys(&self, intent: &Intent) -> Vec<Key> {
        let accounts: Vec<u64> = match intent {
            Intent::Setup { accounts, .. } => accounts.iter().map(|o| o.account).collect(),
            Intent::Transfer { from, to, .. } => vec![*from, *to],
            Intent::Withdraw { from, other, vault, .. } => vec![*from, *other, *vault],
            Intent::Snapshot => Vec::new(),
        };
        accounts.into_iter().map(|a| Key(self.key(a, 0))).collect()
    }
    fn recovery(&self, _: &WorkloadState) -> Vec<Intent> {
        vec![Intent::Snapshot]
    }
    fn setup(&self) -> Vec<Intent> {
        vec![self.opening()]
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
            analyzers: ["register", "survival", "values", "bank", "scans"]
                .map(String::from)
                .to_vec(),
            check_models: self.inner.settings.check_models.clone(),
        }
    }
}
