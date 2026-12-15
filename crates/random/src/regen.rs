use crate::Decision;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
type Answers = Arc<Mutex<Vec<Decision>>>;
#[derive(Debug, Default)]
pub struct Regeneration {
    given: BTreeMap<String, Vec<Decision>>,
    used: Mutex<BTreeMap<String, Vec<Answers>>>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Used {
    pub logs: BTreeMap<String, Vec<Decision>>,
    pub conflicted: Vec<String>,
}
impl Regeneration {
    #[must_use]
    pub fn new(given: BTreeMap<String, Vec<Decision>>) -> Arc<Regeneration> {
        Arc::new(Regeneration { given, used: Mutex::new(BTreeMap::new()) })
    }
    #[must_use]
    pub fn given(&self, name: &str) -> Option<&[Decision]> {
        self.given.get(name).map(Vec::as_slice)
    }
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.given.keys().map(String::as_str)
    }
    #[must_use]
    pub fn used(&self) -> Used {
        let used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out = Used::default();
        for (name, all) in used.iter() {
            let logs: Vec<Vec<Decision>> = all
                .iter()
                .map(|a| a.lock().unwrap_or_else(PoisonError::into_inner).clone())
                .collect();
            let Some(longest) = logs.iter().min_by(|a, b| {
                b.len().cmp(&a.len()).then_with(|| a.iter().map(order).cmp(b.iter().map(order)))
            }) else {
                continue;
            };
            if longest.is_empty() {
                continue;
            }
            if logs.iter().any(|l| !longest.starts_with(l)) {
                out.conflicted.push(name.clone());
            }
            out.logs.insert(name.clone(), longest.clone());
        }
        out
    }
    pub(crate) fn open(self: &Arc<Self>, name: &str, answers: Vec<Decision>) -> Published {
        let a: Answers = Arc::new(Mutex::new(answers));
        self.used
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(name.to_string())
            .or_default()
            .push(a.clone());
        Published { regeneration: self.clone(), name: name.to_string(), answers: a }
    }
}
fn order(d: &Decision) -> (u8, u64, u64) {
    match *d {
        Decision::Bits { value } => (0, value, 0),
        Decision::Choose { n, value } => (1, n, value),
        Decision::Chance { p_bits, value } => (2, p_bits, u64::from(value)),
        Decision::Unit { bits } => (3, bits, 0),
    }
}
#[derive(Debug)]
pub(crate) struct Published {
    regeneration: Arc<Regeneration>,
    name: String,
    answers: Answers,
}
impl Published {
    pub(crate) fn push(&self, d: Decision) {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner).push(d);
    }
    pub(crate) fn len(&self) -> usize {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner).len()
    }
    pub(crate) fn truncate(&self, n: usize) {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner).truncate(n);
    }
}
impl Clone for Published {
    fn clone(&self) -> Published {
        let so_far = self.answers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        self.regeneration.open(&self.name, so_far)
    }
}
