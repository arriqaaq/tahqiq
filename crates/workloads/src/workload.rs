use crate::session::Session;
use generators::BoxGen;
use history::{Bytes, Completion, Key, Observed, Outcome};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Debug;
use std::future::Future;
use types::{Model, TxnId};
use wire::Capabilities;
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("workload config: {0}")]
pub struct ConfigError(pub String);
pub trait Workload: Sized + Send + Sync + 'static {
    type Config: Serialize + DeserializeOwned + Default + Debug + Clone;
    type Intent: Serialize + DeserializeOwned + Clone + Debug + Send + Sync + 'static;
    type Value: Serialize + DeserializeOwned + Clone + Debug + Send + Sync + 'static;
    const NAME: &'static str;
    fn new(config: Self::Config, offered: &Capabilities) -> Result<Self, ConfigError>;
    fn needs(&self) -> Capabilities;
    fn contract_mode(&self) -> String;
    fn clients(&self) -> Option<u32> {
        None
    }
    fn generator(&self, clients: u32) -> BoxGen<Self::Intent>;
    fn resumed(&self, clients: u32, made: &[Self::Intent]) -> Option<BoxGen<Self::Intent>> {
        let _ = (clients, made);
        None
    }
    fn smaller_values(config: &Self::Config, intent: &Self::Intent) -> Option<Self::Intent>
    where
        Self: Sized,
    {
        let _ = (config, intent);
        None
    }
    fn keys(&self, intent: &Self::Intent) -> Vec<Key>;
    fn recovery(&self, state: &WorkloadState) -> Vec<Self::Intent>;
    fn settle(&self) -> Option<Self::Intent> {
        None
    }
    fn setup(&self) -> Vec<Self::Intent> {
        Vec::new()
    }
    fn read_only(&self, intent: &Self::Intent) -> bool;
    fn execute<S: Session>(
        &self,
        session: &mut S,
        txn: TxnId,
        intent: &Self::Intent,
    ) -> impl Future<Output = Execution<Self::Value>> + Send;
    fn completed(&self, intent: &Self::Intent, value: &Self::Value) -> Self::Intent {
        let _ = value;
        intent.clone()
    }
    fn replayed(
        &self,
        recorded: &Self::Intent,
        last: Option<&Self::Intent>,
    ) -> Option<Self::Intent> {
        let _ = last;
        Some(recorded.clone())
    }
    fn analysis(&self) -> Analysis;
    fn ballast_key(&self, n: u64) -> Option<Vec<u8>> {
        let _ = n;
        None
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Execution<V> {
    pub outcome: Outcome,
    pub value: V,
    pub error: Option<String>,
    pub observed: Observed,
}
impl<V: Serialize> Execution<V> {
    #[must_use]
    pub fn completion(&self) -> Completion {
        let mut buf = Vec::new();
        if ciborium::into_writer(&self.value, &mut buf).is_err() {
            buf.clear();
        }
        Completion { outcome: self.outcome, value: Bytes(buf), error: self.error.clone() }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadState {
    keys: BTreeSet<Key>,
}
impl WorkloadState {
    #[must_use]
    pub fn new() -> WorkloadState {
        WorkloadState::default()
    }
    pub fn invoked<W: Workload>(&mut self, workload: &W, intent: &W::Intent) {
        self.keys.extend(workload.keys(intent));
    }
    pub fn note(&mut self, key: Key) {
        self.keys.insert(key);
    }
    #[must_use]
    pub fn keys(&self) -> &BTreeSet<Key> {
        &self.keys
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Analysis {
    pub analyzers: Vec<String>,
    pub check_models: Vec<Model>,
}
