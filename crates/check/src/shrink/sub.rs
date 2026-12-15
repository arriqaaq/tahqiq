use history::{DecisionValue, Entry, Event, FaultOp, FaultStep, Mop, VersionRef};
use std::collections::{BTreeMap, BTreeSet};
use types::TxnId;
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Removal {
    pub entries: BTreeSet<u64>,
    pub mops: BTreeMap<u64, BTreeSet<usize>>,
}
impl Removal {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.mops.values().all(BTreeSet::is_empty)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unnumbered {
    Writer { invoke: u64, writer: TxnId },
    NotDense { position: u64 },
    Dangling { index: u64, to: u64 },
}
impl std::fmt::Display for Unnumbered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unnumbered::Writer { invoke, writer } => {
                write!(
                    f,
                    "the transaction invoked at {invoke} writes as {}, not as its invocation",
                    writer.0
                )
            }
            Unnumbered::NotDense { position } => {
                write!(f, "entry {position} does not carry its position as its index")
            }
            Unnumbered::Dangling { index, to } => {
                write!(f, "entry {index} refers to {to}, not an earlier entry")
            }
        }
    }
}
#[must_use]
pub fn mops(e: &Entry) -> Option<&[Mop]> {
    match &e.event {
        Event::Complete { observed, .. } | Event::Late { observed, .. } => Some(&observed.mops),
        Event::Abandon { recorded, .. } => Some(recorded),
        _ => None,
    }
}
fn mops_mut(e: &mut Entry) -> Option<&mut Vec<Mop>> {
    match &mut e.event {
        Event::Complete { observed, .. } | Event::Late { observed, .. } => Some(&mut observed.mops),
        Event::Abandon { recorded, .. } => Some(recorded),
        _ => None,
    }
}
fn own_writer(m: &Mop) -> Option<TxnId> {
    match m {
        Mop::Write { version, .. } | Mop::Cas { version, .. } => Some(version.writer),
        _ => None,
    }
}
pub fn renumberable(entries: &[Entry]) -> Result<(), Unnumbered> {
    for (i, e) in entries.iter().enumerate() {
        if e.index != i as u64 {
            return Err(Unnumbered::NotDense { position: i as u64 });
        }
        if let Some(to) = refers_to(e)
            && to >= e.index
        {
            return Err(Unnumbered::Dangling { index: e.index, to });
        }
        let invoke = match &e.event {
            Event::Complete { invoke, .. }
            | Event::Abandon { invoke, .. }
            | Event::Late { invoke, .. } => *invoke,
            _ => continue,
        };
        for m in mops(e).unwrap_or_default() {
            if let Some(w) = own_writer(m)
                && w != TxnId(invoke)
            {
                return Err(Unnumbered::Writer { invoke, writer: w });
            }
        }
    }
    Ok(())
}
fn txn_ids(m: &Mop, out: &mut BTreeSet<TxnId>) {
    let mut v = |r: &VersionRef| {
        out.insert(r.writer);
        if let Some((p, _)) = r.prev {
            out.insert(p);
        }
    };
    match m {
        Mop::Read { version, elements, .. } => {
            version.iter().for_each(&mut v);
            elements.iter().for_each(v);
        }
        Mop::Write { version, .. } => v(version),
        Mop::Scan { rows, .. } => rows.iter().for_each(|(_, r)| v(r)),
        Mop::Cas { expected, version, .. } => {
            expected.iter().for_each(&mut v);
            v(version);
        }
        Mop::Delete { .. } | Mop::DeleteRange { .. } | Mop::Stamp { .. } | Mop::Count { .. } => {}
    }
}
fn remap_mop(m: &mut Mop, f: &impl Fn(TxnId) -> TxnId) {
    let v = |r: &mut VersionRef| {
        r.writer = f(r.writer);
        if let Some((p, _)) = &mut r.prev {
            *p = f(*p);
        }
    };
    match m {
        Mop::Read { version, elements, .. } => {
            version.iter_mut().for_each(v);
            elements.iter_mut().for_each(v);
        }
        Mop::Write { version, .. } => v(version),
        Mop::Scan { rows, .. } => rows.iter_mut().for_each(|(_, r)| v(r)),
        Mop::Cas { expected, version, .. } => {
            expected.iter_mut().for_each(v);
            v(version);
        }
        Mop::Delete { .. } | Mop::DeleteRange { .. } | Mop::Stamp { .. } | Mop::Count { .. } => {}
    }
}
fn ballast_done(stream: &str, value: &DecisionValue) -> Option<u64> {
    let DecisionValue::Data(p) = value else { return None };
    if stream != crate::ballast::STREAM {
        return None;
    }
    let map = p.0.as_map()?;
    let field = |name: &str| map.iter().find(|(k, _)| k.as_text() == Some(name)).map(|(_, v)| v);
    if field("record")?.as_text()? != "done" {
        return None;
    }
    u64::try_from(field("op")?.as_integer()?).ok()
}
fn set_ballast_done(value: &mut DecisionValue, op: u64) {
    let DecisionValue::Data(p) = value else { return };
    let Some(map) = p.0.as_map_mut() else { return };
    let Ok(op) = history::Payload::encode(&op) else { return };
    for (k, v) in map.iter_mut() {
        if k.as_text() == Some("op") {
            v.clone_from(&op.0);
        }
    }
}
#[must_use]
pub fn refers_to(e: &Entry) -> Option<u64> {
    match &e.event {
        Event::Complete { invoke, .. }
        | Event::Abandon { invoke, .. }
        | Event::Late { invoke, .. }
        | Event::FaultOp { op: FaultOp { step: FaultStep::Complete { invoke }, .. }, .. } => {
            Some(*invoke)
        }
        Event::Decision { stream, value } => ballast_done(&stream.0, value),
        _ => None,
    }
}
#[must_use]
pub fn build(entries: &[Entry], removal: &Removal) -> (Vec<Entry>, Vec<u64>) {
    let mut removed = removal.entries.clone();
    for e in entries {
        if let Some(r) = refers_to(e)
            && removed.contains(&r)
        {
            removed.insert(e.index);
        }
    }
    let kept: Vec<&Entry> = entries.iter().filter(|e| !removed.contains(&e.index)).collect();
    let new_len = kept.len() as u64;
    let position: BTreeMap<u64, u64> =
        kept.iter().enumerate().map(|(i, e)| (e.index, i as u64)).collect();
    let invocations: BTreeSet<u64> =
        kept.iter().filter(|e| matches!(e.event, Event::Invoke { .. })).map(|e| e.index).collect();
    let mut out: Vec<Entry> = Vec::with_capacity(kept.len());
    for e in &kept {
        let mut e = (*e).clone();
        let drop = removal.mops.get(&e.index);
        if let (Some(list), Some(drop)) = (mops_mut(&mut e), drop) {
            let mut at = 0;
            list.retain(|_| {
                let keep = !drop.contains(&at);
                at += 1;
                keep
            });
        }
        out.push(e);
    }
    let new_invocations: BTreeSet<u64> =
        (0..new_len).filter(|&i| matches!(kept[i as usize].event, Event::Invoke { .. })).collect();
    let mut named = BTreeSet::new();
    for e in &out {
        for m in mops(e).unwrap_or_default() {
            txn_ids(m, &mut named);
        }
    }
    let strays: Vec<TxnId> = named.into_iter().filter(|t| !invocations.contains(&t.0)).collect();
    let mut fresh = strays.iter().map(|t| t.0 + 1).max().unwrap_or(0).max(new_len);
    let stray: BTreeMap<TxnId, TxnId> = strays
        .into_iter()
        .map(|t| {
            if new_invocations.contains(&t.0) {
                fresh += 1;
                (t, TxnId(fresh - 1))
            } else {
                (t, t)
            }
        })
        .collect();
    let f = |t: TxnId| -> TxnId {
        if invocations.contains(&t.0) { TxnId(position[&t.0]) } else { stray[&t] }
    };
    let mut origin = Vec::with_capacity(out.len());
    for (i, e) in out.iter_mut().enumerate() {
        origin.push(e.index);
        e.index = i as u64;
        match &mut e.event {
            Event::Complete { invoke, .. }
            | Event::Abandon { invoke, .. }
            | Event::Late { invoke, .. }
            | Event::FaultOp { op: FaultOp { step: FaultStep::Complete { invoke }, .. }, .. } => {
                *invoke = position[invoke];
            }
            Event::Decision { stream, value } => {
                if let Some(op) = ballast_done(&stream.0, value) {
                    set_ballast_done(value, position[&op]);
                }
            }
            _ => {}
        }
        if let Some(list) = mops_mut(e) {
            for m in list {
                remap_mop(m, &f);
            }
        }
    }
    (out, origin)
}
