use crate::{Body, Ctx, Event, Gen, Next, Outcome};
use random::Choices;
use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use types::ProcessId;
#[derive(Debug, Clone)]
pub struct UntilOk<G> {
    inner: G,
    mine: BTreeSet<ProcessId>,
}
pub fn until_ok<G: Gen>(g: G) -> UntilOk<G> {
    UntilOk { inner: g, mine: BTreeSet::new() }
}
impl<G: Gen> Gen for UntilOk<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        match self.inner.op(ctx, rng) {
            Next::Op(op, inner) => {
                let mut mine = self.mine.clone();
                if matches!(op.body, Body::Call(_)) {
                    mine.insert(ctx.process(op.worker));
                }
                Next::Op(op, UntilOk { inner, mine })
            }
            Next::Pending(inner) => Next::Pending(UntilOk { inner, mine: self.mine.clone() }),
            Next::Done => Next::Done,
        }
    }
    fn update(mut self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        if let Event::Completed { process, outcome, body: Body::Call(_), .. } = event
            && self.mine.remove(process)
            && *outcome == Outcome::Ok
        {
            return None;
        }
        let inner = self.inner.update(ctx, event)?;
        Some(UntilOk { inner, mine: self.mine })
    }
}
type EventFn<G> = dyn Fn(G, &Ctx, &Event<<G as Gen>::Call>) -> Option<G> + Send + Sync;
pub struct OnEvent<G: Gen> {
    inner: G,
    f: Arc<EventFn<G>>,
}
pub fn on_event<G, F>(g: G, f: F) -> OnEvent<G>
where
    G: Gen,
    F: Fn(G, &Ctx, &Event<G::Call>) -> Option<G> + Send + Sync + 'static,
{
    OnEvent { inner: g, f: Arc::new(f) }
}
impl<G: Gen> Clone for OnEvent<G> {
    fn clone(&self) -> Self {
        OnEvent { inner: self.inner.clone(), f: Arc::clone(&self.f) }
    }
}
impl<G: Gen + fmt::Debug> fmt::Debug for OnEvent<G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OnEvent").field("inner", &self.inner).finish_non_exhaustive()
    }
}
impl<G: Gen> Gen for OnEvent<G> {
    type Call = G::Call;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let f = Arc::clone(&self.f);
        self.inner.op(ctx, rng).map(|inner| OnEvent { inner, f })
    }
    fn update(self, ctx: &Ctx, event: &Event<G::Call>) -> Option<Self> {
        let inner = self.inner.update(ctx, event)?;
        let inner = (self.f)(inner, ctx, event)?;
        Some(OnEvent { inner, f: self.f })
    }
}
