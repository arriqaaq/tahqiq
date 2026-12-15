use super::{Ack, Inner, Intent, Pair};
use generators::{Body, Ctx, Event, Gen, Next, Op};
use random::Choices;
use std::collections::BTreeSet;
use std::sync::Arc;
#[derive(Debug, Clone)]
pub(crate) struct AcksGen {
    inner: Arc<Inner>,
    most: usize,
    next: u64,
    reader: Option<Pair>,
    running: BTreeSet<(u64, u8)>,
}
impl AcksGen {
    pub(crate) fn new(inner: Arc<Inner>, clients: u32) -> AcksGen {
        let most = usize::try_from(clients / 2).unwrap_or(0);
        AcksGen { inner, most, next: 0, reader: None, running: BTreeSet::new() }
    }
    fn pairs(&self) -> usize {
        self.running.iter().map(|(p, _)| *p).collect::<BTreeSet<u64>>().len()
    }
    fn draw(&self, rng: &mut Choices) -> Pair {
        let s = &self.inner.settings;
        let w = [s.ack_now, s.ack_later, s.ack_never];
        let mut u = rng.unit() * w.iter().sum::<f64>();
        let mut which = 2;
        for (i, x) in w.iter().enumerate() {
            if u < *x {
                which = i;
                break;
            }
            u -= x;
        }
        let ack = [Ack::Now, Ack::Later, Ack::Never][which];
        Pair {
            pair: self.next,
            ack,
            reader_writes: rng.chance(s.reader_writes),
            reader_two_step: rng.chance(s.reader_two_step),
        }
    }
}
impl Gen for AcksGen {
    type Call = Intent;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        if self.most == 0 {
            return Next::Done;
        }
        if let Some(p) = self.reader {
            let Some(w) = ctx.some_free(rng) else { return Next::Pending(self.clone()) };
            let mut g = self.clone();
            g.reader = None;
            g.running.insert((p.pair, super::READER));
            return Next::Op(Op::call(ctx.time(), w, Intent::Reader(p)), g);
        }
        if self.pairs() >= self.most || ctx.free().len() < 2 {
            return Next::Pending(self.clone());
        }
        let Some(w) = ctx.some_free(rng) else { return Next::Pending(self.clone()) };
        let p = self.draw(rng);
        let mut g = self.clone();
        g.next += 1;
        g.reader = Some(p);
        g.running.insert((p.pair, super::WRITER));
        Next::Op(Op::call(ctx.time(), w, Intent::Writer(p)), g)
    }
    fn update(mut self, _: &Ctx, event: &Event<Intent>) -> Option<Self> {
        if let Event::Completed { body: Body::Call(intent), .. } = event
            && let Some((p, role)) = intent.part()
        {
            self.running.remove(&(p.pair, role));
        }
        Some(self)
    }
}
