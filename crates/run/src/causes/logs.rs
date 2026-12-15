use super::faults::Fault;
use std::collections::{BTreeMap, BTreeSet};
pub type Logs = BTreeMap<String, BTreeSet<String>>;
#[must_use]
pub fn templates(logs: &[(String, String)]) -> Logs {
    let mut out: Logs = BTreeMap::new();
    for (who, text) in logs {
        let set = out.entry(who.clone()).or_default();
        for line in crate::coverage::whole_lines(text) {
            set.insert(crate::coverage::template(line));
        }
    }
    out
}
#[derive(Debug, Clone, Default)]
pub struct Ranker {
    failing: Vec<Logs>,
    passing: Vec<Logs>,
}
impl Ranker {
    pub fn add(&mut self, logs: Logs, failed: bool) {
        if failed {
            self.failing.push(logs);
        } else {
            self.passing.push(logs);
        }
    }
    #[must_use]
    pub fn messages(&self) -> BTreeMap<String, BTreeSet<String>> {
        let passing: BTreeSet<&String> =
            self.passing.iter().flat_map(|l| l.values().flatten()).collect();
        let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for logs in &self.failing {
            for (who, set) in logs {
                for t in set.iter().filter(|t| !passing.contains(t)) {
                    out.entry(t.clone()).or_default().insert(who.clone());
                }
            }
        }
        out
    }
    #[must_use]
    pub fn scores(&self, faults: &[Fault]) -> Vec<usize> {
        let messages = self.messages();
        faults
            .iter()
            .map(|f| {
                let touched = touched(f);
                messages
                    .values()
                    .filter(|who| who.iter().any(|w| touched.iter().any(|t| matches(t, w))))
                    .count()
            })
            .collect()
    }
    #[must_use]
    pub fn rank(&self, faults: &[Fault]) -> Vec<usize> {
        let scores = self.scores(faults);
        let mut order: Vec<usize> = (0..faults.len()).collect();
        order.sort_by_key(|&i| (std::cmp::Reverse(scores[i]), i));
        order
    }
}
type Touched = (u32, Option<u32>);
fn touched(f: &Fault) -> Vec<Touched> {
    let mut out = Vec::new();
    for n in &f.nodes {
        match f.incarnation {
            Some(i) => {
                out.push((n.0, Some(i)));
                if f.ends.is_some() || f.package == "power" || f.package == "rot" {
                    out.push((n.0, Some(i + 1)));
                }
            }
            None => out.push((n.0, None)),
        }
    }
    out
}
fn matches(t: &Touched, who: &str) -> bool {
    let mut parts = who.split(' ');
    let (Some("node"), Some(n), Some("incarnation"), Some(i)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let (Ok(n), Ok(i)) = (n.parse::<u32>(), i.parse::<u32>()) else { return false };
    n == t.0 && t.1.is_none_or(|x| x == i)
}
