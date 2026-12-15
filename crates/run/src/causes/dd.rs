use super::stats::Verdict;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
pub type Config = BTreeSet<usize>;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Isolated {
    pub pass: Config,
    pub fail: Config,
    pub tests: Vec<(Config, Verdict)>,
    pub stopped: Option<String>,
}
impl Isolated {
    #[must_use]
    pub fn difference(&self) -> Config {
        self.fail.difference(&self.pass).copied().collect()
    }
}
fn split(delta: &Config, n: usize) -> Vec<Config> {
    let items: Vec<usize> = delta.iter().copied().collect();
    let n = n.clamp(1, items.len().max(1));
    let mut out = Vec::with_capacity(n);
    let mut start = 0;
    for i in 0..n {
        let len = items.len() / n + usize::from(i < items.len() % n);
        out.push(items[start..start + len].iter().copied().collect());
        start += len;
    }
    out
}
struct Tester<F> {
    test: F,
    seen: BTreeMap<Config, Verdict>,
    order: Vec<(Config, Verdict)>,
    budget: usize,
    stopped: Option<String>,
}
impl<F: FnMut(&Config) -> Result<Verdict, String>> Tester<F> {
    fn verdict(&mut self, c: &Config) -> Option<Verdict> {
        if let Some(v) = self.seen.get(c) {
            return Some(v.clone());
        }
        if self.stopped.is_some() {
            return None;
        }
        if self.order.len() >= self.budget {
            self.stopped = Some(format!("the budget of {} tests", self.budget));
            return None;
        }
        match (self.test)(c) {
            Ok(v) => {
                self.seen.insert(c.clone(), v.clone());
                self.order.push((c.clone(), v.clone()));
                Some(v)
            }
            Err(e) => {
                self.stopped = Some(format!("a test could not be made: {e}"));
                None
            }
        }
    }
}
pub fn dd(
    pass: Config,
    fail: Config,
    budget: usize,
    test: impl FnMut(&Config) -> Result<Verdict, String>,
) -> Isolated {
    let mut t = Tester { test, seen: BTreeMap::new(), order: Vec::new(), budget, stopped: None };
    t.seen.insert(pass.clone(), Verdict::Passes);
    t.seen.insert(fail.clone(), Verdict::Fails);
    let (mut p, mut f, mut n) = (pass, fail, 2usize);
    loop {
        let delta: Config = f.difference(&p).copied().collect();
        if delta.len() <= 1 {
            break;
        }
        let parts = split(&delta, n);
        let with = |d: &Config| -> Config { p.union(d).copied().collect() };
        let less = |d: &Config| -> Config { f.difference(d).copied().collect() };
        if let Some(d) = parts.iter().find(|d| t.verdict(&with(d)) == Some(Verdict::Fails)) {
            f = with(d);
            n = 2;
            continue;
        }
        if let Some(d) = parts.iter().find(|d| t.verdict(&less(d)) == Some(Verdict::Passes)) {
            p = less(d);
            n = 2;
            continue;
        }
        if let Some(d) = parts.iter().find(|d| t.verdict(&with(d)) == Some(Verdict::Passes)) {
            p = with(d);
            n = (n - 1).max(2);
            continue;
        }
        if let Some(d) = parts.iter().find(|d| t.verdict(&less(d)) == Some(Verdict::Fails)) {
            f = less(d);
            n = (n - 1).max(2);
            continue;
        }
        if t.stopped.is_some() {
            break;
        }
        if n < delta.len() {
            n = (2 * n).min(delta.len());
            continue;
        }
        break;
    }
    Isolated { pass: p, fail: f, tests: t.order, stopped: t.stopped }
}
