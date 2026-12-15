use driver::wire::{
    Answer, Capabilities, Certainty, Control, ControlKind, Decoder, Down, Hello, Op, OpKind,
    Outcome, Refusal, RefusalSpec, Up, Value, encode, names,
};
use driver::{ScanRequest, VerifyRequest};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use types::{Contract, Model};
const DEFECTS: [&str; 2] = ["alpha", "beta"];
type Map = BTreeMap<Vec<u8>, Vec<u8>>;
struct Txn {
    base: Map,
    writes: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    write: bool,
}
impl Txn {
    fn view(&self, latest: Option<&Map>) -> Map {
        let mut m = latest.unwrap_or(&self.base).clone();
        for (k, v) in &self.writes {
            match v {
                Some(v) => m.insert(k.clone(), v.clone()),
                None => m.remove(k),
            };
        }
        m
    }
}
#[derive(Default)]
struct Sess {
    txn: Option<Txn>,
    waiting: Option<(u64, bool)>,
}
struct Hand {
    mode: String,
    hello: Hello,
    data: Map,
    version: u64,
    sessions: Vec<Sess>,
    lock: Option<usize>,
    queue: VecDeque<usize>,
    first_call: bool,
    busy_done: bool,
}
fn send(msg: &Up) {
    let frame = encode(msg).unwrap_or_default();
    let mut out = std::io::stdout().lock();
    if out.write_all(&frame).and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}
