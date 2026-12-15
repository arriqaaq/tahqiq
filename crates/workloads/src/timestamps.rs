use crate::register::{Config, Intent, Reads, Register};
use crate::session::{Session, SessionError};
use crate::workload::{Analysis, ConfigError, Execution, Workload, WorkloadState};
use generators::BoxGen;
use history::Key;
use history::Mop;
use types::TxnId;
use wire::{Answer, Capabilities, Certainty, Op, OpKind, Outcome, Refusal};
#[derive(Debug, Clone)]
pub struct Timestamps {
    inner: Register,
}
impl Workload for Timestamps {
    type Config = Config;
    type Intent = Intent;
    type Value = Reads;
    const NAME: &'static str = "timestamps";
    fn smaller_values(config: &Config, intent: &Intent) -> Option<Intent> {
        Some(crate::register::lowest_pads(intent, config.resolve().ok()?.pad_bytes[0]))
    }
    fn new(config: Config, offered: &Capabilities) -> Result<Timestamps, ConfigError> {
        Ok(Timestamps { inner: Register::new(config, offered)? })
    }
    fn needs(&self) -> Capabilities {
        let mut c = self.inner.needs();
        c.ops.insert(OpKind::Timestamp);
        if !c.autocommit.is_empty() {
            c.autocommit.insert(OpKind::Timestamp);
        }
        c
    }
    fn contract_mode(&self) -> String {
        self.inner.contract_mode()
    }
    fn clients(&self) -> Option<u32> {
        self.inner.clients()
    }
    fn generator(&self, clients: u32) -> BoxGen<Intent> {
        self.inner.generator(clients)
    }
    fn keys(&self, intent: &Intent) -> Vec<Key> {
        self.inner.keys(intent)
    }
    fn recovery(&self, state: &WorkloadState) -> Vec<Intent> {
        self.inner.recovery(state)
    }
    fn read_only(&self, intent: &Intent) -> bool {
        self.inner.read_only(intent)
    }
    async fn execute<S: Session>(
        &self,
        session: &mut S,
        txn: TxnId,
        intent: &Intent,
    ) -> Execution<Reads> {
        let mut stamping = Stamping { inner: session, stamps: Vec::new(), first: true };
        let mut exec = self.inner.execute(&mut stamping, txn, intent).await;
        let stamps: Vec<Mop> = stamping.stamps.iter().map(|&value| Mop::Stamp { value }).collect();
        exec.observed.mops.splice(0..0, stamps);
        exec
    }
    fn completed(&self, intent: &Intent, value: &Reads) -> Intent {
        self.inner.completed(intent, value)
    }
    fn replayed(&self, recorded: &Intent, last: Option<&Intent>) -> Option<Intent> {
        self.inner.replayed(recorded, last)
    }
    fn analysis(&self) -> Analysis {
        let mut a = self.inner.analysis();
        a.analyzers.push("timestamps".into());
        a
    }
    fn ballast_key(&self, n: u64) -> Option<Vec<u8>> {
        self.inner.ballast_key(n)
    }
}
struct Stamping<'a, S> {
    inner: &'a mut S,
    stamps: Vec<u64>,
    first: bool,
}
impl<S: Session> Stamping<'_, S> {
    async fn stamp(&mut self) -> Result<Result<(), Outcome>, SessionError> {
        match self.inner.call(Op::Timestamp).await? {
            Outcome::Ok { answer: Answer::Timestamp { value } } => {
                self.stamps.push(value);
                self.inner.record(&Mop::Stamp { value });
                Ok(Ok(()))
            }
            Outcome::Ok { answer } => Ok(Err(Outcome::Err(Refusal {
                name: "bad-answer".into(),
                certainty: Certainty::Indefinite,
                detail: format!("timestamp answered {answer:?}"),
            }))),
            refused => Ok(Err(refused)),
        }
    }
}
impl<S: Session> Session for Stamping<'_, S> {
    async fn call(&mut self, op: Op) -> Result<Outcome, SessionError> {
        if !std::mem::take(&mut self.first) {
            return self.inner.call(op).await;
        }
        if matches!(op, Op::Begin { .. }) {
            let begun = self.inner.call(op).await?;
            if !matches!(begun, Outcome::Ok { .. }) {
                return Ok(begun);
            }
            return match self.stamp().await? {
                Ok(()) => Ok(begun),
                Err(refused) => {
                    let _ = self.inner.call(Op::Abort).await;
                    Ok(refused)
                }
            };
        }
        match self.stamp().await? {
            Ok(()) => self.inner.call(op).await,
            Err(Outcome::Err(r)) => {
                Ok(Outcome::Err(Refusal { certainty: Certainty::Definite, ..r }))
            }
            Err(other) => Ok(other),
        }
    }
    fn record(&mut self, mop: &Mop) {
        self.inner.record(mop);
    }
    fn truncate_record(&mut self, len: usize) {
        self.inner.truncate_record(len);
    }
    fn after(
        &self,
        d: std::time::Duration,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        self.inner.after(d)
    }
}
