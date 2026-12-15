use super::labels::LabelSet;
use history::certificate::{CycleBase, CycleClass, Label, OrderKind};
#[must_use]
pub fn class(base: CycleBase, item: bool, order: OrderKind) -> CycleClass {
    let item = item && !matches!(base, CycleBase::G0 | CycleBase::G1c);
    CycleClass { base, item, order }
}
#[must_use]
pub fn classify(labels: &[Label]) -> Option<CycleClass> {
    if labels.is_empty() {
        return None;
    }
    let n = labels.len();
    let anti = labels.iter().filter(|l| l.is_anti()).count();
    let adjacent = (0..n).any(|i| labels[i].is_anti() && labels[(i + 1) % n].is_anti());
    let has = |p: fn(&Label) -> bool| labels.iter().any(p);
    let base = match anti {
        0 => {
            if has(|l| matches!(l, Label::Wr | Label::Wrp)) {
                CycleBase::G1c
            } else if has(|l| matches!(l, Label::Ww | Label::Wwp)) {
                CycleBase::G0
            } else {
                return None;
            }
        }
        1 => CycleBase::GSingle,
        _ if adjacent => CycleBase::G2,
        _ => CycleBase::GNonadjacent,
    };
    let item = !has(|l| *l == Label::Rwp);
    let order = if has(|l| *l == Label::Realtime) {
        OrderKind::Realtime
    } else if has(|l| *l == Label::Process) {
        OrderKind::Process
    } else {
        OrderKind::None
    };
    Some(class(base, item, order))
}
#[must_use]
pub fn all_classes() -> Vec<CycleClass> {
    let bases = [
        (CycleBase::G0, false),
        (CycleBase::G1c, false),
        (CycleBase::GSingle, true),
        (CycleBase::GSingle, false),
        (CycleBase::GNonadjacent, true),
        (CycleBase::GNonadjacent, false),
        (CycleBase::G2, true),
        (CycleBase::G2, false),
    ];
    let orders = [OrderKind::None, OrderKind::Process, OrderKind::Realtime];
    bases
        .into_iter()
        .flat_map(|(b, item)| orders.into_iter().map(move |o| class(b, item, o)))
        .collect()
}
#[must_use]
pub fn implies(a: CycleClass, b: CycleClass) -> bool {
    if a.order > b.order {
        return false;
    }
    use CycleBase::*;
    match (a.base, a.item, b.base, b.item) {
        (x, ai, y, bi) if x == y => ai || !bi || matches!(x, G0 | G1c),
        (G0, _, G1c, _) => true,
        (GSingle, true, GNonadjacent | G2, _) => true,
        (GSingle, false, GNonadjacent, false) => true,
        (GSingle, false, G2, false) => true,
        (GNonadjacent, true, G2, _) => true,
        (GNonadjacent, false, G2, false) => true,
        _ => false,
    }
}
fn family(o: OrderKind) -> u8 {
    match o {
        OrderKind::None => 0,
        OrderKind::Process => 1,
        OrderKind::Realtime => 2,
    }
}
#[must_use]
pub fn order_labels(o: OrderKind) -> LabelSet {
    match family(o) {
        0 => LabelSet::EMPTY,
        1 => LabelSet::PROCESS,
        _ => LabelSet::ORDER,
    }
}
#[must_use]
pub fn allowed_labels(c: CycleClass) -> LabelSet {
    let data = match c.base {
        CycleBase::G0 => LabelSet::WRITE_WRITE,
        CycleBase::G1c => LabelSet::DEPENDENCY,
        _ => LabelSet::DEPENDENCY.union(if c.item { LabelSet::ANTI_ITEM } else { LabelSet::ANTI }),
    };
    data.union(order_labels(c.order))
}
#[must_use]
pub fn anti_labels(c: CycleClass) -> LabelSet {
    match c.base {
        CycleBase::G0 | CycleBase::G1c => LabelSet::EMPTY,
        _ if c.item => LabelSet::ANTI_ITEM,
        _ => LabelSet::ANTI,
    }
}
