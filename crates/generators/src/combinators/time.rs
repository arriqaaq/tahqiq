use crate::generator::unshare;
use crate::{Body, Ctx, Event, Gen, Nanos, Next};
use random::Choices;
use std::sync::Arc;
#[derive(Debug, Clone)]
pub struct Stagger<G> {
    mean: Nanos,
    due: Option<Nanos>,
    inner: G,
}
pub fn stagger<G: Gen>(mean: Nanos, g: G) -> Stagger<G> {
    Stagger { mean, due: None, inner: g }
}
impl<G: Gen> Gen for Stagger<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        match self.inner.op(ctx, rng) {
            Next::Op(op, inner) => {
                let slot = self.due.unwrap_or(ctx.time());
                let time = op.time.max(slot);
                let due = Some(time.saturating_add(crate::exponential(self.mean, rng)));
                Next::Op(op.at(time), Stagger { mean: self.mean, due, inner })
            }
            Next::Pending(inner) => {
                Next::Pending(Stagger { mean: self.mean, due: self.due, inner })
            }
            Next::Done => Next::Done,
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        let inner = self.inner.update(ctx, event)?;
        Some(Stagger { mean: self.mean, due: self.due, inner })
    }
}
#[derive(Debug, Clone)]
pub struct TimeLimit<G> {
    limit: Nanos,
    cutoff: Option<Nanos>,
    inner: G,
}
pub fn time_limit<G: Gen>(limit: Nanos, g: G) -> TimeLimit<G> {
    TimeLimit { limit, cutoff: None, inner: g }
}
impl<G: Gen> Gen for TimeLimit<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        if self.cutoff.is_some_and(|c| ctx.time() >= c) {
            return Next::Done;
        }
        match self.inner.op(ctx, rng) {
            Next::Op(op, inner) => {
                let cutoff =
                    self.cutoff.unwrap_or(op.time.max(ctx.time()).saturating_add(self.limit));
                if op.time < cutoff {
                    Next::Op(op, TimeLimit { limit: self.limit, cutoff: Some(cutoff), inner })
                } else {
                    Next::Done
                }
            }
            Next::Pending(inner) => {
                Next::Pending(TimeLimit { limit: self.limit, cutoff: self.cutoff, inner })
            }
            Next::Done => Next::Done,
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        if self.cutoff.is_some_and(|c| ctx.time() >= c) {
            return None;
        }
        let inner = self.inner.update(ctx, event)?;
        Some(TimeLimit { limit: self.limit, cutoff: self.cutoff, inner })
    }
}
#[derive(Debug, Clone)]
pub struct CycleTimes<G> {
    lengths: Arc<[Nanos]>,
    period: Nanos,
    start: Option<Nanos>,
    gens: Vec<Arc<G>>,
}
pub fn cycle_times<G: Gen>(windows: Vec<(Nanos, G)>) -> CycleTimes<G> {
    let lengths: Arc<[Nanos]> = windows.iter().map(|(d, _)| *d).collect();
    let period = lengths.iter().sum();
    assert!(period > 0, "cycle_times needs a window of some length");
    let gens = windows.into_iter().map(|(_, g)| Arc::new(g)).collect();
    CycleTimes { lengths, period, start: None, gens }
}
impl<G: Gen> Gen for CycleTimes<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let now = ctx.time();
        let start = self.start.unwrap_or(now);
        let mut at = CycleTimes { start: Some(start), ..self.clone() };
        let n = self.gens.len();
        let into = (now - start.min(now)) % self.period;
        let (mut i, mut opens) = (0, now - into);
        while opens + self.lengths[i] <= now {
            opens += self.lengths[i];
            i = (i + 1) % n;
        }
        for k in 0..2 * n {
            let closes = opens.saturating_add(self.lengths[i]);
            if closes > opens {
                let view = ctx.at(opens.max(now));
                match at.gens[i].op(&view, rng) {
                    Next::Op(op, g) if op.time < closes => {
                        at.gens[i] = Arc::new(g);
                        return Next::Op(op, at);
                    }
                    Next::Op(..) => {}
                    Next::Pending(g) if k == 0 => at.gens[i] = Arc::new(g),
                    Next::Pending(_) => {}
                    Next::Done => return Next::Done,
                }
            }
            opens = closes;
            i = (i + 1) % n;
        }
        Next::Pending(at)
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        let mut gens = Vec::with_capacity(self.gens.len());
        for g in self.gens {
            gens.push(Arc::new(unshare(g).update(ctx, event)?));
        }
        Some(CycleTimes { gens, ..self })
    }
}
#[derive(Debug, Clone)]
pub struct AfterFault<G: Gen> {
    is_fault: fn(&G::Call) -> bool,
    window: Nanos,
    until: Option<Nanos>,
    inner: G,
}
pub fn after_fault<G: Gen>(is_fault: fn(&G::Call) -> bool, window: Nanos, g: G) -> AfterFault<G> {
    AfterFault { is_fault, window, until: None, inner: g }
}
impl<G: Gen> Gen for AfterFault<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let Some(until) = self.until.filter(|&u| ctx.time() < u) else {
            return Next::Pending(self.clone());
        };
        match self.inner.op(ctx, rng) {
            Next::Op(op, inner) if op.time < until => {
                Next::Op(op, AfterFault { inner, ..self.clone() })
            }
            Next::Op(..) | Next::Pending(_) => Next::Pending(self.clone()),
            Next::Done => Next::Done,
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        let until = match event {
            Event::Completed { body: Body::Call(c), .. } if (self.is_fault)(c) => {
                Some(ctx.time().saturating_add(self.window))
            }
            _ => self.until,
        };
        let inner = self.inner.update(ctx, event)?;
        Some(AfterFault { is_fault: self.is_fault, window: self.window, until, inner })
    }
}
