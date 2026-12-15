use crate::composer::RunCall;
use crate::replay::{Plan, ReplayGen, Step};
use generators::{BoxGen, Ctx, Event, Gen, Next, Op};
use history::{Entry, Event as HEvent, FaultStep};
use random::Choices;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use types::Phase;
pub const STREAM: &str = "cut";
pub const NOTE: &str = "cut";
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Point {
    pub intents: usize,
    pub faults: usize,
    pub branch: u64,
}
impl Point {
    #[must_use]
    pub fn at(k: usize, branch: u64) -> Point {
        Point { intents: k, faults: k, branch }
    }
    #[must_use]
    pub fn stream(&self) -> String {
        format!("{STREAM}/{}/{}/{}", self.intents, self.faults, self.branch)
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub point: Option<Point>,
    pub stream: String,
    pub transactions: usize,
    pub remaining_ns: u64,
    pub remaining_txns: Option<u64>,
    pub in_force: Vec<String>,
    pub draw: Option<crate::swarm::Draw>,
    pub recording: String,
}
#[derive(Debug, Clone)]
pub struct Cut {
    pub record: Record,
    pub plan: Plan,
    pub marker: usize,
    pub made: Vec<history::Bytes>,
}
fn position(entries: &[Entry], invokes: &[usize], k: usize) -> usize {
    match invokes.get(k) {
        Some(&p) => p,
        None => entries
            .iter()
            .position(|e| matches!(e.event, HEvent::Phase { phase: Phase::Heal }))
            .unwrap_or(entries.len()),
    }
}
fn installs(act: &faults::Act) -> Option<(&'static str, bool)> {
    use faults::Act;
    match act {
        Act::Partition(_) => Some(("partition", true)),
        Act::HealPartition { .. } => Some(("partition", false)),
        Act::Pause { .. } => Some(("pause", true)),
        Act::Resume { .. } => Some(("pause", false)),
        Act::Packet { .. } => Some(("packet", true)),
        Act::ClearPacket { .. } => Some(("packet", false)),
        Act::Clock { .. } => Some(("clock", true)),
        Act::ClockReset { .. } => Some(("clock", false)),
        Act::Kill { .. } | Act::PowerLoss { .. } | Act::Replace { .. } => None,
    }
}
pub fn cut(
    entries: &[Entry],
    point: Point,
    drive_ns: u64,
    drive_txns: Option<u64>,
) -> Result<Cut, String> {
    let invokes: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e.event, HEvent::Invoke { phase: Phase::Drive, .. }))
        .map(|(i, _)| i)
        .collect();
    let n = invokes.len();
    if point.intents > n {
        return Err(format!(
            "a cut after {} drive transactions: the recording has {n}",
            point.intents
        ));
    }
    if point.faults > point.intents {
        return Err(format!(
            "a cut keeping the faults before transaction {} and the intents before {}: faults \
             are kept no further than intents",
            point.faults, point.intents
        ));
    }
    let full = Plan::from_history(entries);
    let at_faults = position(entries, &invokes, point.faults);
    let at_intents = position(entries, &invokes, point.intents);
    let faults_part = Plan::from_history(&entries[..at_faults]);
    let marker = faults_part.steps.len();
    let mut steps = faults_part.steps.clone();
    steps.extend(
        full.steps
            .iter()
            .filter(|s| {
                matches!(
                    s, Step::Txn { ordinal, .. } if (point.faults..point.intents)
                    .contains(ordinal)
                )
            })
            .cloned(),
    );
    let plan = Plan {
        steps,
        outcomes: full.outcomes[..point.intents].to_vec(),
        incarnations: faults_part.incarnations,
        recorded: faults_part.recorded.clone(),
        anchored_kills: faults_part.anchored_kills,
        ballast: Plan::from_history(&entries[..at_intents]).ballast,
        builds: faults_part.builds.clone(),
    };
    let made = invokes[..point.intents]
        .iter()
        .filter_map(|&p| match &entries[p].event {
            HEvent::Invoke { intent, .. } => Some(intent.clone()),
            _ => None,
        })
        .collect();
    let started = entries
        .iter()
        .find(|e| matches!(e.event, HEvent::Phase { phase: Phase::Drive }))
        .map_or(0, |e| e.time_ns);
    let elapsed = if point.intents < n {
        entries[at_intents].time_ns.saturating_sub(started)
    } else {
        drive_ns
    };
    let mut in_force = BTreeSet::new();
    for e in &entries[..at_faults] {
        if let HEvent::FaultOp { op, .. } = &e.event
            && op.step == FaultStep::Invoke
            && let Ok(act) = op.detail.decode::<faults::Act>()
            && let Some((package, on)) = installs(&act)
        {
            if on {
                in_force.insert(package.to_string());
            } else {
                in_force.remove(package);
            }
        }
    }
    let record = Record {
        point: Some(point),
        stream: point.stream(),
        transactions: n,
        remaining_ns: drive_ns.saturating_sub(elapsed),
        remaining_txns: drive_txns.map(|t| t.saturating_sub(point.intents as u64)),
        in_force: in_force.into_iter().collect(),
        draw: None,
        recording: String::new(),
    };
    Ok(Cut { record, plan, marker, made })
}
impl Record {
    #[must_use]
    pub fn has_suffix(&self) -> bool {
        self.remaining_ns > 0 && self.remaining_txns != Some(0)
    }
}
#[derive(Clone)]
pub struct CutGen<I: generators::Payload> {
    prefix: ReplayGen<I>,
    marker: usize,
    marked: bool,
    suffix: Option<BoxGen<RunCall<I>>>,
    started: bool,
}
impl<I: generators::Payload> std::fmt::Debug for CutGen<I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CutGen")
            .field("marker", &self.marker)
            .field("marked", &self.marked)
            .field("started", &self.started)
            .finish_non_exhaustive()
    }
}
impl<I: generators::Payload> CutGen<I> {
    #[must_use]
    pub fn new(
        prefix: ReplayGen<I>,
        marker: usize,
        suffix: Option<BoxGen<RunCall<I>>>,
    ) -> CutGen<I> {
        CutGen { prefix, marker, marked: false, suffix, started: false }
    }
}
impl<I: generators::Payload> Gen for CutGen<I> {
    type Call = RunCall<I>;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let mut me = self.clone();
        if !me.marked && me.prefix.issued() >= me.marker {
            let fw = ctx.fault_worker();
            if !ctx.is_free(fw) {
                return Next::Pending(me);
            }
            me.marked = true;
            return Next::Op(Op::call(ctx.time(), fw, RunCall::Cut), me);
        }
        if !me.started && me.prefix.issued() >= me.prefix.len() {
            me.started = true;
        }
        if me.started {
            let Some(s) = &me.suffix else { return Next::Done };
            return match s.op(ctx, rng) {
                Next::Done => Next::Done,
                Next::Pending(g) => {
                    me.suffix = Some(g);
                    Next::Pending(me)
                }
                Next::Op(op, g) => {
                    me.suffix = Some(g);
                    Next::Op(op, me)
                }
            };
        }
        match me.prefix.op(ctx, rng) {
            Next::Done => {
                me.started = true;
                me.op(ctx, rng)
            }
            Next::Pending(g) => {
                me.prefix = g;
                if me.marked && me.prefix.issued() >= me.prefix.len() {
                    return me.op(ctx, rng);
                }
                Next::Pending(me)
            }
            Next::Op(op, g) => {
                me.prefix = g;
                Next::Op(op, me)
            }
        }
    }
    fn update(mut self, ctx: &Ctx, event: &Event<RunCall<I>>) -> Option<Self> {
        if !self.started {
            self.prefix = self.prefix.update(ctx, event)?;
            return Some(self);
        }
        self.suffix = match self.suffix.take() {
            Some(s) => Some(s.update(ctx, event)?),
            None => None,
        };
        Some(self)
    }
}
