use crate::policy::FsOp;
use random::Choices;
use std::collections::BTreeMap;
use std::time::Duration;
use types::FsOpKind;
pub trait Latency: Send {
    fn delay(&mut self, op: &FsOp) -> Duration;
}
#[derive(Debug, Clone, Copy, Default)]
pub struct Instant;
impl Latency for Instant {
    fn delay(&mut self, _: &FsOp) -> Duration {
        Duration::ZERO
    }
}
#[derive(Debug)]
pub struct Table {
    max: BTreeMap<FsOpKind, Duration>,
    choices: Choices,
}
impl Table {
    #[must_use]
    pub fn new(max: BTreeMap<FsOpKind, Duration>, choices: Choices) -> Table {
        Table { max, choices }
    }
}
impl Latency for Table {
    fn delay(&mut self, op: &FsOp) -> Duration {
        let Some(m) = self.max.get(&op.kind) else { return Duration::ZERO };
        let micros = u64::try_from(m.as_micros()).unwrap_or(u64::MAX);
        if micros == 0 {
            return Duration::ZERO;
        }
        Duration::from_micros(self.choices.choose(micros + 1))
    }
}
#[derive(Debug)]
pub struct Sometimes {
    chance: f64,
    max: Duration,
    choices: Choices,
}
impl Sometimes {
    #[must_use]
    pub fn new(chance: f64, max: Duration, choices: Choices) -> Sometimes {
        Sometimes { chance, max, choices }
    }
}
impl Latency for Sometimes {
    fn delay(&mut self, _: &FsOp) -> Duration {
        let micros = u64::try_from(self.max.as_micros()).unwrap_or(u64::MAX);
        if micros == 0 || !self.choices.chance(self.chance) {
            return Duration::ZERO;
        }
        Duration::from_micros(self.choices.choose(micros + 1))
    }
}
