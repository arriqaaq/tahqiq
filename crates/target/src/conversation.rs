use crate::core::{self, Core, Host, OPEN_ID, Reply};
use crate::exit::exit_of;
use crate::handshake::Needs;
use crate::lifecycle::{Abandoned, CallError, End, Event, EventKind, KillReason, LaunchError};
use proc::{Child, Exit, KillSwitch, Killer};
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use types::{Contract, Endpoint, Incarnation, SessionId};
use wire::{Control, Decoder, Down, Hello, Init, Op, Outcome, Up};
const DRAIN: Duration = Duration::from_secs(1);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    pub hello: Duration,
    pub ready: Duration,
    pub exit: Duration,
}
impl Default for Timeouts {
    fn default() -> Timeouts {
        Timeouts {
            hello: Duration::from_secs(10),
            ready: crate::spec::DEFAULT_READY_TIMEOUT,
            exit: Duration::from_secs(5),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Readiness {
    Opening,
    Ready,
    Over,
}
type Waiter = oneshot::Sender<Reply>;
#[derive(Debug)]
struct Guarded {
    core: Core<Waiter>,
    writer: Option<mpsc::UnboundedSender<Vec<u8>>>,
}
#[derive(Debug, Clone)]
pub struct Driver {
    sh: Arc<Shared>,
    _owner: Arc<Owner>,
}
#[derive(Debug)]
struct Owner {
    sh: Arc<Shared>,
}
impl Drop for Owner {
    fn drop(&mut self) {
        if self.sh.ended.borrow().is_none() {
            let _ = self.sh.kill(KillReason::Requested);
        }
    }
}
#[derive(Debug)]
struct Shared {
    who: Endpoint,
    incarnation: Incarnation,
    pid: u32,
    sessions: u32,
    child: Child,
    kill_switch: KillSwitch,
    storage: Arc<dyn crate::storage::Storage>,
    next_id: AtomicU64,
    state: Mutex<Guarded>,
    ready: watch::Sender<Readiness>,
    ended: watch::Sender<Option<End>>,
    events: mpsc::UnboundedSender<Event>,
}
#[derive(Debug)]
pub(crate) struct Start {
    pub(crate) who: Endpoint,
    pub(crate) incarnation: Incarnation,
    pub(crate) init: Init,
    pub(crate) needs: Needs,
    pub(crate) timeouts: Timeouts,
    pub(crate) events: mpsc::UnboundedSender<Event>,
    pub(crate) storage: Arc<dyn crate::storage::Storage>,
}
impl Driver {
    pub(crate) fn start(mut child: Child, start: Start) -> Result<Driver, LaunchError> {
        let name = child.name().to_string();
        let spawn = |e: std::io::Error| LaunchError::Spawn(format!("{name}: {e}"));
        let stdin = child.take_stdin().ok_or_else(|| LaunchError::Spawn("no stdin pipe".into()))?;
        let stdout =
            child.take_stdout().ok_or_else(|| LaunchError::Spawn("no stdout pipe".into()))?;
        let stdin = pipe::Sender::from_owned_fd(OwnedFd::from(stdin)).map_err(spawn)?;
        let stdout = pipe::Receiver::from_owned_fd(OwnedFd::from(stdout)).map_err(spawn)?;
        let init = wire::encode(&Down::Init(start.init.clone()))
            .map_err(|e| LaunchError::Spawn(format!("cannot encode init: {e}")))?;
        let (tx, rx) = mpsc::unbounded_channel();
        let _ = tx.send(init);
        let now = Instant::now();
        let state = Guarded { core: Core::new(now, start.timeouts, start.needs), writer: Some(tx) };
        let sh = Arc::new(Shared {
            who: start.who,
            incarnation: start.incarnation,
            pid: child.pid(),
            sessions: start.init.sessions,
            kill_switch: child.kill_switch(),
            storage: start.storage,
            child,
            next_id: AtomicU64::new(OPEN_ID + 1),
            state: Mutex::new(state),
            ready: watch::Sender::new(Readiness::Opening),
            ended: watch::Sender::new(None),
            events: start.events,
        });
        sh.event(EventKind::Launched { pid: sh.pid });
        let writer = tokio::spawn(write_loop(rx, stdin));
        tokio::spawn(Arc::clone(&sh).read_loop(stdout, writer));
        Ok(Driver { _owner: Arc::new(Owner { sh: Arc::clone(&sh) }), sh })
    }
    #[must_use]
    pub fn who(&self) -> Endpoint {
        self.sh.who
    }
    #[must_use]
    pub fn incarnation(&self) -> Incarnation {
        self.sh.incarnation
    }
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.sh.pid
    }
    #[must_use]
    pub fn sessions(&self) -> u32 {
        self.sh.sessions
    }
    #[must_use]
    pub fn kill_switch(&self) -> KillSwitch {
        self.sh.kill_switch.clone()
    }
    #[must_use]
    pub fn hello(&self) -> Option<Arc<Hello>> {
        self.sh.lock().core.hello.clone()
    }
    #[must_use]
    pub fn contract(&self) -> Option<Contract> {
        self.sh.lock().core.contract()
    }
    #[must_use]
    pub fn ready_after(&self) -> Option<Duration> {
        self.sh.lock().core.ready_after
    }
    #[must_use]
    pub fn is_serving(&self) -> bool {
        self.sh.lock().core.serving()
    }
    pub async fn ready(&self) -> Result<(), LaunchError> {
        let mut rx = self.sh.ready.subscribe();
        let state = rx.wait_for(|r| *r != Readiness::Opening).await.map(|r| *r);
        match state {
            Ok(Readiness::Ready) => Ok(()),
            _ => Err(LaunchError::from_end(self.wait().await)),
        }
    }
    pub async fn wait(&self) -> End {
        let mut rx = self.sh.ended.subscribe();
        match rx.wait_for(Option::is_some).await {
            Ok(end) => end.clone().unwrap_or_else(unreachable_end),
            Err(_) => unreachable_end(),
        }
    }
    #[must_use]
    pub fn ended(&self) -> Option<End> {
        self.sh.ended.borrow().clone()
    }
    pub async fn call(
        &self,
        session: SessionId,
        op: Op,
        deadline: Duration,
    ) -> Result<Outcome, CallError> {
        if session.0 >= self.sh.sessions {
            return Err(CallError::NoSuchSession { session, sessions: self.sh.sessions });
        }
        let id = self.sh.next_id.fetch_add(1, Ordering::Relaxed);
        let frame =
            wire::encode(&Down::Call { id, session, op }).map_err(CallError::Unencodable)?;
        let rx = {
            let mut st = self.sh.lock();
            st.core.admit_call(session)?;
            st.send(frame)?;
            let (tx, rx) = oneshot::channel();
            st.core.sent_call(id, session, tx);
            rx
        };
        self.wait_reply(id, Some(session), rx, deadline).await
    }
    pub async fn control(&self, action: Control, deadline: Duration) -> Result<Outcome, CallError> {
        if matches!(action, Control::Open) {
            return Err(CallError::Busy { outstanding: OPEN_ID });
        }
        let shutdown = matches!(action, Control::Shutdown);
        let id = self.sh.next_id.fetch_add(1, Ordering::Relaxed);
        let frame = wire::encode(&Down::Control { id, action }).map_err(CallError::Unencodable)?;
        let rx = {
            let mut st = self.sh.lock();
            st.core.admit_control(shutdown)?;
            st.send(frame)?;
            let (tx, rx) = oneshot::channel();
            st.core.sent_control(id, shutdown, tx);
            rx
        };
        self.wait_reply(id, None, rx, deadline).await
    }
    pub async fn shutdown(&self, deadline: Duration) -> Result<End, CallError> {
        self.control(Control::Shutdown, deadline).await?;
        Ok(self.wait().await)
    }
    pub async fn kill(&self) -> Result<End, KillError> {
        if let Some(end) = self.ended() {
            return Ok(end);
        }
        self.sh.kill(KillReason::Requested).map_err(KillError::Signal)?;
        let end = self.wait().await;
        match &end.verified {
            Ok(()) => Ok(end),
            Err(why) => Err(KillError::NotVerified { pid: self.sh.pid, why: why.clone() }),
        }
    }
    async fn wait_reply(
        &self,
        id: u64,
        session: Option<SessionId>,
        mut rx: oneshot::Receiver<Reply>,
        deadline: Duration,
    ) -> Reply {
        let mut guard = GiveUp { sh: &self.sh, id, session, armed: true };
        let r = tokio::time::timeout(deadline, &mut rx).await;
        guard.armed = false;
        match r {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Err(CallError::NotServing),
            Err(_) => match self.sh.give_up(id, session) {
                Some(abandon) => Err(CallError::Deadline { abandon }),
                None => rx.await.unwrap_or(Err(CallError::NotServing)),
            },
        }
    }
}
struct GiveUp<'a> {
    sh: &'a Shared,
    id: u64,
    session: Option<SessionId>,
    armed: bool,
}
impl Drop for GiveUp<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.sh.give_up(self.id, self.session);
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KillError {
    #[error("cannot kill the driver: {0}")]
    Signal(String),
    #[error("the kill of pid {pid} is not verified: {why}")]
    NotVerified { pid: u32, why: String },
}
fn unreachable_end() -> End {
    End {
        ending: crate::Ending::Killed { by: Killer::Harness, reason: None },
        exit: Exit { status: proc::Status::Signal(9), killed_by: Some(Killer::Harness) },
        verified: Err("the incarnation's end was lost".into()),
    }
}
impl Guarded {
    fn send(&self, frame: Vec<u8>) -> Result<(), CallError> {
        match &self.writer {
            Some(w) => w.send(frame).map_err(|_| CallError::NotServing),
            None => Err(CallError::NotServing),
        }
    }
}
struct Io<'a> {
    sh: &'a Shared,
    writer: Option<&'a mpsc::UnboundedSender<Vec<u8>>>,
}
impl Host<Waiter> for Io<'_> {
    fn write(&mut self, frame: Vec<u8>) -> bool {
        self.writer.is_some_and(|w| w.send(frame).is_ok())
    }
    fn event(&mut self, kind: EventKind) {
        self.sh.event(kind);
    }
    fn signal_kill(&mut self) -> Result<(), String> {
        self.sh.storage.killing();
        self.sh.kill_switch.kill(Killer::Harness).map_err(|e| e.to_string())
    }
    fn ready(&mut self) {
        self.sh.ready.send_replace(Readiness::Ready);
    }
    fn ended(&mut self, end: &End) {
        self.sh.ended.send_replace(Some(end.clone()));
        self.sh.ready.send_if_modified(|r| {
            let opening = *r == Readiness::Opening;
            *r = Readiness::Over;
            opening
        });
    }
    fn complete(&mut self, waiter: Waiter, reply: Reply) {
        let _ = waiter.send(reply);
    }
    fn accepted(&mut self, hello: &Hello) {
        self.sh.storage.accepted(hello);
    }
    fn recovered(&mut self) {
        self.sh.storage.recovered();
    }
    fn control_answered(&mut self) {
        self.sh.storage.control_answered();
    }
}
impl Shared {
    fn lock(&self) -> MutexGuard<'_, Guarded> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn event(&self, kind: EventKind) {
        let _ = self.events.send(Event { who: self.who, incarnation: self.incarnation, kind });
    }
    fn with<R>(&self, f: impl FnOnce(&mut Core<Waiter>, &mut Io<'_>) -> R) -> R {
        let mut st = self.lock();
        let Guarded { core, writer } = &mut *st;
        f(core, &mut Io { sh: self, writer: writer.as_ref() })
    }
    fn kill(&self, reason: KillReason) -> Result<(), String> {
        self.with(|core, io| core.kill(Instant::now(), reason, io))
    }
    fn give_up(&self, id: u64, session: Option<SessionId>) -> Option<Abandoned> {
        self.with(|core, io| core.give_up(Instant::now(), id, session, io))
    }
    async fn read_loop(self: Arc<Shared>, stdout: pipe::Receiver, writer: JoinHandle<()>) {
        let exit = self.converse(stdout).await;
        self.finish(exit, writer).await;
    }
    async fn converse(&self, mut stdout: pipe::Receiver) -> Exit {
        let mut decoder = Decoder::<Up>::new();
        let mut buf = vec![0u8; 1 << 16];
        let mut eof = false;
        let mut exit: Option<Exit> = None;
        let mut drain_until: Option<Instant> = None;
        let exited = exit_of(&self.child);
        tokio::pin!(exited);
        loop {
            if eof && let Some(exit) = exit {
                return exit;
            }
            let timer = self.lock().core.next_timer(drain_until);
            tokio::select! {
                biased; r = stdout.read(& mut buf), if ! eof => match r { Ok(0) | Err(_)
                => { eof = true; self.lock().core.stdout_closed(Instant::now(), exit
                .is_some()); } Ok(n) => { decoder.feed(& buf[..n]); self.with(| core, io
                | core.frames(Instant::now(), & mut decoder, io)); } }, e = & mut exited,
                if exit.is_none() => { exit = Some(e); drain_until = Some(Instant::now()
                + DRAIN); } () = sleep_until(timer), if timer.is_some() => { let now =
                Instant::now(); if drain_until.is_some_and(| t | t <= now) { while let
                Ok(n) = stdout.try_read(& mut buf) { if n == 0 { break; } decoder.feed(&
                buf[..n]); self.with(| core, io | core.frames(Instant::now(), & mut
                decoder, io)); } eof = true; } self.with(| core, io | core.timers(now,
                io)); }
            }
        }
    }
    async fn finish(self: Arc<Shared>, exit: Exit, mut writer: JoinHandle<()>) {
        let sh = Arc::clone(&self);
        let verified = tokio::task::spawn_blocking(move || sh.child.kill())
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map(|_| ()).map_err(|e| e.to_string()));
        let (end, waiters) = {
            let mut st = self.lock();
            st.writer = None;
            st.core.finish(Instant::now(), exit, verified)
        };
        if tokio::time::timeout(DRAIN, &mut writer).await.is_err() {
            writer.abort();
            let _ = writer.await;
        }
        core::publish(&mut Io { sh: &self, writer: None }, &end, waiters);
    }
}
async fn sleep_until(t: Option<Instant>) {
    match t {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}
async fn write_loop(mut rx: mpsc::UnboundedReceiver<Vec<u8>>, mut stdin: pipe::Sender) {
    while let Some(frame) = rx.recv().await {
        if stdin.write_all(&frame).await.is_err() {
            break;
        }
    }
}
