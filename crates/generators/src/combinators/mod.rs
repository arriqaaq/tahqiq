mod choice;
mod control;
mod count;
mod leaf;
mod route;
mod seq;
mod time;
use crate::{Ctx, Gen, Nanos, Next, Op};
pub use choice::{Any, AnyOf, FlipFlop, Lead, Mix, any, any_of, flip_flop, lead, mix};
pub use control::{OnEvent, UntilOk, on_event, until_ok};
pub use count::{
    Cycle, EarlyStop, Limit, Repeat, cycle, cycle_n, early_stop, limit, once, repeat, repeat_n,
};
pub use leaf::{Emit, FromFn, FromIter, from_fn, from_iter, just, sleep};
use random::Choices;
pub use route::{
    EachNode, EachWorker, Reserve, Restrict, clients, each_node, each_worker, faults, on_node,
    on_ready, reserve,
};
pub use seq::{Sequence, phases, seq};
pub use time::{
    AfterFault, CycleTimes, Stagger, TimeLimit, after_fault, cycle_times, stagger, time_limit,
};
pub(crate) struct Soonest<T> {
    now: Nanos,
    best: Option<(Nanos, T)>,
    ties: u64,
}
impl<T> Soonest<T> {
    pub(crate) fn new(now: Nanos) -> Soonest<T> {
        Soonest { now, best: None, ties: 0 }
    }
    pub(crate) fn offer(&mut self, time: Nanos, v: T, rng: &mut Choices) {
        let time = time.max(self.now);
        match &self.best {
            Some((t, _)) if time > *t => {}
            Some((t, _)) if time == *t => {
                self.ties += 1;
                if rng.choose(self.ties) == 0 {
                    self.best = Some((time, v));
                }
            }
            _ => {
                self.best = Some((time, v));
                self.ties = 1;
            }
        }
    }
    pub(crate) fn take(self) -> Option<T> {
        self.best.map(|(_, v)| v)
    }
}
pub(crate) enum Pair<A: Gen, B: Gen<Call = A::Call>> {
    Done,
    Pending(Option<A>, Option<B>),
    Op(Op<A::Call>, Option<A>, Option<B>),
}
pub(crate) fn pair<A: Gen, B: Gen<Call = A::Call>>(
    a: Option<&A>,
    va: &Ctx,
    b: Option<&B>,
    vb: &Ctx,
    now: Nanos,
    rng: &mut Choices,
) -> Pair<A, B> {
    let (mut na, mut nb) = (a.cloned(), b.cloned());
    let mut soonest = Soonest::new(now);
    let mut from_a = None;
    let mut from_b = None;
    match a.map(|g| g.op(va, rng)) {
        Some(Next::Op(op, g)) => {
            soonest.offer(op.time, true, rng);
            from_a = Some((op, g));
        }
        Some(Next::Pending(g)) => na = Some(g),
        Some(Next::Done) => na = None,
        None => {}
    }
    match b.map(|g| g.op(vb, rng)) {
        Some(Next::Op(op, g)) => {
            soonest.offer(op.time, false, rng);
            from_b = Some((op, g));
        }
        Some(Next::Pending(g)) => nb = Some(g),
        Some(Next::Done) => nb = None,
        None => {}
    }
    match soonest.take() {
        Some(true) => {
            let (op, g) = from_a.expect("a offered");
            Pair::Op(op, Some(g), nb)
        }
        Some(false) => {
            let (op, g) = from_b.expect("b offered");
            Pair::Op(op, na, Some(g))
        }
        None if na.is_none() && nb.is_none() => Pair::Done,
        None => Pair::Pending(na, nb),
    }
}
