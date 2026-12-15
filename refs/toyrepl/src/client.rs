use crate::core::{Change, Cmd, Request, Response};
use crate::server::{ClientLine, ReplyLine};
use driver::wire::{
    Capabilities, Certainty, ControlKind, Endpoint, FileClassSpec, Hello, Init, OpKind, Refusal,
    Role, Value,
};
use driver::{Backend, Context, OpenError, Refusals, Session, Store, buggify};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::Duration;
use types::{
    Contract, Damage, FaultClass, Model, Scope, SessionId, Survival, SurvivalClause, TimestampOrder,
};
pub const DEFECTS: [&str; 10] = [
    "ack-before-replicate",
    "read-from-follower",
    "lease-ignores-clock",
    "skip-fsync",
    "forget-on-rejoin",
    "secret-retry",
    "block-forever",
    "refuse-on-relaunch",
    "skip-crc",
    "accept-gap",
];
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const HOPS: usize = 8;
const CHANGE_TIMEOUT: Duration = Duration::from_secs(20);
const CHANGE_RETRY: Duration = Duration::from_millis(50);
fn opt<'a>(init: &'a Init, key: &str) -> Option<&'a Value> {
    init.engine.as_map()?.iter().find(|(k, _)| k.as_text() == Some(key)).map(|(_, v)| v)
}
fn clause(fault: FaultClass, scope: Scope, level: Survival) -> SurvivalClause {
    SurvivalClause { fault, scope, level, may_refuse_open: false }
}
pub fn contract(sync_always: bool) -> Contract {
    let mut survival = vec![
        clause(FaultClass::Kill, Scope::All, Survival::Synced),
        clause(FaultClass::Pause, Scope::All, Survival::Synced),
        clause(FaultClass::Partition, Scope::All, Survival::Synced),
        clause(FaultClass::ClockJump, Scope::All, Survival::Synced),
    ];
    let damage = if sync_always {
        vec![(Damage::BitFlip, types::Response::Repair), (Damage::Torn, types::Response::Repair)]
    } else {
        Vec::new()
    };
    if sync_always {
        survival.push(clause(FaultClass::PowerLoss, Scope::All, Survival::Synced));
    } else {
        survival.push(clause(FaultClass::PowerLoss, Scope::Minority, Survival::Synced));
        survival.push(clause(FaultClass::PowerLoss, Scope::All, Survival::Nothing));
    }
    Contract {
        consistency: vec![("autocommit".into(), Model::Linearizable)],
        survival,
        damage,
        timestamps: TimestampOrder::None,
        ..Contract::default()
    }
}
fn refusals() -> Refusals {
    Refusals::new().definite("Unavailable").indefinite("Unknown")
}
pub struct Client;
impl Backend for Client {
    type Store = Remote;
    fn hello(&mut self, init: &Init) -> Result<Hello, String> {
        let sync_always = opt(init, "sync").and_then(Value::as_text).is_none_or(|s| s == "always");
        Ok(Hello {
            product: "toyrepl".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            capabilities: Capabilities {
                ops: [OpKind::Get, OpKind::Put, OpKind::Cas, OpKind::Delete].into_iter().collect(),
                autocommit: [OpKind::Get, OpKind::Put, OpKind::Cas, OpKind::Delete]
                    .into_iter()
                    .collect(),
                modes: Default::default(),
                controls: [
                    ControlKind::Status,
                    ControlKind::Join,
                    ControlKind::Leave,
                    ControlKind::Endpoints,
                ]
                .into_iter()
                .collect(),
            },
            contract: contract(sync_always),
            refusals: refusals().specs(),
            buggify: DEFECTS.iter().map(ToString::to_string).collect(),
            file_classes: ["log", "hard"]
                .into_iter()
                .map(|c| FileClassSpec { class: types::FileClass(c.into()), glob: c.into() })
                .collect(),
            ..Hello::default()
        })
    }
    fn open(&mut self, init: &Init, ctx: &Context) -> Result<Remote, OpenError> {
        if init.role != Role::Client {
            return Err(OpenError::Failed("toyrepl's driver is a client driver".into()));
        }
        let timeout = opt(init, "request_timeout_ms")
            .and_then(Value::as_integer)
            .and_then(|v| u64::try_from(v).ok())
            .map_or(REQUEST_TIMEOUT, Duration::from_millis);
        let first = init.endpoints.first().map_or(0, |e| e.node.0);
        let n = u64::try_from(init.endpoints.len().max(1)).unwrap_or(1);
        let home = usize::try_from(init.seed % n)
            .ok()
            .and_then(|i| init.endpoints.get(i))
            .map_or(first, |e| e.node.0);
        Ok(Remote {
            home,
            endpoints: RwLock::new(endpoints(&init.endpoints)),
            primary: AtomicU32::new(first),
            noted: Mutex::new(Leadership::default()),
            ctx: ctx.clone(),
            timeout,
            next_req: AtomicU64::new(1),
        })
    }
}
pub struct Remote {
    home: u32,
    endpoints: RwLock<BTreeMap<u32, String>>,
    primary: AtomicU32,
    noted: Mutex<Leadership>,
    ctx: Context,
    timeout: Duration,
    next_req: AtomicU64,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Leadership {
    noted: Option<(u32, u64)>,
}
impl Leadership {
    fn learn(&mut self, primary: u32, term: u64) -> bool {
        let news = match self.noted {
            None => true,
            Some((p, t)) => term > t || (term == t && primary != p),
        };
        if news {
            self.noted = Some((primary, term));
        }
        news
    }
}
enum Attempt {
    Answered(ReplyLine),
    Unreached,
    Lost,
}
impl Remote {
    fn nodes(&self) -> BTreeMap<u32, String> {
        self.endpoints.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
    fn ask(&self, node: u32, op: &Request) -> Attempt {
        let Some(addr) = self.nodes().get(&node).and_then(|a| a.parse().ok()) else {
            return Attempt::Unreached;
        };
        let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
            return Attempt::Unreached;
        };
        let _ = s.set_nodelay(true);
        let blocking = buggify!("block-forever");
        let _ = s.set_read_timeout(if blocking { None } else { Some(self.timeout) });
        let req = self.next_req.fetch_add(1, Ordering::Relaxed);
        let Ok(line) = serde_json::to_string(&ClientLine { req, op: op.clone() }) else {
            return Attempt::Unreached;
        };
        if writeln!(s, "client").is_err() {
            return Attempt::Unreached;
        }
        if writeln!(s, "{line}").is_err() {
            return Attempt::Lost;
        }
        let mut reply = String::new();
        match BufReader::new(&s).read_line(&mut reply) {
            Ok(n) if n > 0 => match serde_json::from_str::<ReplyLine>(&reply) {
                Ok(r) if r.req == req => Attempt::Answered(r),
                _ => Attempt::Lost,
            },
            _ => Attempt::Lost,
        }
    }
    fn note(&self, primary: Option<u32>, term: u64) {
        let Some(p) = primary else { return };
        self.primary.store(p, Ordering::Relaxed);
        let mut noted = self.noted.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if noted.learn(p, term) {
            self.ctx.note(
                "leader",
                Value::Map(vec![
                    (Value::Text("node".into()), Value::Integer(p.into())),
                    (Value::Text("term".into()), Value::Integer(term.into())),
                ]),
            );
        }
    }
    fn call(&self, op: &Request) -> Result<Response, Refusal> {
        let order: Vec<u32> = self.nodes().keys().copied().collect();
        let mut target = self.primary.load(Ordering::Relaxed);
        let mut tried = 0usize;
        loop {
            if tried >= HOPS {
                return Err(Refusal {
                    name: "Unavailable".into(),
                    certainty: Certainty::Definite,
                    detail: "no primary answered".into(),
                });
            }
            tried += 1;
            match self.ask(target, op) {
                Attempt::Answered(r) => {
                    self.note(r.primary, r.term);
                    match r.response {
                        Response::NotPrimary { hint } => {
                            target = hint
                                .filter(|h| *h != target)
                                .unwrap_or_else(|| next(&order, target));
                        }
                        Response::Unknown => {
                            return Err(Refusal {
                                name: "Unknown".into(),
                                certainty: Certainty::Indefinite,
                                detail: "the primary lost its office".into(),
                            });
                        }
                        other => return Ok(other),
                    }
                }
                Attempt::Unreached => target = next(&order, target),
                Attempt::Lost => {
                    self.primary.store(next(&order, target), Ordering::Relaxed);
                    return Err(Refusal {
                        name: "Unknown".into(),
                        certainty: Certainty::Indefinite,
                        detail: format!("no answer from node {target}"),
                    });
                }
            }
        }
    }
    fn write(&self, cmd: Cmd) -> Result<Response, Refusal> {
        let op = Request::Write(cmd);
        match self.call(&op) {
            Err(r) if r.certainty == Certainty::Indefinite && buggify!("secret-retry") => {
                self.call(&op)
            }
            r => r,
        }
    }
}
fn next(order: &[u32], after: u32) -> u32 {
    order.iter().copied().find(|&n| n > after).or_else(|| order.first().copied()).unwrap_or(after)
}
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
fn value_from_store(s: &str) -> Vec<u8> {
    let hex = s.len().is_multiple_of(2)
        && s.is_ascii()
        && (0..s.len()).step_by(2).all(|i| u8::from_str_radix(&s[i..i + 2], 16).is_ok());
    if !hex {
        return s.as_bytes().to_vec();
    }
    (0..s.len()).step_by(2).filter_map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}
impl Store for Remote {
    type Session<'s> = RemoteSession<'s>;
    fn session(&self, _id: SessionId) -> RemoteSession<'_> {
        RemoteSession { store: self }
    }
    fn status(&self) -> Result<Value, Refusal> {
        let serving: Vec<Value> = self
            .nodes()
            .keys()
            .filter(|&&n| {
                matches!(self.ask(n, &Request::Get { key: String::new() }), Attempt::Answered(_))
            })
            .map(|&n| Value::Integer(n.into()))
            .collect();
        Ok(Value::Map(vec![
            (Value::Text("serving".into()), Value::Array(serving)),
            (
                Value::Text("primary".into()),
                Value::Integer(self.primary.load(Ordering::Relaxed).into()),
            ),
        ]))
    }
    fn join(&self, node: types::NodeId) -> Result<(), Refusal> {
        let addr = self.nodes().get(&node.0).cloned().ok_or_else(|| Refusal {
            name: "Unavailable".into(),
            certainty: Certainty::Definite,
            detail: format!("no endpoint for node {node}: `endpoints` names it first"),
        })?;
        self.change(&Change::Add { id: node.0, addr })
    }
    fn leave(&self, node: types::NodeId) -> Result<(), Refusal> {
        self.change(&Change::Remove { id: node.0 })
    }
    fn endpoints(&self, given: &[Endpoint]) -> Result<(), Refusal> {
        *self.endpoints.write().unwrap_or_else(std::sync::PoisonError::into_inner) =
            endpoints(given);
        Ok(())
    }
}
impl Remote {
    fn change(&self, change: &Change) -> Result<(), Refusal> {
        let op = Request::Change(change.clone());
        let start = std::time::Instant::now();
        loop {
            let last = match self.call(&op) {
                Ok(Response::Done) => return Ok(()),
                Ok(Response::Refused { why }) => {
                    return Err(Refusal {
                        name: "Unavailable".into(),
                        certainty: Certainty::Definite,
                        detail: why,
                    });
                }
                Ok(other) => format!("{other:?}"),
                Err(r) => r.detail,
            };
            if start.elapsed() >= CHANGE_TIMEOUT {
                return Err(Refusal {
                    name: "Unavailable".into(),
                    certainty: Certainty::Indefinite,
                    detail: format!("the change {change:?} was not done: {last}"),
                });
            }
            std::thread::sleep(CHANGE_RETRY);
        }
    }
}
pub struct RemoteSession<'s> {
    store: &'s Remote,
}
impl Session for RemoteSession<'_> {
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, Refusal> {
        let op = Request::Get { key: hex(key) };
        if buggify!("read-from-follower") {
            return match self.store.ask(self.store.home, &op) {
                Attempt::Answered(ReplyLine { response: Response::Value { value }, .. }) => {
                    Ok(value.as_deref().map(value_from_store))
                }
                _ => Err(Refusal {
                    name: "Unavailable".into(),
                    certainty: Certainty::Definite,
                    detail: "the home node did not answer the read".into(),
                }),
            };
        }
        match self.store.call(&op)? {
            Response::Value { value } => Ok(value.as_deref().map(value_from_store)),
            r => Err(Refusal {
                name: "Unknown".into(),
                certainty: Certainty::Indefinite,
                detail: format!("{r:?}"),
            }),
        }
    }
    fn put(&mut self, key: &[u8], value: &[u8]) -> Result<Option<u64>, Refusal> {
        match self.store.write(Cmd::Put { key: hex(key), value: hex(value) })? {
            Response::Done => Ok(None),
            r => Err(Refusal {
                name: "Unknown".into(),
                certainty: Certainty::Indefinite,
                detail: format!("{r:?}"),
            }),
        }
    }
    fn cas(
        &mut self,
        key: &[u8],
        expected: Option<&[u8]>,
        value: Option<&[u8]>,
    ) -> Result<Option<u64>, Refusal> {
        let cmd = Cmd::Cas { key: hex(key), expected: expected.map(hex), value: value.map(hex) };
        match self.store.write(cmd)? {
            Response::Done => Ok(None),
            Response::Mismatch { .. } => Err(Refusal::mismatch("the key holds another value")),
            r => Err(Refusal {
                name: "Unknown".into(),
                certainty: Certainty::Indefinite,
                detail: format!("{r:?}"),
            }),
        }
    }
    fn delete(&mut self, key: &[u8]) -> Result<Option<u64>, Refusal> {
        match self.store.write(Cmd::Delete { key: hex(key) })? {
            Response::Done => Ok(None),
            r => Err(Refusal {
                name: "Unknown".into(),
                certainty: Certainty::Indefinite,
                detail: format!("{r:?}"),
            }),
        }
    }
}
#[must_use]
pub fn endpoints(e: &[Endpoint]) -> BTreeMap<u32, String> {
    e.iter().map(|e| (e.node.0, e.addr.clone())).collect()
}
