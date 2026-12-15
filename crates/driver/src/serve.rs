use crate::context::{Ender, Mode, Out};
use crate::core::{Answered, Claim, Gate, Live, SessionSlot};
use crate::refusal::Policy;
use crate::sync::mpsc::{self, Receiver, Sender};
use crate::sync::{Arc, Mutex, lock};
use crate::{
    Backend, Buggify, Context, Exit, OpenError, ScanRequest, Session, Store, VerifyRequest,
};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::thread::{self, Scope};
use types::SessionId;
use wire::{
    Answer, CURRENT, Capabilities, Control, Decoder, Down, FrameError, Hello, Init, Op, OpKind,
    Outcome, Refusal, Up, VersionMismatch, decode, encode_into, names, peek_version, salvage_call,
};
pub fn serve<B: Backend>(backend: B) -> ! {
    assert::sink::start();
    abort_on_panic();
    let stdin = std::io::stdin();
    let exit = run(backend, stdin.lock(), std::io::stdout(), Mode::Process);
    assert::sink::finish();
    std::process::exit(exit.code())
}
pub fn serve_with<B: Backend>(backend: B, input: impl Read, output: impl Write + Send) -> Exit {
    run(backend, input, output, Mode::Return)
}
pub fn abort_on_panic() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        std::process::abort();
    }));
}
fn run<B: Backend>(backend: B, input: impl Read, output: impl Write + Send, mode: Mode) -> Exit {
    let (tx, rx) = mpsc::channel();
    let ender = Ender::new(tx, mode);
    thread::scope(|s| {
        thread::Builder::new()
            .name("tahqiq-writer".into())
            .spawn_scoped(s, move || write_loop(&rx, output))
            .expect("spawning the writer thread");
        let exit = converse(backend, &mut Input::new(input), &ender);
        ender.close();
        exit
    })
}
fn write_loop(rx: &Receiver<Out>, mut w: impl Write) {
    let mut gate = Gate::default();
    let mut buf = Vec::new();
    while let Ok(out) = rx.recv() {
        match out {
            Out::Close => break,
            Out::Flush(ack) => {
                let _ = w.flush();
                let _ = ack.send(());
            }
            Out::Msg(_) if !gate.admits() => {}
            Out::Msg(msg) => {
                buf.clear();
                if let Err(e) = encode_into(&msg, &mut buf) {
                    let Up::Reply { id, .. } = msg else {
                        eprintln!("tahqiq-driver: cannot send a message: {e}");
                        continue;
                    };
                    let detail = e.to_string();
                    let refusal = Refusal::indefinite(names::OVERSIZED, detail);
                    let fallback = Up::Reply { id, outcome: Outcome::Err(refusal) };
                    buf.clear();
                    if encode_into(&fallback, &mut buf).is_err() {
                        continue;
                    }
                }
                let written = w.write_all(&buf).and_then(|()| w.flush()).is_ok();
                gate.wrote(&msg, written);
            }
        }
    }
    let _ = w.flush();
}
enum Got {
    Msg(Down),
    Undecodable { payload: Vec<u8>, error: FrameError },
    Broken(FrameError),
    Eof,
}
struct Input<R> {
    r: R,
    decoder: Decoder<Down>,
    buf: Vec<u8>,
}
impl<R: Read> Input<R> {
    fn new(r: R) -> Input<R> {
        Input { r, decoder: Decoder::new(), buf: vec![0; 1 << 16] }
    }
    fn next(&mut self) -> Got {
        loop {
            match self.decoder.next_frame() {
                Ok(Some(payload)) => {
                    return match decode::<Down>(&payload) {
                        Ok(m) => Got::Msg(m),
                        Err(error) => Got::Undecodable { payload, error },
                    };
                }
                Ok(None) => {}
                Err(e) => return Got::Broken(e),
            }
            match self.r.read(&mut self.buf) {
                Ok(0) => {
                    if let Err(e) = self.decoder.finish() {
                        eprintln!("tahqiq-driver: input ended: {e}");
                    }
                    return Got::Eof;
                }
                Ok(n) => self.decoder.feed(&self.buf[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => {
                    eprintln!("tahqiq-driver: reading stdin: {e}");
                    return Got::Eof;
                }
            }
        }
    }
}
fn kind_of(m: &Down) -> &'static str {
    match m {
        Down::Init(_) => "init",
        Down::Call { .. } => "call",
        Down::Control { .. } => "control",
        Down::Abandon { .. } => "abandon",
    }
}
fn converse<B: Backend>(mut backend: B, input: &mut Input<impl Read>, ender: &Ender) -> Exit {
    let init = match input.next() {
        Got::Msg(Down::Init(init)) => init,
        Got::Msg(other) => {
            return ender.fail(format!("init-first: the first message is {}", kind_of(&other)));
        }
        Got::Undecodable { payload, error } => {
            return match peek_version(&payload) {
                Some(harness) if harness.major != CURRENT.major => {
                    ender.fail(format!("version: {}", VersionMismatch { harness, driver: CURRENT }))
                }
                _ => ender.fail(format!("init-first: {error}")),
            };
        }
        Got::Broken(e) => return ender.fail(format!("frame-size: {e}")),
        Got::Eof => return ender.end(Exit::EndOfInput),
    };
    if init.wire.major != CURRENT.major {
        let mismatch = VersionMismatch { harness: init.wire, driver: CURRENT };
        return ender.fail(format!("version: {mismatch}"));
    }
    let table = Arc::new(Buggify::new(init.seed, &init.buggify));
    crate::buggify::install(Arc::clone(&table));
    let mut hello = match backend.hello(&init) {
        Ok(h) => h,
        Err(msg) => return ender.fail(msg),
    };
    hello.wire = CURRENT;
    let speaking = wire::negotiate(init.wire, CURRENT).unwrap_or(init.wire);
    wire::downgrade(&mut hello.contract, speaking);
    hello.pid = std::process::id();
    hello.buggify.sort();
    hello.buggify.dedup();
    if let Some(unknown) = init.buggify.keys().find(|n| hello.buggify.binary_search(n).is_err()) {
        return ender.fail(format!(
            "hello-buggify-known: init enables the planted defect {unknown:?}, which this driver \
             does not know (it knows {:?})",
            hello.buggify
        ));
    }
    let ctx = Context::new(init.clone(), &hello, table, ender.clone());
    ender.send(Up::Hello(Box::new(hello.clone())));
    match input.next() {
        Got::Msg(Down::Control { action: Control::Open, .. }) => {}
        Got::Msg(other) => {
            return ender.fail(format!("hello-before-open: got {} before open", kind_of(&other)));
        }
        Got::Undecodable { error, .. } => {
            return ender.fail(format!("hello-before-open: {error}"));
        }
        Got::Broken(e) => return ender.fail(format!("frame-size: {e}")),
        Got::Eof => return ender.end(Exit::EndOfInput),
    }
    let store = match backend.open(&init, &ctx) {
        Ok(store) => store,
        Err(OpenError::Refused { name, detail }) => {
            return ender
                .announce(Exit::Refused { name: name.clone() }, Up::Refused { name, detail });
        }
        Err(OpenError::Failed(msg)) => return ender.fail(msg),
    };
    ender.send(Up::Ready);
    let served = thread::scope(|s| Server::new(&store, &init, &hello, &ctx).serve(s, input));
    match served {
        Served::Shutdown(id) => {
            let (outcome, _) =
                finish(&Policy::new(&hello), None, store.shutdown().map(|()| Answer::Done));
            ctx.reply(id, outcome);
            ctx.ender().end(Exit::Shutdown)
        }
        Served::Ended(exit) => ctx.ender().end(exit),
    }
}
enum Served {
    Shutdown(u64),
    Ended(Exit),
}
fn finish(
    policy: &Policy,
    op: Option<OpKind>,
    r: Result<Answer, Refusal>,
) -> (Outcome, Option<String>) {
    match r {
        Ok(answer) => (Outcome::ok(answer), None),
        Err(refusal) => {
            let (refusal, restart) = policy.apply(op, refusal);
            (Outcome::Err(refusal), restart)
        }
    }
}
enum SessionMsg {
    Call { id: u64, op: Op, epoch: u64 },
    Wake,
}
struct Handle {
    tx: Sender<SessionMsg>,
    slot: Arc<SessionSlot>,
}
struct Server<'a, S: Store> {
    store: &'a S,
    init: &'a Init,
    hello: &'a Hello,
    ctx: &'a Context,
    policy: Policy,
}
impl<'a, S: Store> Server<'a, S> {
    fn new(store: &'a S, init: &'a Init, hello: &'a Hello, ctx: &'a Context) -> Self {
        Server { store, init, hello, ctx, policy: Policy::new(hello) }
    }
    fn refuse(&self, id: u64, r: Refusal) {
        self.ctx.reply(id, Outcome::Err(r));
    }
    fn serve<'scope>(&self, s: &'scope Scope<'scope, '_>, input: &mut Input<impl Read>) -> Served
    where
        'a: 'scope,
    {
        let mut sessions: BTreeMap<u32, Handle> = BTreeMap::new();
        let control_busy = Arc::new(Mutex::new(false));
        let (control_tx, control_rx) = mpsc::channel::<(u64, Control)>();
        {
            let (store, ctx, policy, busy) =
                (self.store, self.ctx.clone(), self.policy.clone(), Arc::clone(&control_busy));
            thread::Builder::new()
                .name("tahqiq-control".into())
                .spawn_scoped(s, move || control_loop(store, &control_rx, &ctx, &policy, &busy))
                .expect("spawning the control thread");
        }
        let caps = &self.hello.capabilities;
        loop {
            match input.next() {
                Got::Msg(Down::Call { id, session, op }) => {
                    if session.0 >= self.init.sessions {
                        let detail = format!("session {session} of {}", self.init.sessions);
                        self.refuse(id, Refusal::bad_call(detail));
                        continue;
                    }
                    let h =
                        sessions.entry(session.0).or_insert_with(|| self.spawn_session(s, session));
                    match h.slot.claim(id) {
                        Claim::Busy { outstanding } => {
                            let detail =
                                format!("one-call-per-session: call {outstanding} is outstanding");
                            self.refuse(id, Refusal::bad_call(detail));
                        }
                        Claim::Granted { epoch } => {
                            let _ = h.tx.send(SessionMsg::Call { id, op, epoch });
                        }
                    }
                }
                Got::Msg(Down::Abandon { session }) => {
                    if let Some(h) = sessions.get(&session.0) {
                        h.slot.abandon();
                        let _ = h.tx.send(SessionMsg::Wake);
                    }
                }
                Got::Msg(Down::Control { id, action }) => match action {
                    Control::Shutdown => return Served::Shutdown(id),
                    Control::Open => {
                        self.refuse(id, Refusal::bad_call("hello-before-open: open sent twice"));
                    }
                    a if !caps.serves_control(a.kind()) => {
                        self.refuse(id, Refusal::not_supported(format!("{:?}", a.kind())));
                    }
                    Control::Maintain { name } if !self.hello.maintenance.contains(&name) => {
                        self.refuse(id, Refusal::not_supported(format!("maintain {name:?}")));
                    }
                    a => {
                        let mut busy = lock(&control_busy);
                        if *busy {
                            drop(busy);
                            self.refuse(
                                id,
                                Refusal::bad_call("one-control: a control is outstanding"),
                            );
                        } else {
                            *busy = true;
                            drop(busy);
                            let _ = control_tx.send((id, a));
                        }
                    }
                },
                Got::Msg(Down::Init(_)) => {
                    return Served::Ended(
                        self.ctx.ender().fail("init-first: a second init".into()),
                    );
                }
                Got::Undecodable { payload, error } => match salvage_call(&payload) {
                    Some((id, _)) => {
                        self.refuse(
                            id,
                            Refusal::not_supported(format!(
                                "an operation this driver cannot read: {error}"
                            )),
                        );
                    }
                    None => {
                        return Served::Ended(
                            self.ctx.ender().fail(format!("undecodable: {error}")),
                        );
                    }
                },
                Got::Broken(e) => {
                    return Served::Ended(self.ctx.ender().fail(format!("frame-size: {e}")));
                }
                Got::Eof => return Served::Ended(self.ctx.ender().end(Exit::EndOfInput)),
            }
        }
    }
    fn spawn_session<'scope>(&self, s: &'scope Scope<'scope, '_>, id: SessionId) -> Handle
    where
        'a: 'scope,
    {
        let (tx, rx) = mpsc::channel();
        let slot = Arc::new(SessionSlot::default());
        let worker = SessionWorker {
            store: self.store,
            id,
            slot: Arc::clone(&slot),
            ctx: self.ctx.clone(),
            caps: &self.hello.capabilities,
            policy: self.policy.clone(),
        };
        thread::Builder::new()
            .name(format!("tahqiq-session-{id}"))
            .spawn_scoped(s, move || worker.run(&rx))
            .expect("spawning a session thread");
        Handle { tx, slot }
    }
}
fn control_loop<S: Store>(
    store: &S,
    rx: &Receiver<(u64, Control)>,
    ctx: &Context,
    policy: &Policy,
    busy: &Mutex<bool>,
) {
    while let Ok((id, action)) = rx.recv() {
        let r = match action {
            Control::Verify { page, after } => {
                store.verify(&VerifyRequest { page: page.max(1), after }).map(Answer::from)
            }
            Control::Maintain { name } => store.maintain(&name).map(|()| Answer::Done),
            Control::Status => store.status().map(|detail| Answer::Status { detail }),
            Control::Setup => store.setup().map(|()| Answer::Done),
            Control::Join { node } => store.join(node).map(|()| Answer::Done),
            Control::Leave { node } => store.leave(node).map(|()| Answer::Done),
            Control::Endpoints { endpoints } => store.endpoints(&endpoints).map(|()| Answer::Done),
            Control::Open | Control::Shutdown => Err(Refusal::bad_call("not a control thread's")),
        };
        let (outcome, restart) = finish(policy, None, r);
        *lock(busy) = false;
        ctx.reply(id, outcome);
        if let Some(reason) = restart {
            ctx.restart(&reason);
        }
    }
}
struct SessionWorker<'a, S: Store> {
    store: &'a S,
    id: SessionId,
    slot: Arc<SessionSlot>,
    ctx: Context,
    caps: &'a Capabilities,
    policy: Policy,
}
impl<S: Store> SessionWorker<'_, S> {
    fn run(&self, rx: &Receiver<SessionMsg>) {
        let mut live: Live<S::Session<'_>> = Live::new();
        while let Ok(msg) = rx.recv() {
            let current = self.slot.epoch();
            let SessionMsg::Call { id, op, epoch: called_in } = msg else {
                live.catch_up(current);
                continue;
            };
            if !live.admit(current, called_in) {
                continue;
            }
            let kind = op.kind();
            let session = live.session.get_or_insert_with(|| self.store.session(self.id));
            let r = dispatch(session, &op, &mut live.in_txn, self.caps);
            let (outcome, restart) = finish(&self.policy, Some(kind), r);
            match self.slot.answer(called_in, || self.ctx.reply(id, outcome)) {
                Answered::Abandoned { epoch } => live.reset(epoch),
                Answered::Sent => {
                    if let Some(reason) = restart {
                        self.ctx.restart(&reason);
                    }
                }
            }
        }
    }
}
fn dispatch<T: Session>(
    s: &mut T,
    op: &Op,
    in_txn: &mut bool,
    caps: &Capabilities,
) -> Result<Answer, Refusal> {
    caps.admits(op, *in_txn)?;
    let autocommit = !*in_txn;
    let written = |v: Option<u64>| {
        if autocommit { Answer::Committed { commit_version: v } } else { Answer::Done }
    };
    let value = |v: Option<Vec<u8>>| Answer::Value { value: v.map(Into::into) };
    Ok(match op {
        Op::Begin { write, mode } => {
            s.begin(*write, mode)?;
            *in_txn = true;
            Answer::Done
        }
        Op::Commit => {
            *in_txn = false;
            Answer::Committed { commit_version: s.commit()? }
        }
        Op::Abort => {
            if *in_txn {
                *in_txn = false;
                s.abort()?;
            }
            Answer::Done
        }
        Op::Publish => {
            *in_txn = false;
            Answer::Ticket { ticket: s.publish()? }
        }
        Op::AwaitAck { ticket } => Answer::Committed { commit_version: s.await_ack(*ticket)? },
        Op::Get { key } => value(s.get(key)?),
        Op::GetMany { keys } => {
            let values = s.get_many(keys)?;
            if values.len() != keys.len() {
                return Err(Refusal::indefinite(
                    "DriverBug",
                    format!("get-many answered {} values for {} keys", values.len(), keys.len()),
                ));
            }
            Answer::Values { values: values.into_iter().map(|v| v.map(Into::into)).collect() }
        }
        Op::GetLocked { key } => value(s.get_locked(key)?),
        Op::GetAt { key, at } => value(s.get_at(key, *at)?),
        Op::Put { key, value } => written(s.put(key, value)?),
        Op::Insert { key, value } => written(s.insert(key, value)?),
        Op::Cas { key, expected, value } => {
            written(s.cas(key, expected.as_deref(), value.as_deref())?)
        }
        Op::Delete { key } => written(s.delete(key)?),
        Op::DeleteRange { lo, hi } => written(s.delete_range(lo, hi)?),
        Op::Scan { .. } => {
            let req = ScanRequest::from_op(op).ok_or_else(|| Refusal::bad_call("not a scan"))?;
            s.scan(&req)?.into()
        }
        Op::Count { lo, hi } => Answer::Count { count: s.count(lo, hi)? },
        Op::Timestamp => Answer::Timestamp { value: s.timestamp()? },
        Op::Savepoint => {
            s.savepoint()?;
            Answer::Done
        }
        Op::RollbackTo => {
            s.rollback_to()?;
            Answer::Done
        }
        Op::Release => {
            s.release()?;
            Answer::Done
        }
    })
}
