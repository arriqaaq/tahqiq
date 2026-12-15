use std::fs::File;
use std::future::Future;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use target::{CallError, ClientPool};
use tokio::time::Instant;
use types::WorkerId;
use wire::{Op, Outcome, Refusal, Value};
use workloads::{Session, SessionError};
pub const NOT_SERVING: &str = "not-serving";
const CUT: usize = 32;
#[derive(Debug, Clone)]
pub struct WireLog {
    out: Arc<Mutex<BufWriter<File>>>,
    t0: Instant,
}
impl WireLog {
    pub fn create(path: &Path, t0: Instant) -> std::io::Result<WireLog> {
        Ok(WireLog { out: Arc::new(Mutex::new(BufWriter::new(File::create(path)?))), t0 })
    }
    pub fn line(&self, worker: WorkerId, dir: &str, what: &str) {
        let ms = self.t0.elapsed().as_secs_f64() * 1000.0;
        let mut out = self.out.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writeln!(out, "{ms:.3} w{worker} {dir} {what}");
    }
    pub fn flush(&self) {
        let _ = self.out.lock().unwrap_or_else(PoisonError::into_inner).flush();
    }
}
pub fn cut<T: serde::Serialize>(v: &T) -> String {
    fn walk(v: Value) -> Value {
        match v {
            Value::Bytes(b) if b.len() > CUT => {
                let head: String = b[..16].iter().map(|x| format!("{x:02x}")).collect();
                Value::Text(format!("<{} bytes h'{head}…'>", b.len()))
            }
            Value::Array(a) => Value::Array(a.into_iter().map(walk).collect()),
            Value::Map(m) => Value::Map(m.into_iter().map(|(k, v)| (walk(k), walk(v))).collect()),
            Value::Tag(t, v) => Value::Tag(t, Box::new(walk(*v))),
            other => other,
        }
    }
    match Value::serialized(v) {
        Ok(v) => wire::diag::diagnostic(&walk(v)),
        Err(e) => format!("<unencodable: {e}>"),
    }
}
#[derive(Debug)]
pub struct PoolSession {
    pool: ClientPool,
    worker: WorkerId,
    deadline: Option<Instant>,
    log: WireLog,
    record: Record,
}
pub type Record = Arc<Mutex<Vec<history::Mop>>>;
impl PoolSession {
    #[must_use]
    pub fn new(
        pool: ClientPool,
        worker: WorkerId,
        deadline: Option<Instant>,
        log: WireLog,
        record: Record,
    ) -> Self {
        PoolSession { pool, worker, deadline, log, record }
    }
}
impl Session for PoolSession {
    fn record(&mut self, mop: &history::Mop) {
        self.record.lock().unwrap_or_else(PoisonError::into_inner).push(mop.clone());
    }
    fn truncate_record(&mut self, len: usize) {
        self.record.lock().unwrap_or_else(PoisonError::into_inner).truncate(len);
    }
    fn after(&self, d: Duration) -> impl Future<Output = ()> + Send + 'static {
        tokio::time::sleep(d)
    }
    async fn call(&mut self, op: Op) -> Result<Outcome, SessionError> {
        let within = match self.deadline {
            Some(d) => d.saturating_duration_since(Instant::now()) + Duration::from_secs(1),
            None => Duration::from_secs(3600),
        };
        self.log.line(self.worker, ">", &cut(&op));
        let r = self.pool.call(self.worker, op, within).await;
        match &r {
            Ok(o) => self.log.line(self.worker, "<", &cut(o)),
            Err(e) => self.log.line(self.worker, "!", &e.to_string()),
        }
        match r {
            Ok(o) => Ok(o),
            Err(CallError::Deadline { .. }) => Err(SessionError::Abandoned),
            Err(e) if e.sent() => Err(SessionError::Lost { detail: e.to_string() }),
            Err(e) => Ok(Outcome::Err(Refusal::definite(NOT_SERVING, e.to_string()))),
        }
    }
}
