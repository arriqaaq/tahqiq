use driver::wire::{Capabilities, Certainty, Hello, Init, OpKind, Refusal, Value};
use driver::{Backend, Context, OpenError, Refusals, Session, Store};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;
use types::{
    Contract, FaultClass, Model, Scope, SessionId, Survival, SurvivalClause, TimestampOrder,
};
const DEFECTS: [&str; 2] = ["ack-before-sync", "skip-fsync"];
fn main() {
    driver::serve(Fixture);
}
fn opt<'a>(init: &'a Init, key: &str) -> Option<&'a Value> {
    init.engine.as_map()?.iter().find(|(k, _)| k.as_text() == Some(key)).map(|(_, v)| v)
}
fn text<'a>(init: &'a Init, key: &str) -> Option<&'a str> {
    opt(init, key).and_then(Value::as_text)
}
fn kill(level: Survival) -> SurvivalClause {
    SurvivalClause { fault: FaultClass::Kill, scope: Scope::One, level, may_refuse_open: false }
}
fn refusals() -> Refusals {
    Refusals::new()
        .definite("Conflict")
        .definite("LogCorrupt")
        .restarting("LogPoisoned", Certainty::Definite)
}
struct Fixture;
impl Backend for Fixture {
    type Store = Mem;
    fn hello(&mut self, init: &Init) -> Result<Hello, String> {
        if text(init, "hang") == Some("hello") {
            loop {
                std::thread::park();
            }
        }
        let mut contract = Contract {
            consistency: vec![("rw".into(), Model::Serializable)],
            survival: vec![kill(Survival::Synced)],
            timestamps: TimestampOrder::None,
            ..Contract::default()
        };
        match text(init, "contract") {
            Some("weak") => contract.survival = vec![kill(Survival::Prefix)],
            Some("strong") => {
                contract.consistency = vec![("rw".into(), Model::StrictSerializable)];
                contract.survival.push(SurvivalClause {
                    fault: FaultClass::PowerLoss,
                    scope: Scope::One,
                    level: Survival::Synced,
                    may_refuse_open: false,
                });
            }
            _ => {}
        }
        let omit = text(init, "omit_buggify");
        Ok(Hello {
            product: "fixture".into(),
            version: "0".into(),
            capabilities: Capabilities {
                ops: [OpKind::Begin, OpKind::Commit, OpKind::Abort, OpKind::Get, OpKind::Put]
                    .into_iter()
                    .collect(),
                autocommit: [OpKind::Get, OpKind::Put].into_iter().collect(),
                modes: ["rw".to_string()].into_iter().collect(),
                controls: Default::default(),
            },
            contract,
            refusals: refusals().specs(),
            can_abandon: opt(init, "can_abandon").and_then(Value::as_bool).unwrap_or(true),
            buggify: DEFECTS
                .iter()
                .filter(|d| Some(**d) != omit)
                .map(ToString::to_string)
                .collect(),
            ..Hello::default()
        })
    }
    fn open(&mut self, init: &Init, ctx: &Context) -> Result<Mem, OpenError> {
        if let Some(ms) = opt(init, "open_delay_ms").and_then(Value::as_integer) {
            std::thread::sleep(Duration::from_millis(u64::try_from(ms).unwrap_or(0)));
        }
        if text(init, "hang") == Some("open") {
            loop {
                std::thread::park();
            }
        }
        match text(init, "open") {
            Some("refuse") => {
                return Err(OpenError::Refused { name: "LogCorrupt".into(), detail: "crc".into() });
            }
            Some("fail") => return Err(OpenError::Failed("bad options".into())),
            Some("abort") => panic!("asked to abort while opening"),
            Some("print") => {
                println!("opening the store");
            }
            _ => {}
        }
        Ok(Mem { data: Mutex::new(BTreeMap::new()), ctx: ctx.clone() })
    }
}
struct Mem {
    data: Mutex<BTreeMap<Vec<u8>, Vec<u8>>>,
    ctx: Context,
}
impl Store for Mem {
    type Session<'s> = MemSession<'s>;
    fn session(&self, _id: SessionId) -> MemSession<'_> {
        MemSession { store: self, txn: None }
    }
}
struct MemSession<'s> {
    store: &'s Mem,
    txn: Option<BTreeMap<Vec<u8>, Vec<u8>>>,
}
impl MemSession<'_> {
    fn data(&self) -> std::sync::MutexGuard<'_, BTreeMap<Vec<u8>, Vec<u8>>> {
        self.store.data.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
impl Session for MemSession<'_> {
    fn begin(&mut self, _write: bool, _mode: &str) -> Result<(), Refusal> {
        self.txn = Some(BTreeMap::new());
        Ok(())
    }
    fn commit(&mut self) -> Result<Option<u64>, Refusal> {
        let writes = self.txn.take().unwrap_or_default();
        self.data().extend(writes);
        Ok(None)
    }
    fn abort(&mut self) -> Result<(), Refusal> {
        self.txn = None;
        Ok(())
    }
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, Refusal> {
        let k = String::from_utf8_lossy(key).into_owned();
        if k == "stall" || k.starts_with("stall:") || k.starts_with("stall-until:") {
            self.store.ctx.note("stalling", Value::Null);
        }
        match k.split_once(':') {
            Some(("stall", ms)) => {
                std::thread::sleep(Duration::from_millis(ms.parse().unwrap_or(0)));
            }
            Some(("stall-until", path)) => {
                while !std::path::Path::new(path).exists() {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            Some(("exit", code)) => std::process::exit(code.parse().unwrap_or(1)),
            _ => {}
        }
        match k.as_str() {
            "stall" => loop {
                std::thread::park();
            },
            "print" => {
                println!("a stray line on stdout");
            }
            "abort" => panic!("asked to abort"),
            "restart" => self.store.ctx.restart("asked to restart"),
            "poisoned" => return Err(self.store.ctx.refuse("LogPoisoned", "asked")),
            "pid" => return Ok(Some(std::process::id().to_string().into_bytes())),
            _ => {}
        }
        if let Some(v) = self.txn.as_ref().and_then(|t| t.get(key)) {
            return Ok(Some(v.clone()));
        }
        Ok(self.data().get(key).cloned())
    }
    fn put(&mut self, key: &[u8], value: &[u8]) -> Result<Option<u64>, Refusal> {
        match &mut self.txn {
            Some(t) => {
                t.insert(key.to_vec(), value.to_vec());
            }
            None => {
                self.data().insert(key.to_vec(), value.to_vec());
            }
        }
        Ok(None)
    }
}
