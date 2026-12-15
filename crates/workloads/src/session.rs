use serde::{Deserialize, Serialize};
use std::future::Future;
use std::time::Duration;
use wire::{Op, Outcome};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SessionError {
    #[error("abandoned")]
    Abandoned,
    #[error("lost: {detail}")]
    Lost { detail: String },
}
pub const LOST: &str = "lost";
impl SessionError {
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            SessionError::Abandoned => "abandoned",
            SessionError::Lost { .. } => LOST,
        }
    }
}
pub trait Session: Send {
    fn call(&mut self, op: Op) -> impl Future<Output = Result<Outcome, SessionError>> + Send;
    fn record(&mut self, mop: &history::Mop) {
        let _ = mop;
    }
    fn truncate_record(&mut self, len: usize) {
        let _ = len;
    }
    fn after(&self, d: Duration) -> impl Future<Output = ()> + Send + 'static;
}
