use crate::{Ctx, Event, Gen, Next};
use random::Choices;
#[derive(Debug, Clone)]
pub struct Limit<G> {
    left: u64,
    inner: G,
}
pub fn limit<G: Gen>(n: u64, g: G) -> Limit<G> {
    Limit { left: n, inner: g }
}
pub fn once<G: Gen>(g: G) -> Limit<G> {
    limit(1, g)
}
impl<G: Gen> Gen for Limit<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        if self.left == 0 {
            return Next::Done;
        }
        match self.inner.op(ctx, rng) {
            Next::Op(op, inner) => Next::Op(op, Limit { left: self.left - 1, inner }),
            Next::Pending(inner) => Next::Pending(Limit { left: self.left, inner }),
            Next::Done => Next::Done,
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        if self.left == 0 {
            return None;
        }
        let inner = self.inner.update(ctx, event)?;
        Some(Limit { left: self.left, inner })
    }
}
#[derive(Debug, Clone)]
pub struct Repeat<G> {
    left: Option<u64>,
    inner: G,
}
pub fn repeat<G: Gen>(g: G) -> Repeat<G> {
    Repeat { left: None, inner: g }
}
pub fn repeat_n<G: Gen>(n: u64, g: G) -> Repeat<G> {
    Repeat { left: Some(n), inner: g }
}
impl<G: Gen> Gen for Repeat<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        if self.left == Some(0) {
            return Next::Done;
        }
        match self.inner.op(ctx, rng) {
            Next::Op(op, _) => {
                Next::Op(op, Repeat { left: self.left.map(|n| n - 1), inner: self.inner.clone() })
            }
            Next::Pending(inner) => Next::Pending(Repeat { left: self.left, inner }),
            Next::Done => Next::Done,
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        if self.left == Some(0) {
            return None;
        }
        let inner = self.inner.update(ctx, event)?;
        Some(Repeat { left: self.left, inner })
    }
}
#[derive(Debug, Clone)]
pub struct Cycle<G> {
    runs: Option<u64>,
    original: G,
    inner: G,
    fresh: bool,
}
pub fn cycle<G: Gen>(g: G) -> Cycle<G> {
    Cycle { runs: None, original: g.clone(), inner: g, fresh: true }
}
pub fn cycle_n<G: Gen>(n: u64, g: G) -> Cycle<G> {
    Cycle { runs: Some(n), original: g.clone(), inner: g, fresh: true }
}
fn next_run<G: Gen>(runs: Option<u64>, original: G) -> Option<Cycle<G>> {
    let runs = match runs {
        Some(n) if n <= 1 => return None,
        Some(n) => Some(n - 1),
        None => None,
    };
    Some(Cycle { runs, inner: original.clone(), original, fresh: true })
}
impl<G: Gen> Gen for Cycle<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        if self.runs == Some(0) {
            return Next::Done;
        }
        let mut at = self.clone();
        loop {
            match at.inner.op(ctx, rng) {
                Next::Op(op, inner) => {
                    return Next::Op(op, Cycle { inner, fresh: false, ..at });
                }
                Next::Pending(inner) => return Next::Pending(Cycle { inner, ..at }),
                Next::Done if at.fresh => return Next::Done,
                Next::Done => match next_run(at.runs, at.original) {
                    Some(next) => at = next,
                    None => return Next::Done,
                },
            }
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        if self.runs == Some(0) {
            return None;
        }
        let Cycle { runs, original, inner, fresh } = self;
        match inner.update(ctx, event) {
            Some(inner) => Some(Cycle { runs, original, inner, fresh }),
            None if fresh => None,
            None => next_run(runs, original),
        }
    }
}
#[derive(Debug, Clone)]
pub struct EarlyStop<G> {
    every: u64,
    p: f64,
    count: u64,
    inner: G,
}
pub fn early_stop<G: Gen>(every: u64, p: f64, g: G) -> EarlyStop<G> {
    EarlyStop { every, p, count: 0, inner: g }
}
impl<G: Gen> Gen for EarlyStop<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let mut count = self.count;
        if self.every > 0 && count >= self.every {
            if rng.chance(self.p) {
                return Next::Done;
            }
            count = 0;
        }
        let wrap = |inner, count| EarlyStop { every: self.every, p: self.p, count, inner };
        match self.inner.op(ctx, rng) {
            Next::Op(op, inner) => Next::Op(op, wrap(inner, count + 1)),
            Next::Pending(inner) => Next::Pending(wrap(inner, count)),
            Next::Done => Next::Done,
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        let inner = self.inner.update(ctx, event)?;
        Some(EarlyStop { inner, ..self })
    }
}
