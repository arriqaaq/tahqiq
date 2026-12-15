use std::fmt::Display;
use wire::{Certainty, Hello, OpKind, Refusal, RefusalSpec, Retries, names};
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Refusals {
    specs: Vec<RefusalSpec>,
}
impl Refusals {
    #[must_use]
    pub fn new() -> Refusals {
        Refusals::default()
    }
    #[must_use]
    pub fn from_specs(specs: &[RefusalSpec]) -> Refusals {
        Refusals { specs: specs.to_vec() }
    }
    #[must_use]
    pub fn definite(self, name: &str) -> Refusals {
        self.with(name, Certainty::Definite, false)
    }
    #[must_use]
    pub fn indefinite(self, name: &str) -> Refusals {
        self.with(name, Certainty::Indefinite, false)
    }
    #[must_use]
    pub fn restarting(self, name: &str, certainty: Certainty) -> Refusals {
        self.with(name, certainty, true)
    }
    fn with(mut self, name: &str, certainty: Certainty, restart: bool) -> Refusals {
        self.specs.retain(|s| s.name != name);
        self.specs.push(RefusalSpec { name: name.to_string(), certainty, restart });
        self
    }
    #[must_use]
    pub fn specs(&self) -> Vec<RefusalSpec> {
        self.specs.clone()
    }
    #[must_use]
    pub fn refuse(&self, name: &str, detail: impl Display) -> Refusal {
        let certainty = self
            .specs
            .iter()
            .find(|s| s.name == name)
            .map_or(Certainty::Indefinite, |s| s.certainty);
        Refusal { name: name.to_string(), certainty, detail: detail.to_string() }
    }
    pub fn map<'a, E: Display>(&'a self, name: &'a str) -> impl FnOnce(E) -> Refusal + 'a {
        move |e| self.refuse(name, e)
    }
}
pub fn definite<E: Display>(name: &str) -> impl FnOnce(E) -> Refusal + '_ {
    move |e| Refusal::definite(name, e.to_string())
}
pub fn indefinite<E: Display>(name: &str) -> impl FnOnce(E) -> Refusal + '_ {
    move |e| Refusal::indefinite(name, e.to_string())
}
#[derive(Debug, Clone)]
pub(crate) struct Policy {
    specs: Vec<RefusalSpec>,
    retries: Retries,
}
impl Policy {
    pub(crate) fn new(hello: &Hello) -> Policy {
        Policy { specs: hello.refusals.clone(), retries: hello.retries }
    }
    pub(crate) fn apply(&self, op: Option<OpKind>, mut r: Refusal) -> (Refusal, Option<String>) {
        let mut restart = None;
        if let Some(spec) = self.specs.iter().find(|s| s.name == r.name) {
            r.certainty = r.certainty.weakest(spec.certainty);
            if spec.restart {
                restart = Some(r.name.clone());
            }
        } else if !names::is_reserved(&r.name) {
            r.certainty = Certainty::Indefinite;
            restart = Some(format!("undeclared refusal {}", r.name));
        }
        if self.retries == Retries::Writes && op.is_some_and(OpKind::writes) {
            r.certainty = Certainty::Indefinite;
        }
        (r, restart)
    }
}
