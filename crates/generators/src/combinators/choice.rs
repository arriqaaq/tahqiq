use super::{Pair, Soonest, pair};
use crate::generator::unshare;
use crate::{Ctx, Event, Gen, Next};
use random::Choices;
use std::sync::Arc;
#[derive(Debug, Clone)]
pub struct Any<A, B> {
    a: Option<A>,
    b: Option<B>,
}
pub fn any<A: Gen, B: Gen<Call = A::Call>>(a: A, b: B) -> Any<A, B> {
    Any { a: Some(a), b: Some(b) }
}
impl<A: Gen, B: Gen<Call = A::Call>> Gen for Any<A, B> {
    type Call = A::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        match pair(self.a.as_ref(), ctx, self.b.as_ref(), ctx, ctx.time(), rng) {
            Pair::Done => Next::Done,
            Pair::Pending(a, b) => Next::Pending(Any { a, b }),
            Pair::Op(op, a, b) => Next::Op(op, Any { a, b }),
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<A::Call>) -> Option<Self> {
        let a = self.a.and_then(|a| a.update(ctx, event));
        let b = self.b.and_then(|b| b.update(ctx, event));
        (a.is_some() || b.is_some()).then_some(Any { a, b })
    }
}
#[derive(Debug, Clone)]
pub struct Lead<A, B> {
    a: A,
    b: Option<B>,
}
pub fn lead<A: Gen, B: Gen<Call = A::Call>>(leader: A, beside: B) -> Lead<A, B> {
    Lead { a: leader, b: Some(beside) }
}
impl<A: Gen, B: Gen<Call = A::Call>> Gen for Lead<A, B> {
    type Call = A::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        match pair(Some(&self.a), ctx, self.b.as_ref(), ctx, ctx.time(), rng) {
            Pair::Done | Pair::Pending(None, _) | Pair::Op(_, None, _) => Next::Done,
            Pair::Pending(Some(a), b) => Next::Pending(Lead { a, b }),
            Pair::Op(op, Some(a), b) => Next::Op(op, Lead { a, b }),
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<A::Call>) -> Option<Self> {
        let a = self.a.update(ctx, event)?;
        let b = self.b.and_then(|b| b.update(ctx, event));
        Some(Lead { a, b })
    }
}
#[derive(Debug, Clone)]
pub struct AnyOf<G> {
    gens: Vec<Arc<G>>,
}
pub fn any_of<G: Gen>(gens: Vec<G>) -> AnyOf<G> {
    AnyOf { gens: gens.into_iter().map(Arc::new).collect() }
}
impl<G: Gen> Gen for AnyOf<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let mut gens: Vec<Option<Arc<G>>> = Vec::with_capacity(self.gens.len());
        let mut offers = Vec::new();
        let mut soonest = Soonest::new(ctx.time());
        for g in &self.gens {
            match g.op(ctx, rng) {
                Next::Op(op, next) => {
                    soonest.offer(op.time, offers.len(), rng);
                    offers.push((gens.len(), op, next));
                    gens.push(Some(Arc::clone(g)));
                }
                Next::Pending(next) => gens.push(Some(Arc::new(next))),
                Next::Done => gens.push(None),
            }
        }
        let chosen = soonest.take();
        let op = chosen.and_then(|k| {
            let (slot, op, next) = offers.into_iter().nth(k)?;
            gens[slot] = Some(Arc::new(next));
            Some(op)
        });
        let gens: Vec<Arc<G>> = gens.into_iter().flatten().collect();
        match op {
            Some(op) => Next::Op(op, AnyOf { gens }),
            None if gens.is_empty() => Next::Done,
            None => Next::Pending(AnyOf { gens }),
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        let gens: Vec<Arc<G>> = self
            .gens
            .into_iter()
            .filter_map(|g| unshare(g).update(ctx, event).map(Arc::new))
            .collect();
        (!gens.is_empty()).then_some(AnyOf { gens })
    }
}
#[derive(Debug, Clone)]
pub struct Mix<G> {
    gens: Vec<Arc<G>>,
}
pub fn mix<G: Gen>(gens: Vec<G>) -> Mix<G> {
    Mix { gens: gens.into_iter().map(Arc::new).collect() }
}
impl<G: Gen> Gen for Mix<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let mut gens = self.gens.clone();
        let first = loop {
            if gens.is_empty() {
                return Next::Done;
            }
            let i = if gens.len() == 1 {
                0
            } else {
                usize::try_from(rng.choose(gens.len() as u64)).unwrap_or(0)
            };
            match gens[i].op(ctx, rng) {
                Next::Op(op, g) => {
                    gens[i] = Arc::new(g);
                    return Next::Op(op, Mix { gens });
                }
                Next::Pending(g) => {
                    gens[i] = Arc::new(g);
                    break i;
                }
                Next::Done => {
                    gens.remove(i);
                }
            }
        };
        let n = gens.len();
        let mut done = Vec::new();
        for k in 1..n {
            let i = (first + k) % n;
            match gens[i].op(ctx, rng) {
                Next::Op(op, g) => {
                    gens[i] = Arc::new(g);
                    remove_all(&mut gens, done);
                    return Next::Op(op, Mix { gens });
                }
                Next::Pending(g) => gens[i] = Arc::new(g),
                Next::Done => done.push(i),
            }
        }
        remove_all(&mut gens, done);
        Next::Pending(Mix { gens })
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        let gens: Vec<Arc<G>> = self
            .gens
            .into_iter()
            .filter_map(|g| unshare(g).update(ctx, event).map(Arc::new))
            .collect();
        (!gens.is_empty()).then_some(Mix { gens })
    }
}
fn remove_all<T>(items: &mut Vec<T>, mut indices: Vec<usize>) {
    indices.sort_unstable();
    for i in indices.into_iter().rev() {
        items.remove(i);
    }
}
#[derive(Debug, Clone)]
pub struct FlipFlop<A, B> {
    a: A,
    b: B,
    b_next: bool,
}
pub fn flip_flop<A: Gen, B: Gen<Call = A::Call>>(a: A, b: B) -> FlipFlop<A, B> {
    FlipFlop { a, b, b_next: false }
}
impl<A: Gen, B: Gen<Call = A::Call>> Gen for FlipFlop<A, B> {
    type Call = A::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        if self.b_next {
            match self.b.op(ctx, rng) {
                Next::Op(op, b) => Next::Op(op, FlipFlop { a: self.a.clone(), b, b_next: false }),
                Next::Pending(b) => Next::Pending(FlipFlop { a: self.a.clone(), b, b_next: true }),
                Next::Done => Next::Done,
            }
        } else {
            match self.a.op(ctx, rng) {
                Next::Op(op, a) => Next::Op(op, FlipFlop { a, b: self.b.clone(), b_next: true }),
                Next::Pending(a) => Next::Pending(FlipFlop { a, b: self.b.clone(), b_next: false }),
                Next::Done => Next::Done,
            }
        }
    }
    fn update(self, ctx: &Ctx, event: &Event<A::Call>) -> Option<Self> {
        let a = self.a.update(ctx, event)?;
        let b = self.b.update(ctx, event)?;
        Some(FlipFlop { a, b, b_next: self.b_next })
    }
}
