use crate::{Ctx, Event, Gen, Next};
use random::Choices;
use std::sync::Arc;
#[derive(Debug, Clone)]
pub struct Sequence<G> {
    gens: Arc<[G]>,
    next: usize,
    current: Option<G>,
    barrier: bool,
    started: bool,
}
pub fn seq<G: Gen>(gens: Vec<G>) -> Sequence<G> {
    Sequence::new(gens, false)
}
pub fn phases<G: Gen>(gens: Vec<G>) -> Sequence<G> {
    Sequence::new(gens, true)
}
impl<G: Gen> Sequence<G> {
    fn new(gens: Vec<G>, barrier: bool) -> Sequence<G> {
        let gens: Arc<[G]> = gens.into();
        let current = gens.first().cloned();
        Sequence { gens, next: 1, current, barrier, started: false }
    }
    fn advance(&mut self) {
        self.current = self.gens.get(self.next).cloned();
        self.next += 1;
        self.started = false;
    }
}
impl<G: Gen> Gen for Sequence<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let mut at = self.clone();
        loop {
            let Some(current) = at.current.take() else { return Next::Done };
            if at.barrier && !at.started {
                if !ctx.all_free() {
                    at.current = Some(current);
                    return Next::Pending(at);
                }
                at.started = true;
            }
            match current.op(ctx, rng) {
                Next::Op(op, g) => {
                    at.current = Some(g);
                    return Next::Op(op, at);
                }
                Next::Pending(g) => {
                    at.current = Some(g);
                    return Next::Pending(at);
                }
                Next::Done => at.advance(),
            }
        }
    }
    fn update(mut self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        let current = self.current.take()?;
        match current.update(ctx, event) {
            Some(g) => self.current = Some(g),
            None => self.advance(),
        }
        self.current.is_some().then_some(self)
    }
}
