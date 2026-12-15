use driver::wire::{
    Capabilities, Certainty, ControlKind, Endpoint, Hello, Init, OpKind, Refusal, Role, Value,
};
use driver::{Backend, Context, OpenError, Refusals, Session, Store};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::Mutex;
use std::time::Duration;
use types::{NodeId, SessionId};
fn main() {
    driver::serve(Client);
}
fn opt<'a>(init: &'a Init, key: &str) -> Option<&'a Value> {
    init.engine.as_map()?.iter().find(|(k, _)| k.as_text() == Some(key)).map(|(_, v)| v)
}
fn refusals() -> Refusals {
    Refusals::new().indefinite("Unavailable").definite("CorruptLog")
}
struct Client;
impl Backend for Client {
    type Store = Remote;
    fn hello(&mut self, init: &Init) -> Result<Hello, String> {
        let membership = opt(init, "membership").and_then(Value::as_bool).unwrap_or(true);
        let mut controls: std::collections::BTreeSet<ControlKind> =
            [ControlKind::Status, ControlKind::Setup].into_iter().collect();
        if membership {
            controls.extend([ControlKind::Join, ControlKind::Leave, ControlKind::Endpoints]);
        }
        Ok(Hello {
            product: "cluster-fixture".into(),
            version: "0".into(),
            capabilities: Capabilities {
                ops: [OpKind::Get, OpKind::Put].into_iter().collect(),
                autocommit: [OpKind::Get, OpKind::Put].into_iter().collect(),
                modes: Default::default(),
                controls,
            },
            refusals: refusals().specs(),
            ..Hello::default()
        })
    }
    fn open(&mut self, init: &Init, _ctx: &Context) -> Result<Remote, OpenError> {
        if init.role != Role::Client {
            return Err(OpenError::Failed("a client driver only".into()));
        }
        Ok(Remote {
            endpoints: Mutex::new(init.endpoints.clone()),
            log: Mutex::new(Log::default()),
            die_on_leave: opt(init, "die_on_leave").and_then(Value::as_text).map(Into::into),
        })
    }
}
#[derive(Default)]
struct Log {
    setup: i64,
    joined: Vec<u32>,
    left: Vec<u32>,
}
struct Remote {
    endpoints: Mutex<Vec<Endpoint>>,
    log: Mutex<Log>,
    die_on_leave: Option<std::path::PathBuf>,
}
fn ask(addr: &str, line: &str) -> Option<String> {
    let sock = addr.parse().ok()?;
    let mut s = TcpStream::connect_timeout(&sock, Duration::from_secs(1)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    writeln!(s, "{line}").ok()?;
    let mut reply = String::new();
    BufReader::new(s).read_line(&mut reply).ok()?;
    Some(reply.trim_end().to_string())
}
impl Remote {
    fn call(&self, line: &str) -> Result<String, Refusal> {
        let endpoints = self.endpoints.lock().map_err(|_| unavailable("poisoned"))?.clone();
        for e in &endpoints {
            if let Some(r) = ask(&e.addr, line) {
                return Ok(r);
            }
        }
        Err(unavailable("no node answered"))
    }
}
fn unavailable(why: &str) -> Refusal {
    Refusal { name: "Unavailable".into(), certainty: Certainty::Indefinite, detail: why.into() }
}
fn ints(v: &[u32]) -> Value {
    Value::Array(v.iter().map(|&n| Value::Integer(n.into())).collect())
}
impl Store for Remote {
    type Session<'s> = RemoteSession<'s>;
    fn session(&self, _id: SessionId) -> RemoteSession<'_> {
        RemoteSession { store: self }
    }
    fn status(&self) -> Result<Value, Refusal> {
        let endpoints = self.endpoints.lock().map_err(|_| unavailable("poisoned"))?.clone();
        let serving: Vec<u32> = endpoints
            .iter()
            .filter(|e| ask(&e.addr, "PING").is_some_and(|r| r.starts_with("PONG")))
            .map(|e| e.node.0)
            .collect();
        let log = self.log.lock().map_err(|_| unavailable("poisoned"))?;
        Ok(Value::Map(vec![
            (Value::Text("serving".into()), ints(&serving)),
            (Value::Text("setup".into()), Value::Integer(log.setup.into())),
            (Value::Text("joined".into()), ints(&log.joined)),
            (Value::Text("left".into()), ints(&log.left)),
            (
                Value::Text("endpoints".into()),
                ints(&endpoints.iter().map(|e| e.node.0).collect::<Vec<_>>()),
            ),
        ]))
    }
    fn setup(&self) -> Result<(), Refusal> {
        self.log.lock().map_err(|_| unavailable("poisoned"))?.setup += 1;
        Ok(())
    }
    fn join(&self, node: NodeId) -> Result<(), Refusal> {
        self.log.lock().map_err(|_| unavailable("poisoned"))?.joined.push(node.0);
        Ok(())
    }
    fn leave(&self, node: NodeId) -> Result<(), Refusal> {
        if let Some(marker) = &self.die_on_leave
            && std::fs::OpenOptions::new().write(true).create_new(true).open(marker).is_ok()
        {
            std::process::exit(1);
        }
        self.log.lock().map_err(|_| unavailable("poisoned"))?.left.push(node.0);
        Ok(())
    }
    fn endpoints(&self, endpoints: &[Endpoint]) -> Result<(), Refusal> {
        *self.endpoints.lock().map_err(|_| unavailable("poisoned"))? = endpoints.to_vec();
        Ok(())
    }
}
struct RemoteSession<'s> {
    store: &'s Remote,
}
impl Session for RemoteSession<'_> {
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, Refusal> {
        let k = String::from_utf8_lossy(key);
        match self.store.call(&format!("GET {k}"))?.split_once(' ') {
            Some(("VAL", v)) => Ok(Some(v.as_bytes().to_vec())),
            _ => Ok(None),
        }
    }
    fn put(&mut self, key: &[u8], value: &[u8]) -> Result<Option<u64>, Refusal> {
        let (k, v) = (String::from_utf8_lossy(key), String::from_utf8_lossy(value));
        match self.store.call(&format!("PUT {k} {v}"))?.as_str() {
            "OK" => Ok(None),
            r => Err(unavailable(r)),
        }
    }
}
