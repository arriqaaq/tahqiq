use crate::{Context, Page, ScanRequest, VerifyRequest};
use types::{NodeId, SessionId};
use wire::{Bytes, Hello, Init, Refusal, Value};
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    Refused { name: String, detail: String },
    Failed(String),
}
pub trait Backend {
    type Store: Store;
    fn hello(&mut self, init: &Init) -> Result<Hello, String>;
    fn open(&mut self, init: &Init, ctx: &Context) -> Result<Self::Store, OpenError>;
}
pub trait Store: Sync {
    type Session<'s>: Session
    where
        Self: 's;
    fn session(&self, id: SessionId) -> Self::Session<'_>;
    fn verify(&self, req: &VerifyRequest) -> Result<Page, Refusal> {
        let _ = req;
        Err(Refusal::not_supported("verify"))
    }
    fn maintain(&self, name: &str) -> Result<(), Refusal> {
        Err(Refusal::not_supported(format!("maintain {name}")))
    }
    fn status(&self) -> Result<Value, Refusal> {
        Err(Refusal::not_supported("status"))
    }
    fn setup(&self) -> Result<(), Refusal> {
        Err(Refusal::not_supported("setup"))
    }
    fn join(&self, node: NodeId) -> Result<(), Refusal> {
        Err(Refusal::not_supported(format!("join {node}")))
    }
    fn leave(&self, node: NodeId) -> Result<(), Refusal> {
        Err(Refusal::not_supported(format!("leave {node}")))
    }
    fn endpoints(&self, endpoints: &[wire::Endpoint]) -> Result<(), Refusal> {
        Err(Refusal::not_supported(format!("endpoints ({} nodes)", endpoints.len())))
    }
    fn shutdown(self) -> Result<(), Refusal>
    where
        Self: Sized,
    {
        Ok(())
    }
}
#[allow(unused_variables)]
pub trait Session {
    fn begin(&mut self, write: bool, mode: &str) -> Result<(), Refusal> {
        Err(Refusal::not_supported("begin"))
    }
    fn commit(&mut self) -> Result<Option<u64>, Refusal> {
        Err(Refusal::not_supported("commit"))
    }
    fn abort(&mut self) -> Result<(), Refusal> {
        Err(Refusal::not_supported("abort"))
    }
    fn publish(&mut self) -> Result<u64, Refusal> {
        Err(Refusal::not_supported("publish"))
    }
    fn await_ack(&mut self, ticket: u64) -> Result<Option<u64>, Refusal> {
        Err(Refusal::not_supported("await-ack"))
    }
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, Refusal> {
        Err(Refusal::not_supported("get"))
    }
    fn get_many(&mut self, keys: &[Bytes]) -> Result<Vec<Option<Vec<u8>>>, Refusal> {
        keys.iter().map(|k| self.get(k)).collect()
    }
    fn get_locked(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, Refusal> {
        Err(Refusal::not_supported("get-locked"))
    }
    fn get_at(&mut self, key: &[u8], at: u64) -> Result<Option<Vec<u8>>, Refusal> {
        Err(Refusal::not_supported("get-at"))
    }
    fn put(&mut self, key: &[u8], value: &[u8]) -> Result<Option<u64>, Refusal> {
        Err(Refusal::not_supported("put"))
    }
    fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<Option<u64>, Refusal> {
        Err(Refusal::not_supported("insert"))
    }
    fn cas(
        &mut self,
        key: &[u8],
        expected: Option<&[u8]>,
        value: Option<&[u8]>,
    ) -> Result<Option<u64>, Refusal> {
        Err(Refusal::not_supported("cas"))
    }
    fn delete(&mut self, key: &[u8]) -> Result<Option<u64>, Refusal> {
        Err(Refusal::not_supported("delete"))
    }
    fn delete_range(&mut self, lo: &[u8], hi: &[u8]) -> Result<Option<u64>, Refusal> {
        Err(Refusal::not_supported("delete-range"))
    }
    fn scan(&mut self, req: &ScanRequest) -> Result<Page, Refusal> {
        Err(Refusal::not_supported("scan"))
    }
    fn count(&mut self, lo: &[u8], hi: &[u8]) -> Result<u64, Refusal> {
        Err(Refusal::not_supported("count"))
    }
    fn timestamp(&mut self) -> Result<u64, Refusal> {
        Err(Refusal::not_supported("timestamp"))
    }
    fn savepoint(&mut self) -> Result<(), Refusal> {
        Err(Refusal::not_supported("savepoint"))
    }
    fn rollback_to(&mut self) -> Result<(), Refusal> {
        Err(Refusal::not_supported("rollback-to"))
    }
    fn release(&mut self) -> Result<(), Refusal> {
        Err(Refusal::not_supported("release"))
    }
}
