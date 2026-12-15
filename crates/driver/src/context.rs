use crate::sync::mpsc::{self, Sender};
use crate::sync::{Arc, Mutex, lock};
use crate::{Buggify, Refusals};
use random::Stream;
use wire::{Hello, Init, Outcome, Refusal, Up, Value};
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit {
    Shutdown,
    Restart { reason: String },
    Refused { name: String },
    Failed { msg: String },
    EndOfInput,
}
impl Exit {
    #[must_use]
    pub fn code(&self) -> i32 {
        match self {
            Exit::Shutdown | Exit::Restart { .. } | Exit::EndOfInput => 0,
            Exit::Refused { .. } | Exit::Failed { .. } => 1,
        }
    }
}
pub(crate) enum Out {
    Msg(Up),
    Flush(Sender<()>),
    Close,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Process,
    Return,
}
#[derive(Clone)]
pub(crate) struct Ender {
    out: Sender<Out>,
    mode: Mode,
    ended: Arc<Mutex<Option<Exit>>>,
}
impl Ender {
    pub(crate) fn new(out: Sender<Out>, mode: Mode) -> Ender {
        Ender { out, mode, ended: Arc::new(Mutex::new(None)) }
    }
    pub(crate) fn send(&self, msg: Up) {
        let _ = self.out.send(Out::Msg(msg));
    }
    pub(crate) fn flush(&self) {
        let (ack, done) = mpsc::channel();
        if self.out.send(Out::Flush(ack)).is_ok() {
            let _ = done.recv();
        }
    }
    pub(crate) fn close(&self) {
        let _ = self.out.send(Out::Close);
    }
    pub(crate) fn decide(&self, exit: Exit) {
        lock(&self.ended).get_or_insert(exit);
    }
    pub(crate) fn end(&self, exit: Exit) -> Exit {
        let exit = lock(&self.ended).get_or_insert(exit).clone();
        if self.mode == Mode::Process {
            self.flush();
            std::process::exit(exit.code());
        }
        exit
    }
    pub(crate) fn announce(&self, exit: Exit, msg: Up) -> Exit {
        self.decide(exit.clone());
        self.send(msg);
        self.end(exit)
    }
    pub(crate) fn fail(&self, msg: String) -> Exit {
        eprintln!("tahqiq-driver: failed: {msg}");
        self.announce(Exit::Failed { msg: msg.clone() }, Up::Failed { msg })
    }
}
impl std::fmt::Debug for Ender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ender").field("mode", &self.mode).finish_non_exhaustive()
    }
}
#[derive(Debug, Clone)]
pub struct Context {
    inner: Arc<Inner>,
}
#[derive(Debug)]
struct Inner {
    init: Init,
    refusals: Refusals,
    buggify: Arc<Buggify>,
    ender: Ender,
}
impl Context {
    pub(crate) fn new(init: Init, hello: &Hello, buggify: Arc<Buggify>, ender: Ender) -> Context {
        let refusals = Refusals::from_specs(&hello.refusals);
        Context { inner: Arc::new(Inner { init, refusals, buggify, ender }) }
    }
    #[must_use]
    pub fn init(&self) -> &Init {
        &self.inner.init
    }
    #[must_use]
    pub fn buggify(&self, name: &str) -> bool {
        self.inner.buggify.fire(name)
    }
    #[must_use]
    pub fn buggify_table(&self) -> &Buggify {
        &self.inner.buggify
    }
    #[must_use]
    pub fn buggify_shared(&self) -> Arc<Buggify> {
        Arc::clone(&self.inner.buggify)
    }
    #[must_use]
    pub fn stream(&self, name: &str) -> Stream {
        Stream::root(self.inner.init.seed).fork("driver/stream").fork(name)
    }
    #[must_use]
    pub fn refuse(&self, name: &str, detail: impl std::fmt::Display) -> Refusal {
        self.inner.refusals.refuse(name, detail)
    }
    pub fn note(&self, kind: &str, detail: Value) {
        self.inner.ender.send(Up::Note { kind: kind.to_string(), detail });
    }
    pub fn restart(&self, reason: &str) {
        eprintln!("tahqiq-driver: restart: {reason}");
        let exit = Exit::Restart { reason: reason.to_string() };
        self.inner.ender.announce(exit, Up::Restart { reason: reason.to_string() });
    }
    pub(crate) fn reply(&self, id: u64, outcome: Outcome) {
        self.inner.ender.send(Up::Reply { id, outcome });
    }
    pub(crate) fn ender(&self) -> &Ender {
        &self.inner.ender
    }
}
