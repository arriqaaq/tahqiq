use crate::session::Session;
use std::collections::BTreeMap;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;
#[derive(Debug)]
pub(crate) struct Script {
    roles: Vec<u8>,
    state: Mutex<State>,
}
#[derive(Debug)]
struct State {
    cursor: usize,
    free: Vec<bool>,
    done: Vec<bool>,
    wakers: Vec<Waker>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turn {
    Go,
    Wait(usize),
}
impl Script {
    pub(crate) fn new(roles: Vec<u8>) -> Script {
        let n = roles.iter().map(|r| usize::from(*r) + 1).max().unwrap_or(0);
        Script {
            roles,
            state: Mutex::new(State {
                cursor: 0,
                free: vec![false; n],
                done: vec![false; n],
                wakers: Vec::new(),
            }),
        }
    }
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub(crate) fn turn(&self, role: u8, at: usize) -> Turn {
        let s = self.lock();
        if s.free[usize::from(role)] || s.cursor >= at { Turn::Go } else { Turn::Wait(s.cursor) }
    }
    pub(crate) fn poll_moved(&self, role: u8, seen: usize, cx: &mut Context<'_>) -> Poll<()> {
        let mut s = self.lock();
        if s.cursor != seen || s.free[usize::from(role)] {
            return Poll::Ready(());
        }
        if !s.wakers.iter().any(|w| w.will_wake(cx.waker())) {
            s.wakers.push(cx.waker().clone());
        }
        Poll::Pending
    }
    pub(crate) fn answered(&self, role: u8, at: usize) {
        let mut s = self.lock();
        if !s.free[usize::from(role)] && s.cursor == at {
            s.cursor = at + 1;
            self.moved(&mut s);
        }
    }
    pub(crate) fn expire(&self, seen: usize) {
        let mut s = self.lock();
        if s.cursor == seen && seen < self.roles.len() {
            let role = usize::from(self.roles[seen]);
            s.free[role] = true;
            self.moved(&mut s);
        }
    }
    pub(crate) fn finish(&self, role: u8) -> bool {
        let mut s = self.lock();
        s.done[usize::from(role)] = true;
        self.moved(&mut s);
        s.done.iter().all(|d| *d)
    }
    fn moved(&self, s: &mut State) {
        while let Some(r) = self.roles.get(s.cursor) {
            let r = usize::from(*r);
            if !(s.free[r] || s.done[r]) {
                break;
            }
            s.cursor += 1;
        }
        for w in s.wakers.drain(..) {
            w.wake();
        }
    }
    pub(crate) async fn wait<S: Session>(
        &self,
        session: &mut S,
        role: u8,
        at: usize,
        patience: Duration,
    ) {
        loop {
            let seen = match self.turn(role, at) {
                Turn::Go => return,
                Turn::Wait(seen) => seen,
            };
            let mut timer = pin!(session.after(patience));
            let moved = poll_fn(|cx| {
                if self.poll_moved(role, seen, cx).is_ready() {
                    return Poll::Ready(true);
                }
                timer.as_mut().poll(cx).map(|()| false)
            })
            .await;
            if !moved {
                self.expire(seen);
            }
        }
    }
}
#[derive(Debug, Default)]
pub(crate) struct Scripts {
    map: Mutex<BTreeMap<u64, Arc<Script>>>,
}
impl Scripts {
    pub(crate) fn join(&self, id: u64, role: u8, make: impl FnOnce() -> Script) -> Part<'_> {
        let mut m = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        let script = Arc::clone(m.entry(id).or_insert_with(|| Arc::new(make())));
        Part { scripts: self, id, role, script }
    }
    fn forget(&self, id: u64) {
        self.map.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
    }
}
#[derive(Debug)]
pub(crate) struct Part<'a> {
    scripts: &'a Scripts,
    id: u64,
    role: u8,
    script: Arc<Script>,
}
impl Part<'_> {
    pub(crate) async fn wait<S: Session>(&self, session: &mut S, at: usize, patience: Duration) {
        self.script.wait(session, self.role, at, patience).await;
    }
    pub(crate) fn answered(&self, at: usize) {
        self.script.answered(self.role, at);
    }
}
impl Drop for Part<'_> {
    fn drop(&mut self) {
        if self.script.finish(self.role) {
            self.scripts.forget(self.id);
        }
    }
}
