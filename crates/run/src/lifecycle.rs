use check::verdict::Finding;
use history::{Entry, Event, KillCause, Outcome};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use types::{ClassFamily, Contract, Fingerprint, Incarnation, NodeId, Phase};
use workloads::Workload;
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stats {
    pub entries: u64,
    pub invoked: u64,
    pub ok: u64,
    pub fail: u64,
    pub info: u64,
    pub incarnations: u64,
    pub kills: u64,
    #[serde(default)]
    pub power_losses: u64,
    #[serde(default)]
    pub shapes: std::collections::BTreeMap<String, u64>,
    #[serde(default)]
    pub phase_kills: std::collections::BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<u64>,
}
pub trait Intents: std::fmt::Debug + Send + Sync {
    fn read_only(&self, cbor: &[u8]) -> Option<bool>;
}
#[derive(Clone)]
pub struct IntentsOf<W>(pub W);
impl<W: Workload> std::fmt::Debug for IntentsOf<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IntentsOf({})", W::NAME)
    }
}
impl<W: Workload> Intents for IntentsOf<W> {
    fn read_only(&self, cbor: &[u8]) -> Option<bool> {
        let i = ciborium::from_reader::<W::Intent, _>(cbor).ok()?;
        Some(self.0.read_only(&i))
    }
}
#[derive(Debug, Clone)]
pub struct Inputs {
    pub intents: std::sync::Arc<dyn Intents>,
    pub contract: Contract,
    pub max_vacuous: u32,
    pub child_after: Option<u64>,
}
#[derive(Debug, Clone)]
struct Txn {
    phase: Phase,
    writes: Option<bool>,
}
#[derive(Debug, Clone, Default)]
pub struct Lifecycle {
    pub findings: Vec<Finding>,
    pub stats: Stats,
}
#[must_use]
pub fn check(entries: &[Entry], inputs: &Inputs) -> Lifecycle {
    let mut c = Checker::new(entries, inputs);
    c.lifecycle();
    c.finish()
}
#[must_use]
pub fn stall(entries: &[Entry], inputs: &Inputs) -> Option<(u64, Option<u64>)> {
    Checker::new(entries, inputs).stall().map(|(at, _, since)| (at, since))
}
struct Checker<'a> {
    entries: &'a [Entry],
    inputs: &'a Inputs,
    txns: BTreeMap<u64, Txn>,
    found: Vec<Finding>,
    unknown: Option<Finding>,
    stats: Stats,
}
#[derive(Debug, Default)]
struct KillPhases {
    not_ready: BTreeSet<NodeId>,
    upgrading: bool,
    in_call: BTreeMap<NodeId, &'static str>,
    kills: BTreeMap<String, u64>,
}
impl KillPhases {
    fn on(&mut self, event: &Event) {
        match event {
            Event::Launch { node, .. } => {
                self.not_ready.insert(*node);
            }
            Event::Ready { node, .. } => {
                self.not_ready.remove(node);
            }
            Event::FaultOp { op, .. } => {
                let open = op.step == history::FaultStep::Invoke;
                let call = match op.kind.0.as_str() {
                    faults::act::UPGRADE => {
                        self.upgrading = open;
                        None
                    }
                    faults::act::MAINTAIN => Some("maintaining"),
                    faults::act::SHUTDOWN => Some("shutting-down"),
                    _ => None,
                };
                for n in call.iter().flat_map(|_| &op.nodes) {
                    match call {
                        Some(phase) if open => self.in_call.insert(*n, phase),
                        _ => self.in_call.remove(n),
                    };
                }
            }
            Event::Kill { node, cause, .. } => {
                if let Some(phase) = self.phase(*node, cause) {
                    *self.kills.entry(phase.to_string()).or_default() += 1;
                }
            }
            _ => {}
        }
    }
    fn phase(&self, node: NodeId, cause: &KillCause) -> Option<&'static str> {
        match cause {
            KillCause::Heal => return None,
            KillCause::Other(c) if c == "end-of-run" || c == "harness" => return None,
            KillCause::Maintain => return Some("maintaining"),
            KillCause::Shutdown => return Some("shutting-down"),
            _ => {}
        }
        Some(match (self.in_call.get(&node), self.not_ready.contains(&node)) {
            (Some(phase), _) => phase,
            (None, true) if self.upgrading => "upgrading",
            (None, true) => "recovering",
            (None, false) => "serving",
        })
    }
}
fn fp(source: &str, clause: &str, class: &str, family: ClassFamily) -> Fingerprint {
    Fingerprint::new(source, clause, class, family)
}
impl<'a> Checker<'a> {
    fn new(entries: &'a [Entry], inputs: &'a Inputs) -> Checker<'a> {
        let mut txns = BTreeMap::new();
        let mut stats = Stats { entries: entries.len() as u64, ..Stats::default() };
        let mut phases = KillPhases::default();
        for e in entries {
            phases.on(&e.event);
            match &e.event {
                Event::Invoke { intent, phase, .. } => {
                    stats.invoked += 1;
                    let writes = inputs.intents.read_only(intent.as_slice()).map(|r| !r);
                    txns.insert(e.index, Txn { phase: *phase, writes });
                }
                Event::Complete { completion, .. } => match completion.outcome {
                    Outcome::Ok => stats.ok += 1,
                    Outcome::Fail => stats.fail += 1,
                    Outcome::Info => stats.info += 1,
                },
                Event::Abandon { .. } => stats.info += 1,
                Event::Launch { .. } => stats.incarnations += 1,
                Event::Kill { .. } => stats.kills += 1,
                Event::PowerLoss { image, .. } => {
                    stats.power_losses += 1;
                    let shape = image
                        .decode::<disk::model::CrashRecord>()
                        .map_or("undecodable", |r| r.plan.shape.name());
                    *stats.shapes.entry(shape.to_string()).or_default() += 1;
                }
                _ => {}
            }
        }
        stats.phase_kills = phases.kills;
        Checker { entries, inputs, txns, found: Vec::new(), unknown: None, stats }
    }
    fn fail(&mut self, fingerprint: Fingerprint, at: u64, detail: String) {
        self.found.push(Finding::invalid(fingerprint, at, detail));
    }
    fn lifecycle(&mut self) {
        #[derive(Default)]
        struct Span {
            launch: u64,
            ready: Option<u64>,
            kill: Option<(u64, KillCause)>,
            restart: Option<u64>,
            refused: Option<(u64, String)>,
            driver_failure: Option<(u64, String)>,
            fault: bool,
            shutdown: bool,
            exit: Option<(u64, Option<i32>, Option<i32>)>,
            ok: bool,
        }
        let mut spans: BTreeMap<(NodeId, Incarnation), Span> = BTreeMap::new();
        let mut order: Vec<(NodeId, Incarnation)> = Vec::new();
        let mut current: BTreeMap<NodeId, Incarnation> = BTreeMap::new();
        for e in self.entries {
            let i = e.index;
            match &e.event {
                Event::Launch { node, incarnation, .. } => {
                    spans.insert((*node, *incarnation), Span { launch: i, ..Span::default() });
                    order.push((*node, *incarnation));
                    current.insert(*node, *incarnation);
                }
                Event::Ready { node, incarnation } => {
                    if let Some(s) = spans.get_mut(&(*node, *incarnation)) {
                        s.ready = Some(i);
                    }
                }
                Event::Kill { node, incarnation, cause, .. } => {
                    if let Some(s) = spans.get_mut(&(*node, *incarnation)) {
                        s.kill.get_or_insert((i, cause.clone()));
                    }
                }
                Event::Restart { node, incarnation, .. } => {
                    if let Some(s) = spans.get_mut(&(*node, *incarnation)) {
                        s.restart.get_or_insert(i);
                    }
                }
                Event::Refused { node, incarnation, refusal } => {
                    if let Some(s) = spans.get_mut(&(*node, *incarnation)) {
                        s.refused = Some((i, refusal.clone()));
                    }
                }
                Event::Fault { node, incarnation, .. } => {
                    if let Some(s) = spans.get_mut(&(*node, *incarnation)) {
                        s.fault = true;
                    }
                }
                Event::FaultOp { op, .. }
                    if op.kind.0 == faults::act::SHUTDOWN
                        && op.step == history::FaultStep::Invoke =>
                {
                    for node in &op.nodes {
                        if let Some(inc) = current.get(node)
                            && let Some(s) = spans.get_mut(&(*node, *inc))
                        {
                            s.shutdown = true;
                        }
                    }
                }
                Event::Note { node: Some(node), kind, detail } if kind == "driver-failure" => {
                    let what = detail.decode::<String>().unwrap_or_default();
                    if let Some(inc) = current.get(node)
                        && let Some(s) = spans.get_mut(&(*node, *inc))
                    {
                        s.driver_failure = Some((i, what));
                    }
                }
                Event::Exit { node, incarnation, code, signal, .. } => {
                    if let Some(s) = spans.get_mut(&(*node, *incarnation)) {
                        s.exit = Some((i, *code, *signal));
                    }
                }
                Event::Complete { invoke, completion, .. } if completion.outcome == Outcome::Ok => {
                    if let Some(inv) =
                        self.entries.get(usize::try_from(*invoke).unwrap_or(usize::MAX))
                        && let Event::Invoke { node: Some(node), .. } = &inv.event
                        && let Some(inc) = current.get(node)
                        && let Some(s) = spans.get_mut(&(*node, *inc))
                    {
                        s.ok = true;
                    }
                }
                _ => {}
            }
        }
        let damage = check::damage::Active::from_history(self.entries, &self.inputs.contract);
        let explained = check::survival::windows::attributed_refusals(self.entries, &damage);
        let mut streak = 0u32;
        let mut any_ok = false;
        for id in &order {
            let s = &spans[id];
            let (node, inc) = *id;
            if let Some((at, KillCause::ReadyTimeout)) = &s.kill {
                let excused = s.fault;
                if !excused {
                    self.fail(
                        fp("lifecycle", "recovery", "recovery-hung", ClassFamily::Lifecycle),
                        *at,
                        format!("node {node} incarnation {inc} was not ready in time"),
                    );
                }
            }
            if let Some((at, what)) = &s.driver_failure {
                self.fail(
                    fp("lifecycle", "exits", "driver", ClassFamily::Lifecycle),
                    *at,
                    format!("node {node} incarnation {inc}: {what}"),
                );
            }
            if let Some(r) = s.restart
                && !s.fault
            {
                self.fail(
                    fp("lifecycle", "exits", "restart", ClassFamily::Lifecycle),
                    r,
                    format!(
                        "node {node} incarnation {inc} asked to restart with no fault injected"
                    ),
                );
            }
            if let Some((at, code, signal)) = s.exit {
                let killed = s.kill.as_ref().is_some_and(|(k, _)| *k < at) && signal == Some(9);
                let orderly = ((s.restart.is_some() || s.shutdown) && code == Some(0))
                    || s.refused.is_some()
                    || s.driver_failure.is_some();
                if !killed && !orderly {
                    let how = match (code, signal) {
                        (Some(c), _) => format!("exit code {c}"),
                        (_, Some(sig)) => format!("signal {sig}"),
                        _ => "an unknown status".into(),
                    };
                    self.fail(
                        fp("lifecycle", "exits", "crash", ClassFamily::Lifecycle),
                        at,
                        format!("node {node} incarnation {inc} ended by itself with {how}"),
                    );
                }
            }
            any_ok |= s.ok;
            let refused_explained =
                s.refused.as_ref().is_some_and(|(at, _)| explained.contains(at));
            if s.exit.is_some() && !refused_explained {
                streak = if s.ok { 0 } else { streak + 1 };
                if streak >= self.inputs.max_vacuous && self.unknown.is_none() {
                    self.unknown = Some(Finding::unknown(
                        fp("lifecycle", "vacuity", "vacuous", ClassFamily::Lifecycle),
                        s.launch,
                        format!("{streak} incarnations in a row completed nothing ok"),
                    ));
                }
            }
        }
        if !any_ok && self.unknown.is_none() {
            self.unknown = Some(Finding::unknown(
                fp("lifecycle", "vacuity", "vacuous", ClassFamily::Lifecycle),
                0,
                "no operation completed ok",
            ));
        }
        if let Some(after) = self.inputs.child_after
            && self.unknown.is_none()
        {
            let own_ok = self.entries.iter().any(|e| match &e.event {
                Event::Complete { invoke, completion, .. } => {
                    completion.outcome == Outcome::Ok && *invoke > after
                }
                _ => false,
            });
            let own_refused = spans
                .values()
                .filter_map(|s| s.refused.as_ref())
                .any(|(at, _)| *at > after && explained.contains(at));
            if !own_ok && !own_refused {
                self.unknown = Some(Finding::unknown(
                    fp("lifecycle", "vacuity", "vacuous", ClassFamily::Lifecycle),
                    after,
                    format!(
                        "the child completed no operation ok after its prefix (entry {after}), \
                         and no open was refused for damage or a fault"
                    ),
                ));
            }
        }
        if let Some((at, ns, _)) = self.stall() {
            self.fail(
                fp("lifecycle", "progress", "stall", ClassFamily::Lifecycle),
                at,
                format!("writes outstanding, none acknowledged, for {} ms", ns / 1_000_000),
            );
        }
    }
    fn stall(&self) -> Option<(u64, u64, Option<u64>)> {
        let bound = u64::try_from(self.inputs.contract.progress?.as_nanos()).ok()?;
        let mut writes = BTreeSet::new();
        let mut fault = true;
        let mut accum = 0u64;
        let mut since = 0u64;
        let mut reset: Option<u64> = None;
        for e in self.entries {
            if !writes.is_empty() && !fault {
                accum = accum.saturating_add(e.time_ns.saturating_sub(since));
            }
            since = since.max(e.time_ns);
            if accum >= bound {
                return Some((e.index, accum, reset));
            }
            match &e.event {
                Event::Invoke { .. } => {
                    if let Some(t) = self.txns.get(&e.index)
                        && t.phase == Phase::Drive
                        && t.writes == Some(true)
                    {
                        writes.insert(e.index);
                    }
                }
                Event::Complete { invoke, completion, .. } => {
                    if writes.remove(invoke) && completion.outcome == Outcome::Ok {
                        accum = 0;
                        reset = Some(e.index);
                    }
                }
                Event::Abandon { invoke, .. } => {
                    writes.remove(invoke);
                }
                Event::Decision { stream, value: history::DecisionValue::Data(p) }
                    if stream.0 == check::ballast::STREAM =>
                {
                    match p.decode::<check::ballast::Record>() {
                        Ok(check::ballast::Record::Write { .. }) => {
                            writes.insert(e.index);
                        }
                        Ok(check::ballast::Record::Done { op, outcome, .. })
                            if writes.remove(&op) && outcome == Outcome::Ok =>
                        {
                            accum = 0;
                            reset = Some(e.index);
                        }
                        _ => {}
                    }
                }
                Event::FaultOp { op, .. } if op.step == history::FaultStep::Invoke => {
                    fault = true;
                }
                Event::Launch { .. } | Event::Exit { .. } => fault = true,
                Event::Ready { .. } => fault = false,
                _ => {}
            }
        }
        None
    }
    fn finish(self) -> Lifecycle {
        let mut findings = self.found;
        findings.extend(self.unknown);
        Lifecycle { findings, stats: self.stats }
    }
}
