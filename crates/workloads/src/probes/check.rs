use super::catalogue::{Kind, Shown};
use super::{Intent, Reads, Traced, Ver};
use history::{Entry, Event, Outcome};
use std::collections::BTreeMap;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub probe: u64,
    pub kind: Kind,
    pub shown: Shown,
    pub at: u64,
    pub detail: String,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Judged {
    pub observations: Vec<Observation>,
    pub judged: usize,
    pub unjudged: usize,
}
#[derive(Debug, Clone, Default)]
struct Txn {
    invoked: u64,
    done: Option<(u64, Outcome, Option<Reads>)>,
}
impl Txn {
    fn outcome(&self) -> Option<Outcome> {
        self.done.as_ref().map(|d| d.1)
    }
    fn reads(&self) -> Option<&Reads> {
        self.done.as_ref().and_then(|d| d.2.as_ref())
    }
}
#[derive(Debug, Clone, Default)]
struct Probe {
    kind: Option<Kind>,
    setup: Option<Txn>,
    roles: BTreeMap<u8, Txn>,
    last: Option<Txn>,
}
pub(super) struct Outcomes<'a> {
    pub(super) roles: Vec<(Outcome, &'a Reads)>,
    pub(super) last: Option<&'a Reads>,
}
#[must_use]
pub fn together(entries: &[Entry]) -> Vec<Vec<u64>> {
    let mut by: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for e in entries {
        if let Event::Invoke { intent, .. } = &e.event
            && let Ok(i) = ciborium::from_reader::<Intent, _>(&intent.0[..])
        {
            let probe = match i {
                Intent::Setup { probe, .. }
                | Intent::Role { probe, .. }
                | Intent::Final { probe, .. } => probe,
                Intent::Recover(_) => continue,
            };
            by.entry(probe).or_default().push(e.index);
        }
    }
    by.into_values().filter(|g| g.len() > 1).collect()
}
#[must_use]
pub fn check(entries: &[Entry], lossy: &[(u64, u64)]) -> Judged {
    let mut probes: BTreeMap<u64, Probe> = BTreeMap::new();
    let mut of: BTreeMap<u64, (u64, Option<u8>)> = BTreeMap::new();
    for e in entries {
        match &e.event {
            Event::Invoke { intent, .. } => {
                let Ok(i) = ciborium::from_reader::<Intent, _>(&intent.0[..]) else { continue };
                let t = Txn { invoked: e.index, done: None };
                let (probe, kind, role) = match i {
                    Intent::Setup { probe, kind } => (probe, kind, None),
                    Intent::Role { probe, kind, role } => (probe, kind, Some(role)),
                    Intent::Final { probe, kind } => (probe, kind, Some(u8::MAX)),
                    Intent::Recover(_) => continue,
                };
                let p = probes.entry(probe).or_default();
                p.kind = Some(kind);
                match role {
                    None => p.setup = Some(t),
                    Some(u8::MAX) => p.last = Some(t),
                    Some(r) => {
                        p.roles.insert(r, t);
                    }
                }
                of.insert(e.index, (probe, role));
            }
            Event::Complete { invoke, completion, .. } => {
                let Some(&(probe, role)) = of.get(invoke) else { continue };
                let reads = ciborium::from_reader::<Reads, _>(&completion.value.0[..]).ok();
                let done = Some((e.index, completion.outcome, reads));
                if let Some(t) = slot(probes.entry(probe).or_default(), role) {
                    t.done = done;
                }
            }
            _ => {}
        }
    }
    let mut out = Judged::default();
    for (id, p) in &probes {
        match judge(*id, p, lossy) {
            Some(Some(o)) => {
                out.judged += 1;
                out.observations.push(o);
            }
            Some(None) => out.judged += 1,
            None => out.unjudged += 1,
        }
    }
    out
}
fn slot(p: &mut Probe, role: Option<u8>) -> Option<&mut Txn> {
    match role {
        None => p.setup.as_mut(),
        Some(u8::MAX) => p.last.as_mut(),
        Some(r) => p.roles.get_mut(&r),
    }
}
fn judge(id: u64, p: &Probe, lossy: &[(u64, u64)]) -> Option<Option<Observation>> {
    let kind = p.kind?;
    let setup = p.setup.as_ref()?;
    if setup.outcome()? != Outcome::Ok {
        return None;
    }
    let mut roles = Vec::new();
    let mut end = setup.done.as_ref()?.0;
    for r in 0..kind.roles() {
        let t = p.roles.get(&r)?;
        let (at, outcome, reads) = t.done.as_ref()?;
        if *outcome == Outcome::Info {
            return None;
        }
        roles.push((*outcome, reads.as_ref()?));
        end = end.max(*at);
    }
    let last = p.last.as_ref().filter(|t| t.outcome() == Some(Outcome::Ok));
    if let Some((at, ..)) = last.and_then(|t| t.done.as_ref()) {
        end = end.max(*at);
    }
    let start = setup.invoked;
    if lossy.iter().any(|&(open, close)| open <= end && start <= close) {
        return None;
    }
    let o = Outcomes { roles, last: last.and_then(Txn::reads) };
    Some(predicate(kind, &o).map(|detail| Observation {
        probe: id,
        kind,
        shown: kind.anomaly(),
        at: end,
        detail: format!("probe {id} ({}): {detail}", kind.name()),
    }))
}
fn reads_of(r: &Reads, slot: u8) -> Vec<Option<Ver>> {
    r.trace
        .iter()
        .filter_map(|t| match t {
            Traced::Read { slot: s, saw } if *s == slot => Some(*saw),
            Traced::Scanned { rows } => {
                Some(rows.iter().find(|(s, _)| *s == slot).map(|(_, v)| *v))
            }
            _ => None,
        })
        .collect()
}
fn first_read(r: &Reads, slot: u8) -> Option<Option<Ver>> {
    r.trace.iter().find_map(|t| match t {
        Traced::Read { slot: s, saw } if *s == slot => Some(*saw),
        Traced::Scanned { rows } => Some(rows.iter().find(|(s, _)| *s == slot).map(|(_, v)| *v)),
        Traced::Wrote { slot: s, prev, .. } if *s == slot => Some(*prev),
        _ => None,
    })
}
fn writes(r: &Reads) -> Vec<(u8, Ver, Option<Ver>)> {
    r.trace
        .iter()
        .filter_map(|t| match t {
            Traced::Wrote { slot, version, prev } => Some((*slot, *version, *prev)),
            _ => None,
        })
        .collect()
}
fn last_write(r: &Reads, slot: u8) -> Option<Ver> {
    writes(r).into_iter().rev().find(|w| w.0 == slot).map(|w| w.1)
}
fn reads_from(a: &Reads, b: &Reads) -> Option<String> {
    (0..super::SLOTS).find_map(|slot| {
        let v = last_write(b, slot)?;
        reads_of(a, slot).contains(&Some(v)).then(|| format!("slot {slot} read {}", show(Some(v))))
    })
}
fn anti(a: &Reads, b: &Reads, setup: &[u8]) -> Option<String> {
    writes(b).into_iter().find_map(|(slot, v, prev)| {
        let next = prev.is_some() || !setup.contains(&slot);
        let sole = last_write(a, slot).is_none();
        (next && sole && reads_of(a, slot).contains(&prev))
            .then(|| format!("slot {slot} read {} that {} replaced", show(prev), show(Some(v))))
    })
}
fn overwrote(a: &Reads, b: &Reads) -> Option<String> {
    let mine = writes(a);
    writes(b).into_iter().find_map(|(slot, v, prev)| {
        let p = prev?;
        mine.iter()
            .any(|w| w.0 == slot && w.1 == p)
            .then(|| format!("slot {slot}: {} over {}", show(Some(v)), show(Some(p))))
    })
}
fn show(v: Option<Ver>) -> String {
    v.map_or_else(|| "absent".into(), |v| format!("{}.{}", v.writer, v.seq))
}
pub(super) fn predicate(kind: Kind, o: &Outcomes<'_>) -> Option<String> {
    let ok = |i: usize| o.roles[i].0 == Outcome::Ok;
    let (t1, t2) = (o.roles[0].1, o.roles[1].1);
    match kind {
        Kind::G0 => {
            if !(ok(0) && ok(1)) {
                return None;
            }
            let a = overwrote(t1, t2)?;
            let b = overwrote(t2, t1)?;
            Some(format!("T2 overwrote T1 ({a}) and T1 overwrote T2 ({b}), both committed"))
        }
        Kind::G1a => {
            if o.roles[0].0 != Outcome::Fail {
                return None;
            }
            let aborted: Vec<(u8, Ver)> = writes(t1).into_iter().map(|w| (w.0, w.1)).collect();
            let readers = ok(1)
                .then_some(("T2", t2))
                .into_iter()
                .chain(o.last.map(|r| ("the final read", r)));
            for (who, r) in readers {
                for &(slot, v) in &aborted {
                    if reads_of(r, slot).contains(&Some(v)) {
                        return Some(format!(
                            "{who} read slot {slot} as {}, written by T1, which aborted",
                            show(Some(v))
                        ));
                    }
                }
            }
            None
        }
        Kind::G1b => {
            if !ok(0) {
                return None;
            }
            let w = writes(t1);
            let readers = ok(1)
                .then_some(("T2", t2))
                .into_iter()
                .chain(o.last.map(|r| ("the final read", r)));
            for (who, r) in readers {
                for &(slot, v, _) in &w {
                    let later = last_write(t1, slot).is_some_and(|l| l != v);
                    if later && reads_of(r, slot).contains(&Some(v)) {
                        return Some(format!(
                            "{who} read slot {slot} as {}, which T1 overwrote before committing",
                            show(Some(v))
                        ));
                    }
                }
            }
            None
        }
        Kind::G1c => {
            if !(ok(0) && ok(1)) {
                return None;
            }
            let a = reads_from(t1, t2)?;
            let b = reads_from(t2, t1)?;
            Some(format!("T1 read T2's write ({a}) and T2 read T1's ({b}), both committed"))
        }
        Kind::LostUpdate => {
            if !(ok(0) && ok(1)) {
                return None;
            }
            (0..super::SLOTS).find_map(|slot| {
                let (a, b) = (first_read(t1, slot)?, first_read(t2, slot)?);
                let both = last_write(t1, slot).is_some() && last_write(t2, slot).is_some();
                (both && a == b).then(|| {
                    format!(
                        "both read slot {slot} as {} and both wrote it, both committed",
                        show(a)
                    )
                })
            })
        }
        Kind::ReadSkew | Kind::Pmp => {
            if !(ok(0) && ok(1)) {
                return None;
            }
            let a = anti(t1, t2, kind.setup())?;
            let b = reads_from(t1, t2)?;
            Some(format!("T1 read before T2 ({a}) and after it ({b}), both committed"))
        }
        Kind::WriteSkew | Kind::PhantomSkew => {
            if !(ok(0) && ok(1)) {
                return None;
            }
            let a = anti(t1, t2, kind.setup())?;
            let b = anti(t2, t1, kind.setup())?;
            Some(format!("T1 read before T2 ({a}) and T2 before T1 ({b}), both committed"))
        }
    }
}
