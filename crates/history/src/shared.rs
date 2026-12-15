use crate::event::{Entry, Event, EventKind};
use crate::fold::{Fold, Merge};
use crate::observed::Outcome;
use std::collections::BTreeMap;
use types::{Incarnation, NodeId};
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Stats {
    pub events: BTreeMap<EventKind, u64>,
    pub outcomes: BTreeMap<Outcome, u64>,
    pub mops: u64,
    pub span_ns: Option<(u64, u64)>,
}
impl Stats {
    #[must_use]
    pub fn entries(&self) -> u64 {
        self.events.values().sum()
    }
    #[must_use]
    pub fn count(&self, kind: EventKind) -> u64 {
        self.events.get(&kind).copied().unwrap_or(0)
    }
    #[must_use]
    pub fn outcome(&self, outcome: Outcome) -> u64 {
        self.outcomes.get(&outcome).copied().unwrap_or(0)
    }
}
impl Fold for Stats {
    type Output = Stats;
    fn step(&mut self, entry: &Entry) {
        *self.events.entry(entry.event.kind()).or_default() += 1;
        match &entry.event {
            Event::Complete { completion, observed, .. } => {
                *self.outcomes.entry(completion.outcome).or_default() += 1;
                self.mops += observed.mops.len() as u64;
            }
            Event::Abandon { .. } => {
                *self.outcomes.entry(Outcome::Info).or_default() += 1;
            }
            _ => {}
        }
        let t = entry.time_ns;
        self.span_ns = Some(self.span_ns.map_or((t, t), |(a, b)| (a.min(t), b.max(t))));
    }
    fn finish(self) -> Stats {
        self
    }
}
impl Merge for Stats {
    fn fresh(&self) -> Self {
        Stats::default()
    }
    fn merge(&mut self, next: Self) {
        for (k, n) in next.events {
            *self.events.entry(k).or_default() += n;
        }
        for (k, n) in next.outcomes {
            *self.outcomes.entry(k).or_default() += n;
        }
        self.mops += next.mops;
        self.span_ns = match (self.span_ns, next.span_ns) {
            (Some((a, b)), Some((c, d))) => Some((a.min(c), b.max(d))),
            (x, None) | (None, x) => x,
        };
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub node: NodeId,
    pub incarnation: Incarnation,
    pub launch: u64,
    pub ready: Option<u64>,
    pub refused: Option<u64>,
    pub restart: Option<u64>,
    pub kill: Option<u64>,
    pub power_loss: Option<u64>,
    pub exit: Option<u64>,
}
impl Span {
    #[must_use]
    pub fn covers(&self, index: u64) -> bool {
        index >= self.launch && self.exit.is_none_or(|x| index <= x)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Incarnations {
    spans: Vec<Span>,
    by_id: BTreeMap<(NodeId, Incarnation), usize>,
    by_node: BTreeMap<NodeId, Vec<usize>>,
}
impl Incarnations {
    #[must_use]
    pub fn spans(&self) -> &[Span] {
        &self.spans
    }
    #[must_use]
    pub fn get(&self, node: NodeId, incarnation: Incarnation) -> Option<&Span> {
        self.by_id.get(&(node, incarnation)).map(|&i| &self.spans[i])
    }
    #[must_use]
    pub fn at(&self, node: NodeId, index: u64) -> Option<&Span> {
        let spans = self.by_node.get(&node)?;
        let k = spans.partition_point(|&s| self.spans[s].launch <= index);
        let span = &self.spans[*spans.get(k.checked_sub(1)?)?];
        span.covers(index).then_some(span)
    }
}
impl Fold for Incarnations {
    type Output = Incarnations;
    fn step(&mut self, entry: &Entry) {
        let Some(id) = entry.event.incarnation() else { return };
        let i = entry.index;
        if let Event::Launch { node, incarnation, .. } = entry.event {
            if !self.by_id.contains_key(&id) {
                self.by_id.insert(id, self.spans.len());
                self.by_node.entry(node).or_default().push(self.spans.len());
                self.spans.push(Span {
                    node,
                    incarnation,
                    launch: i,
                    ready: None,
                    refused: None,
                    restart: None,
                    kill: None,
                    power_loss: None,
                    exit: None,
                });
            }
            return;
        }
        let Some(&s) = self.by_id.get(&id) else { return };
        let span = &mut self.spans[s];
        let slot = match entry.event {
            Event::Ready { .. } => &mut span.ready,
            Event::Refused { .. } => &mut span.refused,
            Event::Restart { .. } => &mut span.restart,
            Event::Kill { .. } => &mut span.kill,
            Event::PowerLoss { .. } => &mut span.power_loss,
            Event::Exit { .. } => &mut span.exit,
            _ => return,
        };
        slot.get_or_insert(i);
    }
    fn finish(self) -> Incarnations {
        self
    }
}
