use std::collections::BTreeMap;
use std::ops::Range;
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Ranges {
    spans: BTreeMap<u64, u64>,
}
impl Ranges {
    pub(crate) fn of(r: Range<u64>) -> Ranges {
        let mut s = Ranges::default();
        s.insert(r);
        s
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = Range<u64>> + '_ {
        self.spans.iter().map(|(s, e)| *s..*e)
    }
    pub(crate) fn insert(&mut self, r: Range<u64>) {
        if r.is_empty() {
            return;
        }
        let (mut start, mut end) = (r.start, r.end);
        let touching: Vec<u64> = self
            .spans
            .range(..=end)
            .filter(|(s, e)| **e >= start && **s <= end)
            .map(|(s, _)| *s)
            .collect();
        for s in touching {
            if let Some(e) = self.spans.remove(&s) {
                start = start.min(s);
                end = end.max(e);
            }
        }
        self.spans.insert(start, end);
    }
    pub(crate) fn take(&mut self, r: Range<u64>) -> Ranges {
        let mut taken = Ranges::default();
        if r.is_empty() {
            return taken;
        }
        let overlapping: Vec<(u64, u64)> = self
            .spans
            .range(..r.end)
            .filter(|(_, e)| **e > r.start)
            .map(|(s, e)| (*s, *e))
            .collect();
        for (s, e) in overlapping {
            self.spans.remove(&s);
            if s < r.start {
                self.spans.insert(s, r.start);
            }
            if e > r.end {
                self.spans.insert(r.end, e);
            }
            taken.insert(s.max(r.start)..e.min(r.end));
        }
        taken
    }
    pub(crate) fn overlaps(&self, r: &Range<u64>) -> bool {
        !r.is_empty() && self.spans.range(..r.end).any(|(_, e)| *e > r.start)
    }
    pub(crate) fn extend(&mut self, other: &Ranges) {
        for r in other.iter() {
            self.insert(r);
        }
    }
    pub(crate) fn split_retain(
        &self,
        split: impl Fn(u64) -> u64,
        keep: impl Fn(u64) -> bool,
    ) -> Ranges {
        let mut out = Ranges::default();
        for r in self.iter() {
            let mut at = r.start;
            while at < r.end {
                let end = split(at).clamp(at + 1, r.end);
                if keep(at) {
                    out.insert(at..end);
                }
                at = end;
            }
        }
        out
    }
}
