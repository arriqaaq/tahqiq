use std::collections::BTreeMap;
use std::ops::Bound;
use wire::{Answer, Bytes, Op, Refusal, Row, names};
pub type KeyBounds<'a> = (Bound<&'a [u8]>, Bound<&'a [u8]>);
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Page {
    pub rows: Vec<Row>,
    pub next: Option<Bytes>,
}
impl From<Page> for Answer {
    fn from(p: Page) -> Answer {
        Answer::Page { rows: p.rows, next: p.next }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanRequest {
    pub lo: Bytes,
    pub hi: Bytes,
    pub limit: Option<u32>,
    pub reverse: bool,
    pub page: u32,
    pub after: Option<Bytes>,
}
impl ScanRequest {
    #[must_use]
    pub fn from_op(op: &Op) -> Option<ScanRequest> {
        match op {
            Op::Scan { lo, hi, limit, reverse, page, after } => Some(ScanRequest {
                lo: lo.clone(),
                hi: hi.clone(),
                limit: *limit,
                reverse: *reverse,
                page: (*page).max(1),
                after: after.clone(),
            }),
            _ => None,
        }
    }
    #[must_use]
    pub fn bounds(&self) -> Option<KeyBounds<'_>> {
        let mut lower = Bound::Included(self.lo.as_slice());
        let mut upper = Bound::Excluded(self.hi.as_slice());
        if let Some(after) = &self.after {
            if self.reverse {
                if after.as_slice() <= self.hi.as_slice() {
                    upper = Bound::Excluded(after.as_slice());
                }
            } else if after.as_slice() >= self.lo.as_slice() {
                lower = Bound::Excluded(after.as_slice());
            }
        }
        nonempty(lower, upper).then_some((lower, upper))
    }
    #[must_use]
    pub fn take(&self) -> usize {
        let page = self.page.max(1);
        self.limit.map_or(page, |l| l.min(page)) as usize
    }
    pub fn page<I, K, V>(&self, rows: I) -> Page
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<Bytes>,
        V: Into<Bytes>,
    {
        let complete_at_take = self.limit.is_some_and(|l| l as usize <= self.take());
        collect_page(rows, self.take(), complete_at_take)
    }
    pub fn page_of_map<V: AsRef<[u8]>>(&self, map: &BTreeMap<Vec<u8>, V>) -> Page {
        let Some(bounds) = self.bounds() else { return Page::default() };
        let range = map.range::<[u8], _>(bounds);
        let rows = |(k, v): (&Vec<u8>, &V)| (k.clone(), v.as_ref().to_vec());
        if self.reverse { self.page(range.rev().map(rows)) } else { self.page(range.map(rows)) }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyRequest {
    pub page: u32,
    pub after: Option<Bytes>,
}
impl VerifyRequest {
    #[must_use]
    pub fn bounds(&self) -> KeyBounds<'_> {
        match &self.after {
            Some(a) => (Bound::Excluded(a.as_slice()), Bound::Unbounded),
            None => (Bound::Unbounded, Bound::Unbounded),
        }
    }
    pub fn page<I, K, V>(&self, rows: I) -> Page
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<Bytes>,
        V: Into<Bytes>,
    {
        collect_page(rows, self.page.max(1) as usize, false)
    }
    pub fn page_of_map<V: AsRef<[u8]>>(&self, map: &BTreeMap<Vec<u8>, V>) -> Page {
        self.page(
            map.range::<[u8], _>(self.bounds()).map(|(k, v)| (k.clone(), v.as_ref().to_vec())),
        )
    }
}
pub fn cross_check(
    page: &Page,
    mut get: impl FnMut(&[u8]) -> Result<Option<Vec<u8>>, Refusal>,
) -> Result<(), Refusal> {
    for (key, value) in &page.rows {
        let point = get(key)?;
        if point.as_deref() != Some(value.as_slice()) {
            return Err(Refusal::definite(
                names::VERIFY_MISMATCH,
                format!("key {key:?}: scan read {value:?}, get read {:?}", point.map(Bytes)),
            ));
        }
    }
    Ok(())
}
fn collect_page<I, K, V>(rows: I, take: usize, complete_at_take: bool) -> Page
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<Bytes>,
    V: Into<Bytes>,
{
    if take == 0 {
        return Page::default();
    }
    let mut iter = rows.into_iter();
    let mut out: Vec<Row> = Vec::with_capacity(take.min(1024));
    for (k, v) in iter.by_ref() {
        out.push((k.into(), v.into()));
        if out.len() == take {
            break;
        }
    }
    let more = out.len() == take && !complete_at_take && iter.next().is_some();
    let next = if more { out.last().map(|(k, _)| k.clone()) } else { None };
    Page { rows: out, next }
}
fn nonempty(lower: Bound<&[u8]>, upper: Bound<&[u8]>) -> bool {
    match (lower, upper) {
        (Bound::Unbounded, _) | (_, Bound::Unbounded) => true,
        (Bound::Included(l), Bound::Included(u)) => l <= u,
        (Bound::Included(l) | Bound::Excluded(l), Bound::Excluded(u))
        | (Bound::Excluded(l), Bound::Included(u)) => l < u,
    }
}
