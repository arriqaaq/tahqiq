use crate::damage::Active;
use history::{Entry, Event, FaultStep};
use std::collections::{BTreeMap, BTreeSet};
use types::{FaultClass, Incarnation, NodeId, Phase};
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub classes: Vec<FaultClass>,
    pub nodes: BTreeSet<NodeId>,
    pub start: u64,
    pub healed: Option<u64>,
    pub opens: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawWindow {
    pub open: u64,
    pub recovery: u64,
    pub close: u64,
    pub spans: Vec<Span>,
    pub refused: Vec<(u64, NodeId, String)>,
    pub wiped: Option<u64>,
}
impl RawWindow {
    #[must_use]
    pub fn classes(&self) -> Vec<FaultClass> {
        let set: BTreeSet<FaultClass> =
            self.spans.iter().flat_map(|s| s.classes.iter().copied()).collect();
        set.into_iter().collect()
    }
    #[must_use]
    pub fn nodes(&self) -> BTreeSet<NodeId> {
        self.spans.iter().flat_map(|s| s.nodes.iter().copied()).collect()
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seats(BTreeMap<NodeId, NodeId>);
impl Seats {
    #[must_use]
    pub fn of(entries: &[Entry]) -> Seats {
        let mut first: BTreeMap<NodeId, NodeId> = BTreeMap::new();
        for e in entries {
            if let Event::Replace { old, new } = &e.event {
                let seat = first.get(old).copied().unwrap_or(*old);
                first.insert(*new, seat);
            }
        }
        Seats(first)
    }
    #[must_use]
    pub fn count(&self, nodes: &BTreeSet<NodeId>) -> usize {
        nodes.iter().map(|n| self.0.get(n).unwrap_or(n)).collect::<BTreeSet<_>>().len()
    }
}
#[must_use]
pub fn members(entries: &[Entry]) -> usize {
    let launched: BTreeSet<NodeId> = entries
        .iter()
        .filter_map(|e| match &e.event {
            Event::Launch { node, .. } => Some(*node),
            _ => None,
        })
        .collect();
    let replaced = entries.iter().filter(|e| matches!(e.event, Event::Replace { .. })).count();
    launched.len().saturating_sub(replaced).max(1)
}
#[derive(Debug, Default)]
struct Ends {
    end: BTreeMap<(NodeId, Incarnation), u64>,
    killed: BTreeSet<(NodeId, Incarnation)>,
    powered_off: BTreeSet<(NodeId, Incarnation)>,
}
impl Ends {
    fn of(entries: &[Entry]) -> Ends {
        let mut ends = Ends::default();
        for e in entries {
            let key = match &e.event {
                Event::Kill { node, incarnation, .. } => {
                    ends.killed.insert((*node, *incarnation));
                    (*node, *incarnation)
                }
                Event::PowerLoss { node, incarnation, .. } => {
                    ends.powered_off.insert((*node, *incarnation));
                    (*node, *incarnation)
                }
                Event::Exit { node, incarnation, .. } => (*node, *incarnation),
                _ => continue,
            };
            let at = ends.end.entry(key).or_insert(e.index);
            *at = (*at).min(e.index);
        }
        ends
    }
    fn crash_classes(&self, key: (NodeId, Incarnation)) -> Vec<FaultClass> {
        if self.powered_off.contains(&key) {
            vec![FaultClass::PowerLoss]
        } else if self.killed.contains(&key) {
            vec![FaultClass::Kill]
        } else {
            vec![]
        }
    }
    fn disk_class(&self, key: (NodeId, Incarnation), class: FaultClass) -> FaultClass {
        if class == FaultClass::Kill && self.powered_off.contains(&key) {
            FaultClass::PowerLoss
        } else {
            class
        }
    }
}
#[must_use]
pub fn spans(entries: &[Entry]) -> Vec<Span> {
    let ends = Ends::of(entries);
    let mut all: BTreeSet<NodeId> = BTreeSet::new();
    let mut out: Vec<Span> = Vec::new();
    let mut unhealed_crash: BTreeMap<NodeId, Vec<usize>> = BTreeMap::new();
    let mut paused: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut partitions: Vec<usize> = Vec::new();
    let mut clocks: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut disk: BTreeMap<(NodeId, Incarnation), BTreeMap<FaultClass, usize>> = BTreeMap::new();
    let mut fault_op_nodes: BTreeMap<u64, Vec<NodeId>> = BTreeMap::new();
    let one = |classes: Vec<FaultClass>, node: NodeId, start: u64, opens: bool| Span {
        classes,
        nodes: [node].into_iter().collect(),
        start,
        healed: None,
        opens,
    };
    for e in entries {
        let i = e.index;
        match &e.event {
            Event::Kill { node, incarnation, .. }
            | Event::Exit { node, incarnation, .. }
            | Event::PowerLoss { node, incarnation, .. } => {
                let key = (*node, *incarnation);
                if ends.end.get(&key) == Some(&i) {
                    out.push(one(ends.crash_classes(key), *node, i, true));
                    unhealed_crash.entry(*node).or_default().push(out.len() - 1);
                }
            }
            Event::Launch { node, .. } => {
                all.insert(*node);
            }
            Event::Ready { node, .. } => {
                for s in unhealed_crash.remove(node).unwrap_or_default() {
                    out[s].healed = Some(i);
                }
            }
            Event::Replace { old, .. } => {
                all.remove(old);
                for s in unhealed_crash.remove(old).unwrap_or_default() {
                    out[s].healed = Some(i);
                }
            }
            Event::Pause { node, resumed: false } => {
                paused.entry(*node).or_insert_with(|| {
                    out.push(one(vec![FaultClass::Pause], *node, i, true));
                    out.len() - 1
                });
            }
            Event::Pause { node, resumed: true } => {
                if let Some(s) = paused.remove(node) {
                    out[s].healed = Some(i);
                }
            }
            Event::FaultOp { op, .. } => match op.step {
                FaultStep::Invoke => {
                    fault_op_nodes.insert(i, op.nodes.clone());
                }
                FaultStep::Complete { invoke } => {
                    fault_op_nodes.remove(&invoke);
                }
            },
            Event::Partition { healed: false, .. } => {
                let named: BTreeSet<NodeId> = fault_op_nodes.values().flatten().copied().collect();
                let nodes = if named.is_empty() { all.clone() } else { named };
                out.push(Span {
                    classes: vec![FaultClass::Partition],
                    nodes,
                    start: i,
                    healed: None,
                    opens: true,
                });
                partitions.push(out.len() - 1);
            }
            Event::Partition { healed: true, .. } => {
                for s in partitions.drain(..) {
                    out[s].healed = Some(i);
                }
            }
            Event::Clock { node, offset_ns, rate_ppb, drifted } => {
                let true_speed = rate_ppb.is_none_or(|r| r == 1_000_000_000);
                if *offset_ns == 0 && true_speed && !drifted {
                    if let Some(s) = clocks.remove(node) {
                        out[s].healed = Some(i);
                    }
                } else {
                    clocks.entry(*node).or_insert_with(|| {
                        out.push(one(vec![FaultClass::ClockJump], *node, i, false));
                        out.len() - 1
                    });
                }
            }
            Event::Fault { node, incarnation, .. } => {
                let key = (*node, *incarnation);
                let end = ends.end.get(&key).copied();
                let open = disk.entry(key).or_default();
                for class in e.event.fault_classes() {
                    let class = ends.disk_class(key, class);
                    open.entry(class).or_insert_with(|| {
                        let start = end.map_or(i, |end| i.min(end));
                        out.push(Span { healed: end, ..one(vec![class], *node, start, false) });
                        out.len() - 1
                    });
                }
            }
            _ => {}
        }
    }
    out.sort_by_key(|s| s.start);
    out
}
fn close_after(entries: &[Entry], from: u64) -> u64 {
    let mut reads: BTreeSet<u64> = BTreeSet::new();
    let mut close = from;
    for e in entries.iter().skip(usize::try_from(from).unwrap_or(usize::MAX)) {
        match &e.event {
            Event::Invoke { phase: Phase::Recovery, .. } => {
                reads.insert(e.index);
            }
            Event::Invoke { .. }
            | Event::Kill { .. }
            | Event::Exit { .. }
            | Event::Launch { .. }
            | Event::PowerLoss { .. }
            | Event::Pause { .. }
            | Event::Partition { .. }
            | Event::Refused { .. }
            | Event::Replace { .. }
            | Event::Restart { .. } => break,
            Event::Phase { phase } if *phase != Phase::Recovery => break,
            Event::Complete { invoke, .. } | Event::Abandon { invoke, .. }
                if reads.contains(invoke) =>
            {
                close = close.max(e.index);
            }
            _ => {}
        }
    }
    for e in entries.iter().skip(usize::try_from(close).unwrap_or(usize::MAX)) {
        if let Event::Complete { invoke, .. } | Event::Abandon { invoke, .. } = &e.event
            && reads.contains(invoke)
        {
            close = close.max(e.index);
        }
    }
    close
}
#[must_use]
pub fn attributed_refusals(entries: &[Entry], damage: &Active) -> BTreeSet<u64> {
    let mut failing: BTreeSet<(NodeId, Incarnation)> = BTreeSet::new();
    let mut out = BTreeSet::new();
    for e in entries {
        match &e.event {
            Event::Fault { node, incarnation, failed: true, .. } => {
                failing.insert((*node, *incarnation));
            }
            Event::Refused { node, incarnation, .. }
                if failing.contains(&(*node, *incarnation))
                    || damage.on(*node, e.index).is_some() =>
            {
                out.insert(e.index);
            }
            _ => {}
        }
    }
    out
}
#[must_use]
pub fn windows(entries: &[Entry], damage: &Active) -> Vec<RawWindow> {
    let spans = spans(entries);
    let attributed = attributed_refusals(entries, damage);
    let mut out: Vec<RawWindow> = Vec::new();
    let mut unhealed = false;
    for s in spans.iter().filter(|s| s.opens) {
        if let Some(w) = out.last_mut()
            && (unhealed || s.start <= w.close)
        {
            w.spans.push(s.clone());
            match s.healed {
                Some(h) if !unhealed => {
                    if h > w.recovery {
                        w.recovery = h;
                        w.close = close_after(entries, h);
                    }
                }
                _ => unhealed = true,
            }
            continue;
        }
        let Some(h) = s.healed else {
            unhealed = true;
            out.push(RawWindow {
                open: s.start,
                recovery: 0,
                close: 0,
                spans: vec![s.clone()],
                refused: vec![],
                wiped: None,
            });
            continue;
        };
        out.push(RawWindow {
            open: s.start,
            recovery: h,
            close: close_after(entries, h),
            spans: vec![s.clone()],
            refused: vec![],
            wiped: None,
        });
    }
    if unhealed {
        let last = entries.last().map_or(0, |e| e.index);
        let refuses = |w: &RawWindow| {
            entries
                .iter()
                .skip(usize::try_from(w.open).unwrap_or(usize::MAX))
                .any(|e| matches!(e.event, Event::Refused { .. }) && !attributed.contains(&e.index))
        };
        match out.last_mut() {
            Some(w) if refuses(w) => {
                w.recovery = last;
                w.close = last;
            }
            _ => {
                out.pop();
            }
        }
    }
    for w in &mut out {
        for s in spans.iter().filter(|s| !s.opens) {
            let active = s.start <= w.close && s.healed.is_none_or(|h| h >= w.open);
            if active {
                w.spans.push(s.clone());
            }
        }
        w.spans.sort_by_key(|s| s.start);
        for e in &entries[usize::try_from(w.open).unwrap_or(usize::MAX)
            ..=usize::try_from(w.recovery).unwrap_or(0).min(entries.len().saturating_sub(1))]
        {
            match &e.event {
                Event::Refused { node, refusal, .. } if !attributed.contains(&e.index) => {
                    w.refused.push((e.index, *node, refusal.clone()));
                }
                Event::Wipe { .. } => {
                    w.wiped.get_or_insert(e.index);
                }
                _ => {}
            }
        }
    }
    out
}
