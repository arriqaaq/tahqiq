use crate::{Ctx, Event, Op};
use random::Choices;
use std::fmt;
use std::sync::Arc;
pub enum Next<G: Gen> {
    Done,
    Pending(G),
    Op(Op<G::Call>, G),
}
impl<G: Gen> Next<G> {
    pub fn map<H: Gen<Call = G::Call>>(self, f: impl FnOnce(G) -> H) -> Next<H> {
        match self {
            Next::Done => Next::Done,
            Next::Pending(g) => Next::Pending(f(g)),
            Next::Op(op, g) => Next::Op(op, f(g)),
        }
    }
}
impl<G: Gen> fmt::Debug for Next<G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Next::Done => f.write_str("Done"),
            Next::Pending(_) => f.write_str("Pending"),
            Next::Op(op, _) => f.debug_tuple("Op").field(op).finish(),
        }
    }
}
pub trait Payload: Clone + fmt::Debug + Send + Sync + 'static {}
impl<T: Clone + fmt::Debug + Send + Sync + 'static> Payload for T {}
pub trait Gen: Clone + Send + Sync + 'static {
    type Call: Payload;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self>;
    fn update(self, ctx: &Ctx, event: &Event<Self::Call>) -> Option<Self>;
}
trait DynGen<C: Payload>: Send + Sync {
    fn op_dyn(&self, ctx: &Ctx, rng: &mut Choices) -> Next<BoxGen<C>>;
    fn update_dyn(self: Arc<Self>, ctx: &Ctx, event: &Event<C>) -> Option<BoxGen<C>>;
}
impl<G: Gen> DynGen<G::Call> for G {
    fn op_dyn(&self, ctx: &Ctx, rng: &mut Choices) -> Next<BoxGen<G::Call>> {
        self.op(ctx, rng).map(BoxGen::new)
    }
    fn update_dyn(self: Arc<Self>, ctx: &Ctx, event: &Event<G::Call>) -> Option<BoxGen<G::Call>> {
        unshare(self).update(ctx, event).map(BoxGen::new)
    }
}
pub struct BoxGen<C: Payload>(Arc<dyn DynGen<C>>);
impl<C: Payload> BoxGen<C> {
    pub fn new<G: Gen<Call = C>>(g: G) -> BoxGen<C> {
        BoxGen(Arc::new(g))
    }
}
impl<C: Payload> Clone for BoxGen<C> {
    fn clone(&self) -> Self {
        BoxGen(Arc::clone(&self.0))
    }
}
impl<C: Payload> fmt::Debug for BoxGen<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BoxGen")
    }
}
impl<C: Payload> Gen for BoxGen<C> {
    type Call = C;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        self.0.op_dyn(ctx, rng)
    }
    fn update(self, ctx: &Ctx, event: &Event<C>) -> Option<Self> {
        self.0.update_dyn(ctx, event)
    }
}
pub(crate) fn unshare<T: Clone>(a: Arc<T>) -> T {
    Arc::try_unwrap(a).unwrap_or_else(|a| (*a).clone())
}
