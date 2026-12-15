use crate::act::{ClockChange, FaultCall};
use crate::partition::Menu;
use generators::{Body, Ctx, Event, Gen, Nanos, Next, Op};
use random::Choices;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;
use types::Scope;
pub trait Package: fmt::Debug + Send + Sync {
    fn name(&self) -> &'static str;
    fn start(&self, rng: &mut Choices) -> FaultCall;
    fn heal(&self) -> Option<FaultCall>;
    fn follow(&self, after: &FaultCall) -> Option<FaultCall> {
        let _ = after;
        None
    }
}
fn scope(scopes: &[Scope], rng: &mut Choices) -> Scope {
    if scopes.is_empty() { Scope::One } else { *rng.pick(scopes) }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionPackage {
    pub menu: Menu,
}
impl Package for PartitionPackage {
    fn name(&self) -> &'static str {
        "partition"
    }
    fn start(&self, rng: &mut Choices) -> FaultCall {
        let weights: Vec<u64> = self.menu.0.iter().map(|(_, w)| u64::from(*w)).collect();
        let i = rng.weighted(&weights);
        FaultCall::Partition { shape: self.menu.0[i].0 }
    }
    fn heal(&self) -> Option<FaultCall> {
        Some(FaultCall::HealPartition)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PausePackage {
    pub scopes: Vec<Scope>,
}
impl Package for PausePackage {
    fn name(&self) -> &'static str {
        "pause"
    }
    fn start(&self, rng: &mut Choices) -> FaultCall {
        FaultCall::Pause { scope: scope(&self.scopes, rng) }
    }
    fn heal(&self) -> Option<FaultCall> {
        Some(FaultCall::Resume)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacketPackage {
    pub scopes: Vec<Scope>,
}
impl Package for PacketPackage {
    fn name(&self) -> &'static str {
        "packet"
    }
    fn start(&self, rng: &mut Choices) -> FaultCall {
        FaultCall::Packet { scope: scope(&self.scopes, rng), profile: None }
    }
    fn heal(&self) -> Option<FaultCall> {
        Some(FaultCall::ClearPacket)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MembershipPackage {
    pub scopes: Vec<Scope>,
}
impl Package for MembershipPackage {
    fn name(&self) -> &'static str {
        crate::act::MEMBERSHIP
    }
    fn start(&self, rng: &mut Choices) -> FaultCall {
        FaultCall::Replace { scope: scope(&self.scopes, rng) }
    }
    fn heal(&self) -> Option<FaultCall> {
        None
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillPackage {
    pub scopes: Vec<Scope>,
}
impl Package for KillPackage {
    fn name(&self) -> &'static str {
        "kill"
    }
    fn start(&self, rng: &mut Choices) -> FaultCall {
        FaultCall::Kill { scope: scope(&self.scopes, rng) }
    }
    fn heal(&self) -> Option<FaultCall> {
        None
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerPackage {
    pub scopes: Vec<Scope>,
}
impl Package for PowerPackage {
    fn name(&self) -> &'static str {
        "power"
    }
    fn start(&self, rng: &mut Choices) -> FaultCall {
        FaultCall::PowerLoss { scope: scope(&self.scopes, rng) }
    }
    fn heal(&self) -> Option<FaultCall> {
        None
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Timing {
    pub gap: [Nanos; 2],
    pub hold: [Nanos; 2],
    pub again: f64,
    pub resync: Nanos,
}
impl Default for Timing {
    fn default() -> Timing {
        let ms = 1_000_000;
        Timing {
            gap: [200 * ms, 2_000 * ms],
            hold: [100 * ms, 3_000 * ms],
            again: 0.2,
            resync: 500 * ms,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Fault { resync: bool },
    Follow(FaultCall),
    Heal,
}
#[derive(Debug, Clone)]
pub struct PackageGen {
    package: Arc<dyn Package>,
    timing: Timing,
    step: Step,
    since: Option<Nanos>,
    expect: Option<FaultCall>,
    rng: Choices,
}
impl PackageGen {
    pub fn new(package: Arc<dyn Package>, timing: Timing, rng: Choices) -> PackageGen {
        PackageGen {
            package,
            timing,
            step: Step::Fault { resync: false },
            since: None,
            expect: None,
            rng,
        }
    }
    #[must_use]
    pub fn healing(mut self) -> PackageGen {
        if self.package.heal().is_some() {
            self.step = Step::Heal;
        }
        self
    }
}
fn between(range: [Nanos; 2], rng: &mut Choices) -> Nanos {
    let [lo, hi] = range;
    let lo = lo.max(1);
    rng.log_uniform(lo, hi.max(lo))
}
impl Gen for PackageGen {
    type Call = FaultCall;
    fn op(&self, ctx: &Ctx, _: &mut Choices) -> Next<Self> {
        let w = ctx.fault_worker();
        let mut own = self.rng.clone();
        let rng = &mut own;
        let since = self.since.unwrap_or(ctx.time());
        if self.expect.is_some() || !ctx.is_free(w) {
            return Next::Pending(self.clone());
        }
        let t = &self.timing;
        let after = || {
            if self.package.heal().is_some() { Step::Heal } else { Step::Fault { resync: false } }
        };
        let (delay, call, step) = match &self.step {
            Step::Fault { resync } => {
                let delay =
                    if *resync { rng.range(1, t.resync.max(1)) } else { between(t.gap, rng) };
                let call = self.package.start(rng);
                let step = self.package.follow(&call).map_or_else(after, Step::Follow);
                (delay, call, step)
            }
            Step::Follow(call) => (0, call.clone(), after()),
            Step::Heal => {
                let delay = between(t.hold, rng);
                let Some(heal) = self.package.heal() else { return Next::Pending(self.clone()) };
                let resync = rng.chance(t.again);
                (delay, heal, Step::Fault { resync })
            }
        };
        let op =
            Op { time: since.saturating_add(delay), worker: w, body: Body::Call(call.clone()) };
        Next::Op(op, PackageGen { step, expect: Some(call), rng: own, ..self.clone() })
    }
    fn update(mut self, ctx: &Ctx, event: &Event<FaultCall>) -> Option<Self> {
        if self.since.is_none() {
            self.since = Some(ctx.time());
        }
        if let Event::Completed { body: Body::Call(c), .. } = event
            && self.expect.as_ref() == Some(c)
        {
            self.since = Some(ctx.time());
            self.expect = None;
        }
        Some(self)
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClockPackage {
    pub scopes: Vec<Scope>,
    pub offset: [u64; 2],
    pub rates: Vec<i64>,
    pub rate_chance: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoy_rate: Option<i64>,
}
impl Default for ClockPackage {
    fn default() -> ClockPackage {
        let ms = 1_000_000;
        ClockPackage {
            scopes: vec![Scope::One, Scope::Minority],
            offset: [10 * ms, 60_000 * ms],
            rates: vec![500_000_000, 900_000_000, 1_100_000_000, 2_000_000_000],
            rate_chance: 0.5,
            decoy_rate: None,
        }
    }
}
impl Package for ClockPackage {
    fn name(&self) -> &'static str {
        "clock"
    }
    fn start(&self, rng: &mut Choices) -> FaultCall {
        let scope = scope(&self.scopes, rng);
        let change = if !self.rates.is_empty() && rng.chance(self.rate_chance) {
            ClockChange::Rate(*rng.pick(&self.rates))
        } else {
            let [lo, hi] = self.offset;
            let size =
                i64::try_from(rng.log_uniform(lo.max(1), hi.max(lo.max(1)))).unwrap_or(i64::MAX);
            ClockChange::Offset(if rng.chance(0.5) { size } else { -size })
        };
        FaultCall::Clock { scope, change }
    }
    fn heal(&self) -> Option<FaultCall> {
        Some(FaultCall::ClockReset)
    }
    fn follow(&self, after: &FaultCall) -> Option<FaultCall> {
        match (after, self.decoy_rate) {
            (FaultCall::Clock { scope, change: ClockChange::Offset(_) }, Some(r)) => {
                Some(FaultCall::Clock { scope: *scope, change: ClockChange::Rate(r) })
            }
            _ => None,
        }
    }
}