fn send_value(v: &Value) {
    let frame = encode(v).unwrap_or_default();
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(&frame).and_then(|()| out.flush());
}
fn reply(id: u64, outcome: Outcome) {
    send(&Up::Reply { id, outcome });
}
fn fail(msg: String) -> ! {
    send(&Up::Failed { msg });
    std::process::exit(1);
}
struct Input {
    decoder: Decoder<Down>,
    buf: Vec<u8>,
}
impl Input {
    fn next(&mut self) -> Down {
        loop {
            match self.decoder.next_message() {
                Ok(Some(m)) => return m,
                Ok(None) => {}
                Err(e) => fail(format!("undecodable: {e}")),
            }
            match std::io::stdin().read(&mut self.buf) {
                Ok(0) | Err(_) => std::process::exit(0),
                Ok(n) => self.decoder.feed(&self.buf[..n]),
            }
        }
    }
}
fn main() {
    let mut input = Input { decoder: Decoder::new(), buf: vec![0; 1 << 16] };
    let Down::Init(init) = input.next() else { fail("init-first: not init".into()) };
    let mode = init
        .engine
        .as_map()
        .and_then(|m| m.iter().find(|(k, _)| k.as_text() == Some("break")))
        .and_then(|(_, v)| v.as_text())
        .unwrap_or("")
        .to_string();
    if init.wire.major != driver::wire::CURRENT.major {
        fail(format!(
            "version: the harness speaks {}, this driver speaks {}",
            init.wire,
            driver::wire::CURRENT
        ));
    }
    if mode != "accept-unknown-buggify"
        && let Some(name) = init.buggify.keys().find(|n| !DEFECTS.contains(&n.as_str()))
    {
        fail(format!("hello-buggify-known: {name:?} is not a planted defect of this driver"));
    }
    let hello = hello(&mode);
    if mode == "hello-missing-field" {
        let Ok(Value::Map(entries)) = Value::serialized(&Up::Hello(Box::new(hello.clone()))) else {
            fail("cannot encode hello".into())
        };
        let entries =
            entries.into_iter().filter(|(k, _)| k.as_text() != Some("capabilities")).collect();
        send_value(&Value::Map(entries));
    } else {
        send(&Up::Hello(Box::new(hello.clone())));
    }
    match input.next() {
        Down::Control { action: Control::Open, .. } => send(&Up::Ready),
        _ => fail("hello-before-open: not open".into()),
    }
    let sessions = (0..init.sessions.max(1)).map(|_| Sess::default()).collect();
    let mut hand = Hand {
        mode,
        hello,
        data: Map::new(),
        version: 0,
        sessions,
        lock: None,
        queue: VecDeque::new(),
        first_call: true,
        busy_done: false,
    };
    loop {
        match input.next() {
            Down::Call { id, session, op } => {
                hand.call(id, session.0 as usize, &op, &mut input);
            }
            Down::Control { id, action } => hand.control(id, &action),
            Down::Abandon { session } => hand.abandon(session.0 as usize),
            Down::Init(_) => fail("init-first: a second init".into()),
        }
    }
}
fn hello(mode: &str) -> Hello {
    let mut buggify: Vec<String> = DEFECTS.iter().map(ToString::to_string).collect();
    if mode == "unsorted-buggify" {
        buggify.reverse();
    }
    Hello {
        pid: std::process::id(),
        product: "hand".into(),
        version: "0".into(),
        capabilities: Capabilities {
            ops: [
                OpKind::Begin,
                OpKind::Commit,
                OpKind::Abort,
                OpKind::Get,
                OpKind::Put,
                OpKind::Scan,
            ]
            .into_iter()
            .collect(),
            autocommit: [OpKind::Get, OpKind::Put, OpKind::Scan].into_iter().collect(),
            modes: ["rw".to_string()].into_iter().collect(),
            controls: [ControlKind::Verify].into_iter().collect(),
        },
        contract: Contract {
            consistency: vec![
                ("autocommit".into(), Model::Serializable),
                ("rw".into(), Model::Serializable),
            ],
            ..Contract::default()
        },
        refusals: vec![RefusalSpec {
            name: "Busy".into(),
            certainty: Certainty::Indefinite,
            restart: false,
        }],
        can_abandon: true,
        buggify,
        ..Hello::default()
    }
}
impl Hand {
    fn call(&mut self, id: u64, s: usize, op: &Op, input: &mut Input) {
        if std::mem::replace(&mut self.first_call, false) {
            match self.mode.as_str() {
                "wrong-id" => {
                    reply(id + 1000, Outcome::ok(Answer::Value { value: None }));
                    return;
                }
                "reply-after-restart" => {
                    send(&Up::Restart { reason: "asked to".into() });
                    reply(id, Outcome::ok(Answer::Value { value: None }));
                    loop {
                        let _ = input.next();
                    }
                }
                _ => {}
            }
        }
        if s >= self.sessions.len() {
            return reply(id, Outcome::Err(Refusal::bad_call("no such session")));
        }
        if self.sessions[s].waiting.is_some_and(|(_, abandoned)| !abandoned) {
            return reply(id, Outcome::Err(Refusal::bad_call("a call is outstanding")));
        }
        let in_txn = self.sessions[s].txn.is_some();
        match self.hello.capabilities.admits(op, in_txn) {
            Err(r) if r.name == names::NOT_SUPPORTED && self.mode == "serve-undeclared" => {
                reply(id, Outcome::ok(served_anyway(op, in_txn)));
            }
            Err(r) => reply(id, Outcome::Err(r)),
            Ok(()) => self.serve(id, s, op),
        }
    }
    fn serve(&mut self, id: u64, s: usize, op: &Op) {
        let answer = match op {
            Op::Begin { write, .. } => {
                if *write && self.lock.is_some_and(|holder| holder != s) {
                    self.sessions[s].waiting = Some((id, false));
                    self.queue.push_back(s);
                    return;
                }
                self.start(s, *write);
                Answer::Done
            }
            Op::Commit => {
                let txn = self.sessions[s].txn.take();
                self.release(s);
                let Some(txn) = txn else {
                    return reply(id, Outcome::Err(Refusal::bad_call("no transaction")));
                };
                if txn.writes.is_empty() {
                    Answer::Committed { commit_version: None }
                } else {
                    self.data = txn.view(Some(&self.data));
                    self.version += 1;
                    Answer::Committed { commit_version: Some(self.version) }
                }
            }
            Op::Abort => {
                self.sessions[s].txn = None;
                self.release(s);
                Answer::Done
            }
            Op::Get { key } => {
                let value = match &self.sessions[s].txn {
                    Some(t) => t.view(None).get(key.as_slice()).cloned(),
                    None => self.data.get(key.as_slice()).cloned(),
                };
                Answer::Value { value: value.map(Into::into) }
            }
            Op::Put { key, value } => {
                if self.mode == "definite-busy" && !std::mem::replace(&mut self.busy_done, true) {
                    return reply(id, Outcome::Err(Refusal::definite("Busy", "planted")));
                }
                match &mut self.sessions[s].txn {
                    Some(t) if !t.write => {
                        return reply(id, Outcome::Err(Refusal::bad_call("read-only")));
                    }
                    Some(t) => {
                        t.writes.insert(key.to_vec(), Some(value.to_vec()));
                        Answer::Done
                    }
                    None => {
                        self.data.insert(key.to_vec(), value.to_vec());
                        self.version += 1;
                        Answer::Committed { commit_version: Some(self.version) }
                    }
                }
            }
            Op::Scan { .. } => {
                let Some(req) = ScanRequest::from_op(op) else {
                    return reply(id, Outcome::Err(Refusal::bad_call("not a scan")));
                };
                let latest = (self.mode == "scan-latest").then_some(&self.data);
                let page = match &self.sessions[s].txn {
                    Some(t) => req.page_of_map(&t.view(latest)),
                    None => req.page_of_map(&self.data),
                };
                page.into()
            }
            other => served_anyway(other, self.sessions[s].txn.is_some()),
        };
        reply(id, Outcome::ok(answer));
    }
    fn start(&mut self, s: usize, write: bool) {
        self.sessions[s].txn =
            Some(Txn { base: self.data.clone(), writes: BTreeMap::new(), write });
        if write {
            self.lock = Some(s);
        }
    }
    fn release(&mut self, s: usize) {
        if self.lock != Some(s) {
            return;
        }
        self.lock = None;
        while self.lock.is_none() {
            let Some(next) = self.queue.pop_front() else { return };
            if let Some((id, _)) = self.sessions[next].waiting.take() {
                self.start(next, true);
                reply(id, Outcome::ok(Answer::Done));
            }
        }
    }
    fn control(&mut self, id: u64, action: &Control) {
        match action {
            Control::Shutdown => {
                reply(id, Outcome::ok(Answer::Done));
                if self.mode == "no-exit-after-shutdown" {
                    loop {
                        std::thread::park();
                    }
                }
                std::process::exit(0);
            }
            Control::Verify { page, after } => {
                let req = VerifyRequest { page: (*page).max(1), after: after.clone() };
                reply(id, Outcome::ok(req.page_of_map(&self.data).into()));
            }
            Control::Open => {
                reply(id, Outcome::Err(Refusal::bad_call("open sent twice")));
            }
            other => {
                reply(id, Outcome::Err(Refusal::not_supported(format!("{:?}", other.kind()))));
            }
        }
    }
    fn abandon(&mut self, s: usize) {
        if s >= self.sessions.len() {
            return;
        }
        if let Some((id, _)) = self.sessions[s].waiting {
            if self.mode == "reply-abandoned" {
                self.sessions[s].waiting = Some((id, true));
            } else {
                self.sessions[s].waiting = None;
                self.queue.retain(|&q| q != s);
            }
        }
        self.sessions[s].txn = None;
        self.release(s);
    }
}
fn served_anyway(op: &Op, in_txn: bool) -> Answer {
    let written = if in_txn { Answer::Done } else { Answer::Committed { commit_version: None } };
    match op {
        Op::Begin { .. } | Op::Abort | Op::Savepoint | Op::RollbackTo | Op::Release => Answer::Done,
        Op::Commit | Op::AwaitAck { .. } => Answer::Committed { commit_version: None },
        Op::Publish => Answer::Ticket { ticket: 1 },
        Op::Get { .. } | Op::GetLocked { .. } | Op::GetAt { .. } => Answer::Value { value: None },
        Op::GetMany { keys } => Answer::Values { values: vec![None; keys.len()] },
        Op::Put { .. }
        | Op::Insert { .. }
        | Op::Cas { .. }
        | Op::Delete { .. }
        | Op::DeleteRange { .. } => written,
        Op::Scan { .. } => Answer::Page { rows: Vec::new(), next: None },
        Op::Count { .. } => Answer::Count { count: 0 },
        Op::Timestamp => Answer::Timestamp { value: 1 },
    }
}
