use crate::{Body, Ctx, Event, Gen, Nanos, Next, Op, Payload};
use random::Choices;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;
#[derive(Debug, Clone)]
pub struct Emit<C> {
    body: Option<Body<C>>,
}
pub fn just<C: Payload>(call: C) -> Emit<C> {
    Emit { body: Some(Body::Call(call)) }
}
pub fn sleep<C: Payload>(d: Nanos) -> Emit<C> {
    Emit { body: Some(Body::Sleep(d)) }
}
impl<C: Payload> Gen for Emit<C> {
    type Call = C;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let Some(body) = &self.body else { return Next::Done };
        match ctx.some_free(rng) {
            Some(worker) => {
                Next::Op(Op { time: ctx.time(), worker, body: body.clone() }, Emit { body: None })
            }
            None => Next::Pending(self.clone()),
        }
    }
    fn update(self, _: &Ctx, _: &Event<C>) -> Option<Self> {
        self.body.is_some().then_some(self)
    }
}
type CallFn<C> = dyn Fn(&Ctx, &mut Choices) -> Option<C> + Send + Sync;
pub struct FromFn<C> {
    f: Arc<CallFn<C>>,
}
pub fn from_fn<C, F>(f: F) -> FromFn<C>
where
    C: Payload,
    F: Fn(&Ctx, &mut Choices) -> Option<C> + Send + Sync + 'static,
{
    FromFn { f: Arc::new(f) }
}
impl<C> Clone for FromFn<C> {
    fn clone(&self) -> Self {
        FromFn { f: Arc::clone(&self.f) }
    }
}
impl<C> fmt::Debug for FromFn<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FromFn")
    }
}
impl<C: Payload> Gen for FromFn<C> {
    type Call = C;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        if ctx.free().is_empty() {
            return Next::Pending(self.clone());
        }
        let Some(call) = (self.f)(ctx, rng) else { return Next::Done };
        match ctx.some_free(rng) {
            Some(worker) => Next::Op(Op::call(ctx.time(), worker, call), self.clone()),
            None => Next::Pending(self.clone()),
        }
    }
    fn update(self, _: &Ctx, _: &Event<C>) -> Option<Self> {
        Some(self)
    }
}
#[derive(Clone)]
pub struct FromIter<I, C> {
    iter: I,
    call: PhantomData<fn() -> C>,
}
pub fn from_iter<I>(iter: I) -> FromIter<I::IntoIter, I::Item>
where
    I: IntoIterator,
    I::IntoIter: Clone + Send + Sync + 'static,
    I::Item: Payload,
{
    FromIter { iter: iter.into_iter(), call: PhantomData }
}
impl<I, C> fmt::Debug for FromIter<I, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FromIter")
    }
}
impl<I, C> Gen for FromIter<I, C>
where
    I: Iterator<Item = C> + Clone + Send + Sync + 'static,
    C: Payload,
{
    type Call = C;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let Some(worker) = ctx.some_free(rng) else { return Next::Pending(self.clone()) };
        let mut iter = self.iter.clone();
        match iter.next() {
            Some(call) => {
                Next::Op(Op::call(ctx.time(), worker, call), FromIter { iter, call: PhantomData })
            }
            None => Next::Done,
        }
    }
    fn update(self, _: &Ctx, _: &Event<C>) -> Option<Self> {
        Some(self)
    }
}
