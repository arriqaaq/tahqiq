use crate::sync::{Mutex, lock};
use wire::Up;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Claim {
    Granted { epoch: u64 },
    Busy { outstanding: u64 },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answered {
    Sent,
    Abandoned { epoch: u64 },
}
#[derive(Debug, Default)]
struct Slot {
    epoch: u64,
    in_flight: Option<u64>,
}
#[derive(Debug, Default)]
pub(crate) struct SessionSlot {
    inner: Mutex<Slot>,
}
impl SessionSlot {
    pub(crate) fn claim(&self, id: u64) -> Claim {
        let mut slot = lock(&self.inner);
        match slot.in_flight {
            Some(outstanding) => Claim::Busy { outstanding },
            None => {
                slot.in_flight = Some(id);
                Claim::Granted { epoch: slot.epoch }
            }
        }
    }
    pub(crate) fn abandon(&self) {
        let mut slot = lock(&self.inner);
        slot.epoch += 1;
        slot.in_flight = None;
    }
    pub(crate) fn epoch(&self) -> u64 {
        lock(&self.inner).epoch
    }
    pub(crate) fn answer(&self, called_in: u64, send: impl FnOnce()) -> Answered {
        let mut slot = lock(&self.inner);
        if slot.epoch != called_in {
            return Answered::Abandoned { epoch: slot.epoch };
        }
        slot.in_flight = None;
        send();
        Answered::Sent
    }
}
#[derive(Debug)]
pub(crate) struct Live<T> {
    pub(crate) session: Option<T>,
    pub(crate) in_txn: bool,
    seen: u64,
}
impl<T> Live<T> {
    pub(crate) fn new() -> Live<T> {
        Live { session: None, in_txn: false, seen: 0 }
    }
    pub(crate) fn reset(&mut self, epoch: u64) {
        self.session = None;
        self.in_txn = false;
        self.seen = epoch;
    }
    pub(crate) fn admit(&mut self, current: u64, called_in: u64) -> bool {
        self.catch_up(current);
        called_in == self.seen
    }
    pub(crate) fn catch_up(&mut self, current: u64) {
        if current != self.seen {
            self.reset(current);
        }
    }
}
#[derive(Debug, Default)]
pub(crate) struct Gate {
    ended: bool,
}
impl Gate {
    pub(crate) fn admits(&self) -> bool {
        !self.ended
    }
    pub(crate) fn wrote(&mut self, msg: &Up, ok: bool) {
        self.ended = matches!(msg, Up::Restart { .. } | Up::Failed { .. } | Up::Refused { .. });
        if !ok {
            self.ended = true;
        }
    }
}
