use history::{Entry, Event, FaultStep};
use std::collections::{BTreeMap, BTreeSet};
use types::{Contract, FaultClass, Incarnation, NodeId, Phase, Survival};
#[derive(Debug, Clone)]
struct Fault {
    classes: Vec<FaultClass>,
    nodes: BTreeSet<NodeId>,
    start: u64,
    healed: Option<u64>,
    opens: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derived {
    pub open: u64,
    pub recovery: u64,
    pub close: u64,
    pub synced: bool,
    pub prefix: bool,
    pub emptied: bool,
}
#[derive(Default)]
struct Ends {
    powered: BTreeSet<(NodeId, Incarnation)>,
    killed: BTreeSet<(NodeId, Incarnation)>,
    ended: BTreeMap<(NodeId, Incarnation), u64>,
}
impl Ends {
    fn of(entries: &[Entry]) -> Ends {
        let mut ends = Ends::default();
        for e in entries {
            match &e.event {
                Event::PowerLoss { node, incarnation, .. } => {
                    ends.powered.insert((*node, *incarnation));
                    ends.ended.entry((*node, *incarnation)).or_insert(e.index);
                }
                Event::Kill { node, incarnation, .. } => {
                    ends.killed.insert((*node, *incarnation));
                    ends.ended.entry((*node, *incarnation)).or_insert(e.index);
                }
                Event::Exit { node, incarnation, .. } => {
                    ends.ended.entry((*node, *incarnation)).or_insert(e.index);
                }
                _ => {}
            }
        }
        ends
    }
    fn class(&self, at: (NodeId, Incarnation), class: FaultClass) -> FaultClass {
        if class == FaultClass::Kill && self.powered.contains(&at) {
            FaultClass::PowerLoss
        } else {
            class
        }
    }
}
fn faults(entries: &[Entry]) -> Vec<Fault> {
    let ends = Ends::of(entries);
    let mut every: BTreeSet<NodeId> = BTreeSet::new();
    let mut out: Vec<Fault> = Vec::new();
    let single = |classes: Vec<FaultClass>, node: NodeId, start: u64, opens: bool| Fault {
        classes,
        nodes: BTreeSet::from([node]),
        start,
        healed: None,
        opens,
    };
    let mut crashes: BTreeSet<(NodeId, Incarnation)> = BTreeSet::new();
    let mut down: BTreeMap<NodeId, Vec<usize>> = BTreeMap::new();
    let mut paused: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut cut: Vec<usize> = Vec::new();
    let mut skewed: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut failing: BTreeSet<(NodeId, Incarnation, FaultClass)> = BTreeSet::new();
    let mut in_flight: BTreeMap<u64, Vec<NodeId>> = BTreeMap::new();
    for e in entries {
        let at = e.index;
        match &e.event {
            Event::Kill { node, incarnation, .. }
            | Event::Exit { node, incarnation, .. }
            | Event::PowerLoss { node, incarnation, .. } => {
                if crashes.insert((*node, *incarnation)) {
                    let id = (*node, *incarnation);
                    let classes = if ends.powered.contains(&id) {
                        vec![FaultClass::PowerLoss]
                    } else if ends.killed.contains(&id) {
                        vec![FaultClass::Kill]
                    } else {
                        Vec::new()
                    };
                    out.push(single(classes, *node, at, true));
                    down.entry(*node).or_default().push(out.len() - 1);
                }
            }
            Event::Fault { node, incarnation, .. } => {
                let id = (*node, *incarnation);
                for class in e.event.fault_classes() {
                    let class = ends.class(id, class);
                    if failing.insert((*node, *incarnation, class)) {
                        let mut f = single(vec![class], *node, at, false);
                        f.healed = ends.ended.get(&id).map(|&end| end.max(at));
                        out.push(f);
                    }
                }
            }
            Event::Launch { node, .. } => {
                every.insert(*node);
            }
            Event::Ready { node, .. } => {
                for f in down.remove(node).unwrap_or_default() {
                    out[f].healed = Some(at);
                }
            }
            Event::Replace { old, .. } => {
                every.remove(old);
                for f in down.remove(old).unwrap_or_default() {
                    out[f].healed = Some(at);
                }
            }
            Event::Pause { node, resumed } => {
                if *resumed {
                    if let Some(f) = paused.remove(node) {
                        out[f].healed = Some(at);
                    }
                } else if !paused.contains_key(node) {
                    out.push(single(vec![FaultClass::Pause], *node, at, true));
                    paused.insert(*node, out.len() - 1);
                }
            }
            Event::FaultOp { op, .. } => match op.step {
                FaultStep::Invoke => {
                    in_flight.insert(at, op.nodes.clone());
                }
                FaultStep::Complete { invoke } => {
                    in_flight.remove(&invoke);
                }
            },
            Event::Partition { healed, .. } => {
                if *healed {
                    for f in cut.drain(..) {
                        out[f].healed = Some(at);
                    }
                } else {
                    let named: BTreeSet<NodeId> = in_flight.values().flatten().copied().collect();
                    out.push(Fault {
                        classes: vec![FaultClass::Partition],
                        nodes: if named.is_empty() { every.clone() } else { named },
                        start: at,
                        healed: None,
                        opens: true,
                    });
                    cut.push(out.len() - 1);
                }
            }
            Event::Clock { node, offset_ns, rate_ppb, drifted } => {
                let off =
                    *offset_ns != 0 || rate_ppb.is_some_and(|r| r != 1_000_000_000) || *drifted;
                if off {
                    if !skewed.contains_key(node) {
                        out.push(single(vec![FaultClass::ClockJump], *node, at, false));
                        skewed.insert(*node, out.len() - 1);
                    }
                } else if let Some(f) = skewed.remove(node) {
                    out[f].healed = Some(at);
                }
            }
            _ => {}
        }
    }
    out
}
fn recovery_reads_end(entries: &[Entry], from: u64) -> u64 {
    let mut reads: BTreeSet<u64> = BTreeSet::new();
    let mut end = from;
    let mut done = false;
    for e in entries.iter().filter(|e| e.index >= from) {
        match &e.event {
            Event::Complete { invoke, .. } | Event::Abandon { invoke, .. }
                if reads.contains(invoke) =>
            {
                end = end.max(e.index);
            }
            _ if done => {}
            Event::Invoke { phase, .. } => {
                if *phase == Phase::Recovery {
                    reads.insert(e.index);
                } else {
                    done = true;
                }
            }
            Event::Phase { phase } if *phase != Phase::Recovery => done = true,
            Event::Kill { .. }
            | Event::Exit { .. }
            | Event::Launch { .. }
            | Event::PowerLoss { .. }
            | Event::Pause { .. }
            | Event::Partition { .. }
            | Event::Refused { .. }
            | Event::Replace { .. }
            | Event::Restart { .. } => done = true,
            _ => {}
        }
    }
    end
}
fn explained_refusals(entries: &[Entry], contract: &Contract) -> BTreeSet<u64> {
    let mut failing: BTreeSet<(NodeId, Incarnation)> = BTreeSet::new();
    let mut damaged: BTreeMap<NodeId, Vec<(u64, bool)>> = BTreeMap::new();
    let mut out = BTreeSet::new();
    for e in entries {
        match &e.event {
            Event::Fault { node, incarnation, failed: true, .. } => {
                failing.insert((*node, *incarnation));
            }
            Event::Damage { node, id, how, .. } if contract.detects(how.damage()) => {
                damaged.entry(*node).or_default().push((*id, true));
            }
            Event::DamageCleared { node, id, .. } => {
                if let Some(d) = damaged
                    .get_mut(node)
                    .and_then(|v| v.iter_mut().find(|(i, active)| i == id && *active))
                {
                    d.1 = false;
                }
            }
            Event::Refused { node, incarnation, .. } => {
                let active = damaged.get(node).is_some_and(|v| v.iter().any(|d| d.1));
                if failing.contains(&(*node, *incarnation)) || active {
                    out.insert(e.index);
                }
            }
            _ => {}
        }
    }
    out
}
struct Building {
    open: u64,
    recovery: u64,
    close: u64,
    faults: Vec<Fault>,
}
#[must_use]
pub fn derive(entries: &[Entry], contract: &Contract, embedded: bool) -> Vec<Derived> {
    let all = faults(entries);
    let explained = explained_refusals(entries, contract);
    let mut built: Vec<Building> = Vec::new();
    let mut never_healed = false;
    for f in all.iter().filter(|f| f.opens) {
        if let Some(w) = built.last_mut()
            && (never_healed || f.start <= w.close)
        {
            w.faults.push(f.clone());
            match f.healed {
                Some(h) if !never_healed && h > w.recovery => {
                    w.recovery = h;
                    w.close = recovery_reads_end(entries, h);
                }
                Some(_) if !never_healed => {}
                _ => never_healed = true,
            }
            continue;
        }
        let (recovery, close) = match f.healed {
            Some(h) => (h, recovery_reads_end(entries, h)),
            None => {
                never_healed = true;
                (0, 0)
            }
        };
        built.push(Building { open: f.start, recovery, close, faults: vec![f.clone()] });
    }
    let refused_from = |from: u64| {
        entries.iter().any(|e| {
            e.index >= from
                && matches!(e.event, Event::Refused { .. })
                && !explained.contains(&e.index)
        })
    };
    if never_healed {
        let end = entries.last().map_or(0, |e| e.index);
        match built.last_mut() {
            Some(w) if refused_from(w.open) => {
                w.recovery = end;
                w.close = end;
            }
            _ => {
                built.pop();
            }
        }
    }
    let launched = entries
        .iter()
        .filter_map(|e| if let Event::Launch { node, .. } = &e.event { Some(*node) } else { None })
        .collect::<BTreeSet<_>>()
        .len();
    let replaced = entries.iter().filter(|e| matches!(e.event, Event::Replace { .. })).count();
    let n = launched.saturating_sub(replaced).max(1);
    let mut seat: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    for e in entries {
        if let Event::Replace { old, new } = &e.event {
            let first = *seat.get(old).unwrap_or(old);
            seat.insert(*new, first);
        }
    }
    built
        .into_iter()
        .map(|mut w| {
            for f in all.iter().filter(|f| !f.opens) {
                if f.start <= w.close && f.healed.is_none_or(|h| h >= w.open) {
                    w.faults.push(f.clone());
                }
            }
            let classes: Vec<FaultClass> = w
                .faults
                .iter()
                .flat_map(|f| f.classes.iter().copied())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let touched = w
                .faults
                .iter()
                .flat_map(|f| f.nodes.iter())
                .map(|n| *seat.get(n).unwrap_or(n))
                .collect::<BTreeSet<_>>();
            let level = if classes.is_empty() {
                Some(Survival::Synced)
            } else {
                contract.combined(&classes, touched.len(), n).map(|c| c.level)
            };
            let emptied = entries.iter().any(|e| {
                e.index >= w.open
                    && e.index <= w.recovery
                    && match e.event {
                        Event::Refused { .. } => embedded && !explained.contains(&e.index),
                        Event::Wipe { .. } => true,
                        _ => false,
                    }
            });
            Derived {
                open: w.open,
                recovery: w.recovery,
                close: w.close,
                synced: level == Some(Survival::Synced),
                prefix: matches!(level, Some(Survival::Synced | Survival::Prefix)),
                emptied,
            }
        })
        .collect()
}
