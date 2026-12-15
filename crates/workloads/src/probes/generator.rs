use super::{Inner, Intent, Kind};
use generators::{Body, Ctx, Event, Gen, Next, Op, Outcome};
use random::Choices;
use std::sync::Arc;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Setup,
    SettingUp,
    Script { issued: u8, done: u32 },
    Final,
    Finishing,
}
#[derive(Debug, Clone)]
pub(crate) struct ProbesGen {
    inner: Arc<Inner>,
    clients: u32,
    probe: u64,
    phase: Phase,
}
impl ProbesGen {
    pub(crate) fn new(inner: Arc<Inner>, clients: u32) -> ProbesGen {
        ProbesGen { inner, clients, probe: 0, phase: Phase::Setup }
    }
    fn kind(&self) -> Kind {
        let kinds = &self.inner.kinds;
        let i = usize::try_from(self.probe % kinds.len() as u64).unwrap_or(0);
        kinds[i]
    }
    fn next_probe(mut self) -> ProbesGen {
        self.probe += 1;
        self.phase = Phase::Setup;
        self
    }
    fn with(&self, phase: Phase) -> ProbesGen {
        ProbesGen { phase, ..self.clone() }
    }
}
impl Gen for ProbesGen {
    type Call = Intent;
    fn op(&self, ctx: &Ctx, rng: &mut Choices) -> Next<Self> {
        let kind = self.kind();
        let (probe, roles) = (self.probe, kind.roles());
        if u32::from(roles) > self.clients {
            return Next::Done;
        }
        let mut call = |intent: Intent, phase: Phase| match ctx.some_free(rng) {
            Some(w) => Next::Op(Op::call(ctx.time(), w, intent), self.with(phase)),
            None => Next::Pending(self.clone()),
        };
        match self.phase {
            Phase::Setup => call(Intent::Setup { probe, kind }, Phase::SettingUp),
            Phase::Script { issued, done } if issued < roles => {
                let want = usize::from(roles - issued);
                if issued == 0 && ctx.free().len() < want {
                    return Next::Pending(self.clone());
                }
                let next = Phase::Script { issued: issued + 1, done };
                call(Intent::Role { probe, kind, role: issued }, next)
            }
            Phase::Final => call(Intent::Final { probe, kind }, Phase::Finishing),
            Phase::SettingUp | Phase::Script { .. } | Phase::Finishing => {
                Next::Pending(self.clone())
            }
        }
    }
    fn update(self, _: &Ctx, event: &Event<Intent>) -> Option<Self> {
        let Event::Completed { body: Body::Call(intent), outcome, .. } = event else {
            return Some(self);
        };
        if intent.probe() != Some(self.probe) {
            return Some(self);
        }
        let roles = self.kind().roles();
        let all = (1u32 << roles) - 1;
        Some(match (intent, self.phase) {
            (Intent::Setup { .. }, Phase::SettingUp) if *outcome == Outcome::Ok => {
                self.with(Phase::Script { issued: 0, done: 0 })
            }
            (Intent::Setup { .. }, Phase::SettingUp) => self.next_probe(),
            (Intent::Role { role, .. }, Phase::Script { issued, done }) => {
                let done = done | (1 << role);
                if issued == roles && done == all {
                    self.with(Phase::Final)
                } else {
                    self.with(Phase::Script { issued, done })
                }
            }
            (Intent::Final { .. }, Phase::Finishing) => self.next_probe(),
            _ => self,
        })
    }
}
