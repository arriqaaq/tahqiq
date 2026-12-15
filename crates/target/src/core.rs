use crate::conversation::Timeouts;
use crate::handshake::{Accepted, Needs, Rejection, check_hello};
use crate::lifecycle::{Abandoned, CallError, End, EventKind, Facts, KillReason, Stage};
use proc::Exit;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use types::{Contract, SessionId};
use wire::{CURRENT, Control, Decoder, Down, FrameError, Hello, Outcome, Up};
pub(crate) const OPEN_ID: u64 = 0;
pub(crate) type Reply = Result<Outcome, CallError>;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Hello,
    Unopened,
    Open,
    Serving,
    Over,
}
pub(crate) trait Host<W> {
    fn write(&mut self, frame: Vec<u8>) -> bool;
    fn event(&mut self, kind: EventKind);
    fn signal_kill(&mut self) -> Result<(), String>;
    fn ready(&mut self);
    fn ended(&mut self, end: &End);
    fn complete(&mut self, waiter: W, reply: Reply);
    fn accepted(&mut self, hello: &Hello);
    fn recovered(&mut self);
    fn control_answered(&mut self);
}
#[derive(Debug)]
pub(crate) struct Waiter<W> {
    session: Option<SessionId>,
    token: W,
}
#[derive(Debug)]
pub(crate) struct Core<W> {
    pub(crate) phase: Phase,
    pub(crate) hello: Option<Arc<Hello>>,
    pub(crate) accepted: Option<Accepted>,
    pending: BTreeMap<u64, Waiter<W>>,
    busy: BTreeMap<SessionId, u64>,
    abandoned: BTreeMap<u64, Option<SessionId>>,
    control: Option<u64>,
    shutdown: Option<u64>,
    step_deadline: Option<(Stage, Instant)>,
    exit_deadline: Option<Instant>,
    pub(crate) ready_after: Option<Duration>,
    pub(crate) facts: Facts,
    launched: Instant,
    timeouts: Timeouts,
    needs: Needs,
}
impl<W> Core<W> {
    pub(crate) fn new(now: Instant, timeouts: Timeouts, needs: Needs) -> Core<W> {
        Core {
            phase: Phase::Hello,
            hello: None,
            accepted: None,
            pending: BTreeMap::new(),
            busy: BTreeMap::new(),
            abandoned: BTreeMap::new(),
            control: None,
            shutdown: None,
            step_deadline: Some((Stage::Hello, now + timeouts.hello)),
            exit_deadline: None,
            ready_after: None,
            facts: Facts::default(),
            launched: now,
            timeouts,
            needs,
        }
    }
    pub(crate) fn contract(&self) -> Option<Contract> {
        self.accepted.as_ref().map(|a| a.contract.clone())
    }
    pub(crate) fn serving(&self) -> bool {
        self.phase == Phase::Serving && self.facts.kill_reason.is_none()
    }
    pub(crate) fn admit_call(&self, session: SessionId) -> Result<(), CallError> {
        if !self.serving() {
            return Err(CallError::NotServing);
        }
        if let Some(&outstanding) = self.busy.get(&session) {
            return Err(CallError::Busy { outstanding });
        }
        Ok(())
    }
    pub(crate) fn sent_call(&mut self, id: u64, session: SessionId, token: W) {
        self.pending.insert(id, Waiter { session: Some(session), token });
        self.busy.insert(session, id);
    }
    pub(crate) fn admit_control(&self, shutdown: bool) -> Result<(), CallError> {
        if !self.serving() {
            return Err(CallError::NotServing);
        }
        if let Some(outstanding) = self.control {
            return Err(CallError::Busy { outstanding });
        }
        if shutdown && let Some((_, &outstanding)) = self.busy.iter().next() {
            return Err(CallError::Busy { outstanding });
        }
        Ok(())
    }
    pub(crate) fn sent_control(&mut self, id: u64, shutdown: bool, token: W) {
        self.pending.insert(id, Waiter { session: None, token });
        self.control = Some(id);
        if shutdown {
            self.shutdown = Some(id);
        }
    }
    fn over(&mut self, now: Instant, exit_grace: Option<Duration>) {
        self.phase = Phase::Over;
        self.closing(now, exit_grace);
    }
    fn closing(&mut self, now: Instant, exit_grace: Option<Duration>) {
        self.step_deadline = None;
        if let Some(g) = exit_grace
            && self.exit_deadline.is_none()
        {
            self.exit_deadline = Some(now + g);
        }
    }
    pub(crate) fn kill(
        &mut self,
        now: Instant,
        reason: KillReason,
        host: &mut impl Host<W>,
    ) -> Result<(), String> {
        self.facts.kill_reason.get_or_insert(reason);
        self.closing(now, Some(self.timeouts.exit));
        host.signal_kill()
    }
    pub(crate) fn give_up(
        &mut self,
        now: Instant,
        id: u64,
        session: Option<SessionId>,
        host: &mut impl Host<W>,
    ) -> Option<Abandoned> {
        self.pending.remove(&id)?;
        if self.control == Some(id) {
            self.control = None;
        }
        let Some(session) = session else {
            self.abandoned.insert(id, None);
            let _ = self.kill(now, KillReason::Deadline, host);
            return Some(Abandoned::Killed);
        };
        self.busy.remove(&session);
        self.abandoned.insert(id, Some(session));
        if self.facts.kill_reason.is_some() {
            return Some(Abandoned::Killed);
        }
        let can_abandon = self.hello.as_ref().is_some_and(|h| h.can_abandon);
        if can_abandon
            && let Ok(frame) = wire::encode(&Down::Abandon { session })
            && host.write(frame)
        {
            Some(Abandoned::Sent)
        } else {
            let _ = self.kill(now, KillReason::Deadline, host);
            Some(Abandoned::Killed)
        }
    }
    fn violation(
        &mut self,
        now: Instant,
        rule: &'static str,
        detail: String,
        host: &mut impl Host<W>,
    ) {
        if self.facts.violation.is_none() {
            self.facts.violation = Some((rule, detail));
        }
        self.phase = Phase::Over;
        let _ = self.kill(now, KillReason::Violation, host);
    }
    pub(crate) fn frames(
        &mut self,
        now: Instant,
        decoder: &mut Decoder<Up>,
        host: &mut impl Host<W>,
    ) {
        loop {
            if self.facts.violation.is_some() {
                *decoder = Decoder::new();
                return;
            }
            match decoder.next_frame() {
                Ok(None) => return,
                Ok(Some(payload)) => match wire::decode::<Up>(&payload) {
                    Ok(msg) => self.message(now, msg, host),
                    Err(e) => self.undecodable(now, &payload, &e, host),
                },
                Err(e) => {
                    let detail = format!("{}: {e}", e.name());
                    self.violation(now, "stdout-frames-only", detail, host);
                }
            }
        }
    }
    fn undecodable(
        &mut self,
        now: Instant,
        payload: &[u8],
        e: &FrameError,
        host: &mut impl Host<W>,
    ) {
        if self.phase == Phase::Hello
            && wire::peek_type(payload).as_deref() == Some("hello")
            && let Some(driver) = wire::peek_version(payload)
            && driver.major != CURRENT.major
        {
            let m = wire::VersionMismatch { harness: CURRENT, driver };
            self.facts.rejected = Some(vec![Rejection::Version(m)]);
            let _ = self.kill(now, KillReason::Rejected, host);
            return;
        }
        self.violation(now, "stdout-frames-only", format!("{}: {e}", e.name()), host);
    }
    pub(crate) fn message(&mut self, now: Instant, msg: Up, host: &mut impl Host<W>) {
        let grace = Some(self.timeouts.exit);
        match (self.phase, msg) {
            (Phase::Over, msg) => {
                let rule =
                    if self.facts.restart.is_some() { "nothing-after-restart" } else { "end" };
                let detail = format!("{} after the conversation ended", kind(&msg));
                self.violation(now, rule, detail, host);
            }
            (Phase::Hello, Up::Hello(hello)) => self.hello(now, *hello, host),
            (Phase::Hello | Phase::Open, Up::Failed { msg }) => {
                self.facts.failed = Some(msg);
                self.over(now, grace);
            }
            (Phase::Hello, msg) => {
                let detail = format!("{} before hello", kind(&msg));
                self.violation(now, "hello-first", detail, host);
            }
            (Phase::Unopened, Up::Failed { msg }) => {
                self.facts.failed = Some(msg);
                self.over(now, grace);
            }
            (Phase::Unopened, Up::Hello(_)) => {
                self.violation(now, "hello-first", "a second hello".into(), host);
            }
            (Phase::Unopened | Phase::Open | Phase::Serving, Up::Note { kind, detail }) => {
                host.event(EventKind::Note { kind, detail });
            }
            (Phase::Unopened, msg) => {
                let detail = format!("{} with no open sent", kind(&msg));
                self.violation(now, "open-answer", detail, host);
            }
            (Phase::Open, Up::Ready) => {
                let after = now.saturating_duration_since(self.launched);
                self.phase = Phase::Serving;
                self.step_deadline = None;
                self.ready_after = Some(after);
                host.recovered();
                host.event(EventKind::Ready { after });
                if self.facts.kill_reason.is_none() {
                    host.ready();
                }
            }
            (Phase::Open, Up::Refused { name, detail }) => {
                let declared = self.hello.as_ref().is_some_and(|h| h.refusal(&name).is_some());
                self.facts.refused = Some((name, detail, declared));
                self.over(now, grace);
            }
            (Phase::Open, msg) => {
                let detail = format!("{} in answer to open", kind(&msg));
                self.violation(now, "open-answer", detail, host);
            }
            (Phase::Serving, Up::Reply { id, outcome }) => {
                self.reply(now, id, outcome, host);
            }
            (Phase::Serving, Up::Restart { reason }) => {
                for (_, w) in std::mem::take(&mut self.pending) {
                    host.complete(w.token, Err(CallError::Restarted { reason: reason.clone() }));
                }
                self.busy.clear();
                self.control = None;
                self.facts.restart = Some(reason.clone());
                self.over(now, grace);
                host.event(EventKind::Restart { reason });
            }
            (Phase::Serving, Up::Failed { msg }) => {
                self.facts.failed = Some(msg);
                self.over(now, grace);
            }
            (Phase::Serving, msg) => {
                let detail = format!("{} while serving", kind(&msg));
                let rule = if matches!(msg, Up::Hello(_)) { "hello-first" } else { "open-answer" };
                self.violation(now, rule, detail, host);
            }
        }
    }
    fn hello(&mut self, now: Instant, hello: Hello, host: &mut impl Host<W>) {
        let checked = check_hello(CURRENT, &hello, &self.needs);
        self.hello = Some(Arc::new(hello.clone()));
        host.event(EventKind::Hello(Box::new(hello)));
        match checked {
            Ok(accepted) => {
                self.accepted = Some(accepted);
                if self.facts.kill_reason.is_some() {
                    self.phase = Phase::Unopened;
                    return;
                }
                if let Some(h) = self.hello.clone() {
                    host.accepted(&h);
                }
                let open = Down::Control { id: OPEN_ID, action: Control::Open };
                let sent = wire::encode(&open).is_ok_and(|f| host.write(f));
                if sent {
                    self.phase = Phase::Open;
                    self.step_deadline = Some((Stage::Open, now + self.timeouts.ready));
                } else {
                    self.over(now, Some(self.timeouts.exit));
                }
            }
            Err(rejections) => {
                self.facts.rejected = Some(rejections);
                self.phase = Phase::Unopened;
                let _ = self.kill(now, KillReason::Rejected, host);
            }
        }
    }
    fn reply(&mut self, now: Instant, id: u64, outcome: Outcome, host: &mut impl Host<W>) {
        if let Some(w) = self.pending.remove(&id) {
            match w.session {
                Some(s) => {
                    self.busy.remove(&s);
                }
                None => {
                    self.control = None;
                    host.control_answered();
                }
            }
            if self.shutdown == Some(id) {
                self.facts.shutdown_answered = true;
                self.over(now, Some(self.timeouts.exit));
            }
            host.complete(w.token, Ok(outcome));
        } else if let Some(given_up) = self.abandoned.remove(&id) {
            match given_up {
                Some(session) => {
                    host.event(EventKind::Late { session, id, outcome });
                }
                None if self.shutdown == Some(id) => {
                    self.facts.shutdown_answered = true;
                    self.over(now, Some(self.timeouts.exit));
                }
                None => {}
            }
        } else {
            let detail = format!("a reply to id {id}, which is not outstanding");
            self.violation(now, "reply-once", detail, host);
        }
    }
    pub(crate) fn stdout_closed(&mut self, now: Instant, exited: bool) {
        if !exited && self.exit_deadline.is_none() {
            self.exit_deadline = Some(now + self.timeouts.exit);
        }
    }
    pub(crate) fn next_timer(&self, drain_until: Option<Instant>) -> Option<Instant> {
        [self.step_deadline.map(|(_, t)| t), self.exit_deadline, drain_until]
            .into_iter()
            .flatten()
            .min()
    }
    pub(crate) fn timers(&mut self, now: Instant, host: &mut impl Host<W>) {
        if let Some((stage, at)) = self.step_deadline
            && at <= now
        {
            let waited = match stage {
                Stage::Hello => self.timeouts.hello,
                Stage::Open => self.timeouts.ready,
            };
            self.facts.hung = Some((stage, waited));
            let _ = self.kill(now, KillReason::Hung(stage), host);
        }
        if let Some(at) = self.exit_deadline
            && at <= now
        {
            self.exit_deadline = Some(now + self.timeouts.exit);
            let _ = self.kill(now, KillReason::Lingered, host);
        }
    }
    pub(crate) fn finish(
        &mut self,
        now: Instant,
        exit: Exit,
        verified: Result<(), String>,
    ) -> (End, Vec<W>) {
        let ending = self.facts.ending(&exit);
        self.over(now, None);
        self.exit_deadline = None;
        self.busy.clear();
        self.control = None;
        self.abandoned.clear();
        let waiters = std::mem::take(&mut self.pending).into_values().map(|w| w.token).collect();
        (End { ending, exit, verified }, waiters)
    }
}
pub(crate) fn publish<W>(host: &mut impl Host<W>, end: &End, waiters: Vec<W>) {
    host.event(EventKind::Ended(end.clone()));
    host.ended(end);
    for w in waiters {
        host.complete(w, Err(CallError::Died(Box::new(end.clone()))));
    }
}
fn kind(m: &Up) -> &'static str {
    match m {
        Up::Hello(_) => "hello",
        Up::Ready => "ready",
        Up::Refused { .. } => "refused",
        Up::Failed { .. } => "failed",
        Up::Reply { .. } => "reply",
        Up::Restart { .. } => "restart",
        Up::Note { .. } => "note",
    }
}
