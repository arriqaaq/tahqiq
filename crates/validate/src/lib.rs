use history::certificate::{
    Attestation, Certificate, ConformanceWitness, CycleBase, CycleCertificate, CycleClass,
    DirectCertificate, DirectKind, Evidence, FORMAT, Finding, InfoChoice, Label, OpRef, OrderBasis,
    OrderKind, OrderRequirements, Return, Schedule, SnapStep, ViewCut, ViewWitness,
};
use history::{Entry, Event, Key, Mop, Outcome, VersionRef};
use std::collections::{BTreeMap, BTreeSet};
use types::{Contract, Incarnation, NodeId, ProcessId, TxnId};
#[derive(Debug, Clone, Copy)]
enum Scope<'a> {
    Certificate,
    Witness { earlier: &'a [BTreeSet<OpRef>] },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    pub rule: &'static str,
    pub detail: String,
}
impl core::fmt::Display for Rejection {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}: {}", self.rule, self.detail)
    }
}
fn reject<T>(rule: &'static str, detail: impl Into<String>) -> Result<T, Rejection> {
    Err(Rejection { rule, detail: detail.into() })
}
type Id = (TxnId, u32);
fn id(v: &VersionRef) -> Id {
    (v.writer, v.seq)
}
fn same(a: Option<&VersionRef>, b: Option<&VersionRef>) -> bool {
    a.map(id) == b.map(id)
}
#[derive(Debug)]
struct Op {
    invoke: u64,
    process: ProcessId,
    node: Option<NodeId>,
    incarnation: Option<Incarnation>,
    outcome: Outcome,
    completed: Option<u64>,
    mops: Vec<Mop>,
}
#[derive(Debug, Clone)]
struct Install {
    op: u64,
    mop: u32,
    version: VersionRef,
}
struct Index<'a> {
    entries: &'a [Entry],
    ops: BTreeMap<u64, Op>,
    installs: BTreeMap<Id, Install>,
    ambiguous: BTreeSet<Id>,
    committed: BTreeSet<u64>,
    embedded: bool,
}
fn deletes(m: &Mop, key: &Key) -> bool {
    match m {
        Mop::Delete { key: k } => k == key,
        Mop::DeleteRange { range } => range.contains(key),
        _ => false,
    }
}
fn touches(m: &Mop, key: &Key) -> bool {
    match m {
        Mop::Scan { .. } => m.covers(key),
        Mop::DeleteRange { range } => range.contains(key),
        _ => m.key() == Some(key),
    }
}
fn writes(m: &Mop, key: &Key) -> bool {
    installed(m).is_some_and(|(k, _)| k == key) || deletes(m, key)
}
fn installed(m: &Mop) -> Option<(&Key, &VersionRef)> {
    match m {
        Mop::Write { key, version } => Some((key, version)),
        Mop::Cas { key, version, applied: true, .. } => Some((key, version)),
        _ => None,
    }
}
impl<'a> Index<'a> {
    fn new(entries: &'a [Entry]) -> Index<'a> {
        let mut ops = BTreeMap::new();
        let mut current: BTreeMap<NodeId, Incarnation> = BTreeMap::new();
        for e in entries {
            match &e.event {
                Event::Launch { node, incarnation, .. } => {
                    current.insert(*node, *incarnation);
                }
                Event::Invoke { process, node, .. } => {
                    ops.insert(
                        e.index,
                        Op {
                            invoke: e.index,
                            process: *process,
                            node: *node,
                            incarnation: node.and_then(|n| current.get(&n).copied()),
                            outcome: Outcome::Info,
                            completed: None,
                            mops: Vec::new(),
                        },
                    );
                }
                Event::Complete { invoke, completion, observed } => {
                    if let Some(op) = ops.get_mut(invoke) {
                        op.outcome = completion.outcome;
                        op.completed = Some(e.index);
                        op.mops.clone_from(&observed.mops);
                    }
                }
                Event::Abandon { invoke, recorded, .. } => {
                    if let Some(op) = ops.get_mut(invoke) {
                        op.outcome = Outcome::Info;
                        op.mops.clone_from(recorded);
                    }
                }
                Event::Late { invoke, observed, .. } => {
                    if let Some(op) = ops.get_mut(invoke)
                        && op.completed.is_none()
                    {
                        op.mops.clone_from(&observed.mops);
                    }
                }
                _ => {}
            }
        }
        let mut installs: BTreeMap<Id, Install> = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        for (&o, op) in &ops {
            for (i, m) in op.mops.iter().enumerate() {
                if let Some((_, version)) = installed(m) {
                    let at = Install {
                        op: o,
                        mop: u32::try_from(i).unwrap_or(u32::MAX),
                        version: *version,
                    };
                    if installs.insert(id(version), at).is_some() {
                        ambiguous.insert(id(version));
                    }
                }
            }
        }
        let mut committed: BTreeSet<u64> =
            ops.iter().filter(|(_, o)| o.outcome == Outcome::Ok).map(|(&i, _)| i).collect();
        loop {
            let mut more = Vec::new();
            for (o, op) in &ops {
                if !committed.contains(o) {
                    continue;
                }
                for m in &op.mops {
                    let shown: Vec<&VersionRef> = match m {
                        Mop::Read { version, elements, .. } => {
                            version.iter().chain(elements).collect()
                        }
                        Mop::Scan { rows, .. } => rows.iter().map(|(_, v)| v).collect(),
                        _ => Vec::new(),
                    };
                    for v in shown {
                        if let Some(i) = installs.get(&id(v))
                            && !ambiguous.contains(&id(v))
                            && ops[&i.op].outcome != Outcome::Fail
                            && !committed.contains(&i.op)
                        {
                            more.push(i.op);
                        }
                    }
                }
            }
            if more.is_empty() {
                break;
            }
            committed.extend(more);
        }
        Index { entries, ops, installs, ambiguous, committed, embedded: false }
    }
    fn op(&self, r: OpRef) -> Result<&Op, Rejection> {
        match self.ops.get(&r.0) {
            Some(op) => Ok(op),
            None => reject("operation", format!("no operation is invoked at entry {}", r.0)),
        }
    }
    fn mop(&self, r: OpRef, i: u32) -> Result<&Mop, Rejection> {
        let op = self.op(r)?;
        match op.mops.get(i as usize) {
            Some(m) => Ok(m),
            None => reject("mop", format!("operation {} has no micro-operation {i}", r.0)),
        }
    }
    fn install(&self, v: &VersionRef) -> Option<&Install> {
        if self.ambiguous.contains(&id(v)) {
            return None;
        }
        self.installs.get(&id(v))
    }
    fn installs(&self, r: OpRef, i: u32, key: &Key, v: &VersionRef) -> Result<(), Rejection> {
        match installed(self.mop(r, i)?) {
            Some((k, w)) if k == key && id(w) == id(v) => {}
            _ => {
                return reject(
                    "edge-evidence",
                    format!("operation {} mop {i} does not install {v:?} of {key:?}", r.0),
                );
            }
        }
        if self.ambiguous.contains(&id(v)) {
            return reject("edge-evidence", format!("{v:?} is installed more than once"));
        }
        Ok(())
    }
    fn reads(&self, r: OpRef, i: u32, key: &Key, v: Option<&VersionRef>) -> Result<(), Rejection> {
        match self.mop(r, i)? {
            Mop::Read { key: k, version, .. } if k == key && same(version.as_ref(), v) => Ok(()),
            m @ Mop::Scan { rows, .. }
                if v.is_some()
                    && m.covers(key)
                    && same(rows.iter().find(|(k, _)| k == key).map(|(_, x)| x), v) =>
            {
                Ok(())
            }
            _ => reject(
                "edge-evidence",
                format!("operation {} mop {i} is not a read of {key:?} returning {v:?}", r.0),
            ),
        }
    }
    fn predicate_reads(&self, r: OpRef, i: u32, key: &Key) -> Result<(), Rejection> {
        match self.mop(r, i)? {
            m @ Mop::Scan { rows, .. } if m.covers(key) && !rows.iter().any(|(k, _)| k == key) => {
                Ok(())
            }
            _ => reject(
                "edge-evidence",
                format!("operation {} mop {i} is no scan that found {key:?} absent", r.0),
            ),
        }
    }
    fn lists(&self, r: OpRef, i: u32, key: &Key, v: &VersionRef) -> Result<(), Rejection> {
        match self.mop(r, i)? {
            Mop::Read { key: k, version, elements }
                if k == key
                    && (same(version.as_ref(), Some(v))
                        || elements.iter().any(|e| id(e) == id(v))) =>
            {
                Ok(())
            }
            Mop::Scan { rows, .. } if rows.iter().any(|(k, x)| k == key && id(x) == id(v)) => {
                Ok(())
            }
            _ => reject(
                "edge-evidence",
                format!("operation {} mop {i} is not a read of {key:?} showing {v:?}", r.0),
            ),
        }
    }
    fn deleted_after(
        &self,
        r: OpRef,
        seen: u32,
        delete: u32,
        key: &Key,
        v: &VersionRef,
    ) -> Result<(), Rejection> {
        if !deletes(self.mop(r, delete)?, key) {
            return reject(
                "edge-evidence",
                format!("operation {} mop {delete} does not delete {key:?}", r.0),
            );
        }
        if self.install(v).is_some_and(|i| i.op == r.0) {
            return reject(
                "edge-evidence",
                format!("operation {} deleted its own version {v:?}, which replaced nothing", r.0),
            );
        }
        let mops = &self.op(r)?.mops;
        let last = mops[..delete as usize].iter().rposition(|m| touches(m, key));
        if last != Some(seen as usize) {
            return reject(
                "edge-evidence",
                format!("operation {}'s last mop on {key:?} before the delete is not {seen}", r.0),
            );
        }
        self.reads(r, seen, key, Some(v))
    }
    fn unborn(&self, r: OpRef, mop: u32, key: &Key) -> Result<(), Rejection> {
        let deletes = |m: &Mop| deletes(m, key);
        let op = self.op(r)?;
        if op.mops.iter().take(mop as usize).any(deletes) {
            return reject("order-basis", format!("{} deleted the key before reading it", r.0));
        }
        let after = |o: u64| -> bool {
            let x = &self.ops[&o];
            x.mops.iter().enumerate().filter(|(_, m)| deletes(m)).all(|(i, _)| {
                let Some(seen) = x.mops[..i].iter().rposition(|m| touches(m, key)) else {
                    return false;
                };
                let mut v = match &x.mops[seen] {
                    Mop::Read { key: k, version: Some(v), .. } if k == key => id(v),
                    m @ Mop::Scan { rows, .. } if m.covers(key) => {
                        match rows.iter().find(|(k, _)| k == key) {
                            Some((_, v)) => id(v),
                            None => return false,
                        }
                    }
                    _ => return false,
                };
                for _ in 0..=self.installs.len() {
                    let Some(i) = self.installs.get(&v).filter(|_| !self.ambiguous.contains(&v))
                    else {
                        return false;
                    };
                    if i.op == r.0 {
                        return true;
                    }
                    let Some(p) = i.version.prev else { return false };
                    v = p;
                }
                false
            })
        };
        if let Some((&o, _)) = self.ops.iter().find(|(o, x)| {
            **o != r.0 && x.outcome != Outcome::Fail && x.mops.iter().any(deletes) && !after(**o)
        }) {
            return reject(
                "order-basis",
                format!("{o} deletes the key: which absence {} read is unknown", r.0),
            );
        }
        Ok(())
    }
    fn deletes_after_seeing(
        &self,
        mops: &[Mop],
        key: &Key,
        version: &VersionRef,
        writer: u64,
    ) -> bool {
        let shows = |v: &VersionRef| id(v) == id(version) || self.descends_from(v, writer);
        mops.iter().enumerate().any(|(x, m)| {
            deletes(m, key)
                && mops[..x].iter().any(|r| match r {
                    Mop::Read { key: k, version: Some(v), .. } => k == key && shows(v),
                    Mop::Scan { rows, .. } => rows.iter().any(|(k, v)| k == key && shows(v)),
                    _ => false,
                })
        })
    }
    fn acts_until(&self, o: &Op) -> u64 {
        if o.outcome == Outcome::Ok {
            return o.completed.unwrap_or(u64::MAX);
        }
        if !self.embedded {
            return u64::MAX;
        }
        let (Some(node), Some(inc)) = (o.node, o.incarnation) else { return u64::MAX };
        self.entries
            .iter()
            .skip(usize::try_from(o.invoke).unwrap_or(usize::MAX))
            .find(|e| {
                matches!(
                    & e.event, Event::Exit { node : n, incarnation : i, .. } if * n ==
                    node && * i == inc
                )
            })
            .map_or(u64::MAX, |e| e.index)
    }
    fn prev_of(&self, v: &VersionRef) -> Result<Option<Id>, Rejection> {
        match self.install(v) {
            Some(i) => Ok(i.version.prev),
            None => reject("order-basis", format!("{v:?} is not installed by one operation")),
        }
    }
    fn precedes(
        &self,
        key: &Key,
        before: Option<&VersionRef>,
        after: &VersionRef,
        basis: &OrderBasis,
    ) -> Result<(), Rejection> {
        match (basis, before) {
            (OrderBasis::Root, None) => {
                if self.prev_of(after)?.is_none() {
                    Ok(())
                } else {
                    reject("order-basis", format!("{after:?} has a predecessor: not a root"))
                }
            }
            (OrderBasis::Predecessor, Some(b)) => {
                if self.prev_of(after)? == Some(id(b)) {
                    Ok(())
                } else {
                    reject("order-basis", format!("{after:?}'s predecessor is not {b:?}"))
                }
            }
            (OrderBasis::Chain { via }, Some(b)) => {
                if via.is_empty() {
                    return reject("order-basis", "a chain with nothing between");
                }
                let mut at = *after;
                for step in via {
                    if self.prev_of(&at)? != Some(id(step)) {
                        return reject(
                            "order-basis",
                            format!("{at:?}'s predecessor is not {step:?}"),
                        );
                    }
                    at = *step;
                }
                if self.prev_of(&at)? == Some(id(b)) {
                    Ok(())
                } else {
                    reject("order-basis", format!("the chain does not end at {b:?}"))
                }
            }
            (OrderBasis::Listed { by, mop }, Some(b)) => {
                if self.op(*by)?.outcome != Outcome::Ok {
                    return reject(
                        "order-basis",
                        format!("operation {} did not complete ok", by.0),
                    );
                }
                let Mop::Read { key: k, elements, .. } = self.mop(*by, *mop)? else {
                    return reject("order-basis", format!("mop {mop} of {} is not a read", by.0));
                };
                let at = |v: &VersionRef| elements.iter().position(|e| id(e) == id(v));
                match (k == key, at(b), at(after)) {
                    (true, Some(x), Some(y)) if x < y => Ok(()),
                    _ => reject(
                        "order-basis",
                        format!("the read at {}:{mop} does not list {b:?} before {after:?}", by.0),
                    ),
                }
            }
            (OrderBasis::Unlisted { by, mop }, Some(b)) => {
                if self.op(*by)?.outcome != Outcome::Ok {
                    return reject(
                        "order-basis",
                        format!("operation {} did not complete ok", by.0),
                    );
                }
                self.lists(*by, *mop, key, b)?;
                let Some(i) = self.install(after) else {
                    return reject("order-basis", format!("{after:?} is not installed once"));
                };
                if self.ops[&i.op].outcome != Outcome::Ok {
                    return reject(
                        "order-basis",
                        format!("{after:?}'s writer did not complete ok"),
                    );
                }
                let seen = self.ops.values().flat_map(|o| o.mops.iter()).any(|m| match m {
                    Mop::Read { version, elements, .. } => {
                        version.as_ref().is_some_and(|v| id(v) == id(after))
                            || elements.iter().any(|e| id(e) == id(after))
                    }
                    _ => false,
                });
                if seen {
                    return reject("order-basis", format!("{after:?} is listed by a read"));
                }
                Ok(())
            }
            _ => reject("order-basis", "the basis does not fit the read (absent or not)"),
        }
    }
    fn descends_from(&self, v: &VersionRef, op: u64) -> bool {
        let mut at = Some(id(v));
        let mut steps = 0usize;
        while let Some(i) = at {
            if self.ambiguous.contains(&i) {
                return false;
            }
            let Some(inst) = self.installs.get(&i) else { return false };
            if inst.op == op {
                return true;
            }
            steps += 1;
            if steps > self.installs.len() {
                return false;
            }
            at = inst.version.prev;
        }
        false
    }
    fn has_read_of(&self, by: OpRef, v: &VersionRef) -> Result<bool, Rejection> {
        Ok(self.op(by)?.mops.iter().any(|m| match m {
            Mop::Read { version: Some(w), elements, .. } => {
                id(w) == id(v) || elements.iter().any(|e| id(e) == id(v))
            }
            Mop::Scan { rows, .. } => rows.iter().any(|(_, x)| id(x) == id(v)),
            Mop::Cas { expected: Some(e), applied: true, .. } => id(e) == id(v),
            _ => false,
        }))
    }
    fn returned(&self, from: OpRef, r: &Return, embedded: bool) -> Result<(), Rejection> {
        let op = self.op(from)?;
        match r {
            Return::Completion { index } => {
                if op.completed == Some(*index) && op.outcome == Outcome::Ok {
                    Ok(())
                } else {
                    reject(
                        "return",
                        format!("{} is not operation {}'s ok completion", index, from.0),
                    )
                }
            }
            Return::Observed { index, by, version } => {
                if op.outcome != Outcome::Info {
                    return reject("return", format!("operation {} is not info", from.0));
                }
                let by_op = self.op(*by)?;
                if by_op.completed != Some(*index) {
                    return reject(
                        "return",
                        format!("{index} is not operation {}'s completion", by.0),
                    );
                }
                if !self.has_read_of(*by, version)? || !self.descends_from(version, from.0) {
                    return reject(
                        "return",
                        format!("operation {} did not read an effect of {}", by.0, from.0),
                    );
                }
                Ok(())
            }
            Return::Reap { index, node, incarnation } => {
                if !embedded {
                    return reject("return", "a reap return point in a cluster");
                }
                let exit = self.entries.get(usize::try_from(*index).unwrap_or(usize::MAX));
                let is_exit = exit.is_some_and(|e| {
                    matches!(
                        & e.event, Event::Exit { node : n, incarnation : i, .. } if n
                        == node && i == incarnation
                    )
                });
                if !is_exit || op.node != Some(*node) || op.incarnation != Some(*incarnation) {
                    return reject(
                        "return",
                        format!("no exit of {node:?} {incarnation:?} at {index}"),
                    );
                }
                if op.outcome != Outcome::Info {
                    return reject("return", format!("operation {} is not info", from.0));
                }
                Ok(())
            }
        }
    }
    fn committed_by(&self, o: OpRef, commits: &[ViewCut]) -> Result<bool, Rejection> {
        if self.committed.contains(&o.0) {
            return Ok(true);
        }
        let op = self.op(o)?;
        if op.outcome != Outcome::Info {
            return Ok(false);
        }
        for cut in commits {
            if Self::era(op, cut) < cut.era && cut.present.iter().any(|(p, _)| *p == o) {
                self.present(o, cut, Scope::Certificate)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn era(op: &Op, cut: &ViewCut) -> u32 {
        u32::try_from(cut.windows.iter().filter(|w| w.open < op.invoke).count()).unwrap_or(u32::MAX)
    }
    fn present(&self, r: OpRef, cut: &ViewCut, scope: Scope<'_>) -> Result<(), Rejection> {
        self.present_within(r, cut, cut.era, scope, self.ops.len())
    }
    fn present_within(
        &self,
        r: OpRef,
        cut: &ViewCut,
        view: u32,
        scope: Scope<'_>,
        depth: usize,
    ) -> Result<(), Rejection> {
        if depth == 0 {
            return reject("view", format!("the attestations of {} go round in a loop", r.0));
        }
        let op = self.op(r)?;
        let era = Self::era(op, cut);
        if era > view {
            return reject("view", format!("operation {} is of era {era}, after the view's", r.0));
        }
        if era == view {
            return Ok(());
        }
        if view < cut.era
            && let Scope::Witness { earlier } = scope
            && earlier.get(view as usize).is_some_and(|m| m.contains(&r))
        {
            return Ok(());
        }
        let Some((_, att)) = cut.present.iter().find(|(o, _)| *o == r) else {
            return reject("view", format!("operation {} of era {era} is not attested", r.0));
        };
        self.attests(r, att, era, view, cut, scope, depth)
    }
    #[allow(clippy::too_many_arguments)]
    fn attests(
        &self,
        r: OpRef,
        att: &Attestation,
        from: u32,
        view: u32,
        cut: &ViewCut,
        scope: Scope<'_>,
        depth: usize,
    ) -> Result<(), Rejection> {
        let op = self.op(r)?;
        let era = from;
        let must = &cut.windows[from as usize..view as usize];
        match att {
            Attestation::Observed { by, version } => {
                let last = must.last().map_or(0, |w| w.recovery);
                if self.op(*by)?.invoke < last {
                    return reject("view", format!("operation {} read before the recovery", by.0));
                }
                if !self.has_read_of(*by, version)? || !self.descends_from(version, r.0) {
                    return reject("view", format!("{} did not read an effect of {}", by.0, r.0));
                }
            }
            Attestation::Acknowledged => {
                let ok = op.outcome == Outcome::Ok
                    && op.completed.is_some_and(|c| must.iter().all(|w| c < w.open))
                    && must.iter().all(|w| w.synced);
                if !ok {
                    return reject(
                        "view",
                        format!("operation {} is not acknowledged before synced windows", r.0),
                    );
                }
            }
            Attestation::ReadOnly { of } => {
                if op.mops.iter().any(|m| installed(m).is_some()) {
                    return reject("view", format!("operation {} wrote", r.0));
                }
                for m in &op.mops {
                    if let Mop::Read { version: Some(v), .. } = m {
                        let Some(i) = self.install(v) else {
                            return reject("view", format!("{v:?} has no writer"));
                        };
                        if !of.contains(&OpRef(i.op)) {
                            return reject(
                                "view",
                                format!("{} read from {}, not listed", r.0, i.op),
                            );
                        }
                    }
                }
                for w in of {
                    self.present_within(*w, cut, view, scope, depth - 1)?;
                }
            }
            Attestation::Deleted { by, version } => {
                let last = must.last().map_or(0, |w| w.recovery);
                if self.op(*by)?.invoke < last {
                    return reject("view", format!("operation {} read before the recovery", by.0));
                }
                let Some(i) = self.install(version) else {
                    return reject("view", format!("{version:?} is not installed once"));
                };
                let key = &self.ops[&i.op].mops[i.mop as usize];
                let Some(key) = key.key() else {
                    return reject("view", "an install without a key");
                };
                let absent = self.op(*by)?.mops.iter().any(|m| match m {
                    Mop::Read { key: k, version: None, .. } => k == key,
                    m @ Mop::Scan { rows, .. } => {
                        m.covers(key) && !rows.iter().any(|(k, _)| k == key)
                    }
                    _ => false,
                });
                let deletes_after_reading = self.deletes_after_seeing(&op.mops, key, version, i.op);
                let invoked = self.ops[&i.op].invoke;
                let others = self
                    .ops
                    .iter()
                    .filter(|(o, x)| **o != r.0 && x.outcome != Outcome::Fail)
                    .filter(|(_, x)| x.completed.is_none_or(|c| c >= invoked))
                    .filter(|(o, _)| **o < by.0)
                    .any(|(_, o)| o.mops.iter().any(|m| deletes(m, key)));
                if !absent || !deletes_after_reading || others {
                    return reject(
                        "view",
                        format!("operation {}'s delete is not shown to have survived", r.0),
                    );
                }
                self.present_within(OpRef(i.op), cut, view, scope, depth - 1)?;
            }
            Attestation::DeletedRead { by, version } => {
                let Some(i) = self.install(version) else {
                    return reject("view", format!("{version:?} is not installed once"));
                };
                let Some(key) = self.ops[&i.op].mops[i.mop as usize].key().cloned() else {
                    return reject("view", "an install without a key");
                };
                let reader = self.op(*by)?;
                let absent = reader.mops.iter().any(|m| match m {
                    Mop::Read { key: k, version: None, .. } => *k == key,
                    m @ Mop::Scan { rows, .. } => {
                        m.covers(&key) && !rows.iter().any(|(k, _)| *k == key)
                    }
                    _ => false,
                });
                let writer = &self.ops[&i.op];
                let after_writer = writer.completed.is_some_and(|c| c < reader.invoke);
                let deletes_after_reading =
                    self.deletes_after_seeing(&op.mops, &key, version, i.op);
                let ended = reader.completed.unwrap_or(u64::MAX);
                let others = self
                    .ops
                    .iter()
                    .filter(|(o, x)| **o != r.0 && x.outcome != Outcome::Fail)
                    .filter(|(_, x)| x.completed.is_none_or(|c| c >= writer.invoke))
                    .filter(|(o, _)| **o < ended)
                    .filter(|(_, x)| self.acts_until(x) >= op.invoke)
                    .any(|(_, o)| o.mops.iter().any(|m| deletes(m, &key)));
                if !absent || !after_writer || !deletes_after_reading || others {
                    return reject(
                        "view",
                        format!(
                            "operation {}'s delete is not shown by {}'s absent read",
                            r.0, by.0
                        ),
                    );
                }
                self.present_within(OpRef(i.op), cut, view, scope, depth - 1)?;
                self.present_within(*by, cut, view, scope, depth - 1)?;
            }
            Attestation::ReadBy { by } => {
                let reads_mine = self.op(*by)?.mops.iter().any(|m| match m {
                    Mop::Read { version, elements, .. } => version
                        .iter()
                        .chain(elements)
                        .any(|v| self.install(v).is_some_and(|i| i.op == r.0)),
                    Mop::Scan { rows, .. } => {
                        rows.iter().any(|(_, v)| self.install(v).is_some_and(|i| i.op == r.0))
                    }
                    Mop::Cas { expected: Some(v), applied: true, .. } => {
                        self.install(v).is_some_and(|i| i.op == r.0)
                    }
                    _ => false,
                });
                if !reads_mine {
                    return reject("view", format!("{} read nothing {} installed", by.0, r.0));
                }
                self.present_within(*by, cut, view, scope, depth - 1)?;
            }
            Attestation::Prefix { after } => {
                let later = self.op(*after)?;
                let from = Self::era(later, cut);
                let ok = op.outcome == Outcome::Ok
                    && op.completed.is_some_and(|c| c < later.invoke)
                    && later.mops.iter().any(Mop::is_write)
                    && from >= era
                    && cut.windows[from as usize..view as usize].iter().all(|w| w.prefix);
                if !ok {
                    return reject(
                        "view",
                        format!(
                            "operation {} is not acknowledged before the writer {} began, across \
                             windows that keep a prefix",
                            r.0, after.0
                        ),
                    );
                }
                if from > era {
                    match scope {
                        Scope::Witness { earlier }
                            if earlier.get(from as usize).is_some_and(|m| m.contains(&r)) => {}
                        _ => {
                            return reject(
                                "view",
                                format!(
                                    "operation {} rests on {} of a later era, and is not shown present in its view",
                                    r.0, after.0
                                ),
                            );
                        }
                    }
                }
                self.present_within(*after, cut, view, scope, depth - 1)?;
            }
            Attestation::Then { era: mid, before, after } => {
                if !(from < *mid && *mid < cut.era) {
                    return reject(
                        "view",
                        format!("operation {}'s stages do not split its windows at {mid}", r.0),
                    );
                }
                if view <= *mid {
                    self.attests(r, before, from, view, cut, scope, depth - 1)?;
                } else {
                    self.attests(r, before, from, *mid, cut, scope, depth - 1)?;
                    self.attests(r, after, *mid, view, cut, scope, depth - 1)?;
                }
            }
            Attestation::Chosen => {
                if matches!(scope, Scope::Certificate) {
                    return reject(
                        "view",
                        format!(
                            "operation {}'s survival is a choice, which a certificate cannot make",
                            r.0
                        ),
                    );
                }
            }
        }
        Ok(())
    }
}
#[must_use]
pub fn classify(labels: &[Label]) -> Option<CycleClass> {
    let n = labels.len();
    if !labels.iter().any(|l| {
        matches!(l, Label::Ww | Label::Wr | Label::Rw | Label::Wwp | Label::Wrp | Label::Rwp)
    }) {
        return None;
    }
    let anti: Vec<usize> = (0..n).filter(|&i| labels[i].is_anti()).collect();
    let base = match anti.len() {
        0 if labels.iter().any(|l| matches!(l, Label::Wr | Label::Wrp)) => CycleBase::G1c,
        0 => CycleBase::G0,
        1 => CycleBase::GSingle,
        _ => {
            let adjacent = (0..n).any(|i| labels[i].is_anti() && labels[(i + 1) % n].is_anti());
            if adjacent { CycleBase::G2 } else { CycleBase::GNonadjacent }
        }
    };
    let item = !anti.is_empty() && !labels.contains(&Label::Rwp);
    let order = if labels.contains(&Label::Realtime) {
        OrderKind::Realtime
    } else if labels.contains(&Label::Process) {
        OrderKind::Process
    } else {
        OrderKind::None
    };
    Some(CycleClass { base, item, order })
}
fn edge(
    ix: &Index<'_>,
    from: OpRef,
    to: OpRef,
    label: Label,
    ev: &Evidence,
    embedded: bool,
) -> Result<Option<Key>, Rejection> {
    if from == to {
        return reject("edge", format!("an edge from operation {} to itself", from.0));
    }
    match (label, ev) {
        (Label::Ww, Evidence::Ww { key, before, after, from_mop, to_mop, basis }) => {
            if id(before) == id(after) {
                return reject("edge-evidence", "ww between one version");
            }
            ix.installs(from, *from_mop, key, before)?;
            ix.installs(to, *to_mop, key, after)?;
            ix.precedes(key, Some(before), after, basis)?;
            Ok(Some(key.clone()))
        }
        (Label::Wr, Evidence::Wr { key, version, write_mop, read_mop }) => {
            ix.installs(from, *write_mop, key, version)?;
            ix.reads(to, *read_mop, key, Some(version))?;
            Ok(Some(key.clone()))
        }
        (Label::Rw, Evidence::Rw { key, read, after, read_mop, write_mop, basis }) => {
            if same(read.as_ref(), Some(after)) {
                return reject("edge-evidence", "rw from a read of the version it precedes");
            }
            ix.reads(from, *read_mop, key, read.as_ref())?;
            ix.installs(to, *write_mop, key, after)?;
            ix.precedes(key, read.as_ref(), after, basis)?;
            if read.is_none() {
                ix.unborn(from, *read_mop, key)?;
            }
            Ok(Some(key.clone()))
        }
        (Label::Ww, Evidence::WwDeleted { key, before, from_mop, seen_mop, delete_mop }) => {
            if from == to {
                return reject("edge-evidence", "a delete of the operation's own version");
            }
            ix.installs(from, *from_mop, key, before)?;
            ix.deleted_after(to, *seen_mop, *delete_mop, key, before)?;
            Ok(Some(key.clone()))
        }
        (Label::Rw, Evidence::RwDeleted { key, read, read_mop, seen_mop, delete_mop }) => {
            if from == to {
                return reject("edge-evidence", "rw from an operation to itself");
            }
            ix.reads(from, *read_mop, key, Some(read))?;
            ix.deleted_after(to, *seen_mop, *delete_mop, key, read)?;
            Ok(Some(key.clone()))
        }
        (Label::Rwp, Evidence::Predicate { scan_mop, item }) => {
            let Evidence::Rw { key, read: None, after, read_mop, write_mop, basis } = &**item
            else {
                return reject("edge-evidence", "rwp from anything but a scan's absent key");
            };
            if read_mop != scan_mop {
                return reject("edge-evidence", "the item read is not the scan");
            }
            ix.predicate_reads(from, *scan_mop, key)?;
            ix.installs(to, *write_mop, key, after)?;
            ix.precedes(key, None, after, basis)?;
            ix.unborn(from, *scan_mop, key)?;
            Ok(Some(key.clone()))
        }
        (Label::Wwp | Label::Wrp, Evidence::Predicate { .. }) => reject(
            "unsupported",
            "predicate edges other than a scan's absent key are not drawn, so not validated",
        ),
        (Label::Process, Evidence::Process { process }) => {
            let (a, b) = (ix.op(from)?, ix.op(to)?);
            if a.process != *process || b.process != *process || a.invoke >= b.invoke {
                return reject(
                    "edge-evidence",
                    format!("{} does not precede {} on {process:?}", from.0, to.0),
                );
            }
            Ok(None)
        }
        (Label::Realtime, Evidence::Realtime { returned, invoked }) => {
            if *invoked != to.0 || returned.index() >= *invoked {
                return reject(
                    "edge-evidence",
                    format!("{} did not return before {} was invoked", from.0, to.0),
                );
            }
            ix.returned(from, returned, embedded)?;
            Ok(None)
        }
        _ => reject("edge-evidence", format!("evidence does not fit the label {}", label.name())),
    }
}
fn direct_anomalies(ix: &Index<'_>, key: &Key) -> Vec<DirectKind> {
    let mut out = BTreeSet::new();
    let mut first_reads: BTreeMap<Id, Vec<u64>> = BTreeMap::new();
    for (&o, op) in &ix.ops {
        if !ix.committed.contains(&o) {
            continue;
        }
        let mut implied: Option<Option<Id>> = None;
        let mut first_read: Option<Option<Id>> = None;
        let mut touched = false;
        let mut wrote = false;
        let mut present: Option<bool> = None;
        for m in &op.mops {
            if let Mop::Scan { rows, .. } = m
                && m.covers(key)
            {
                let row = rows.iter().find(|(k, _)| k == key).map(|(_, v)| id(v));
                if !touched {
                    first_read = Some(row);
                }
                present = Some(row.is_some());
                touched = true;
                continue;
            }
            if let Mop::DeleteRange { range } = m
                && range.contains(key)
            {
                wrote |= present != Some(false);
                implied = Some(None);
                present = Some(false);
                touched = true;
                continue;
            }
            if m.key() != Some(key) {
                continue;
            }
            match m {
                Mop::Read { version, .. } => present = Some(version.is_some()),
                Mop::Delete { .. } => present = Some(false),
                m if installed(m).is_some() => present = Some(true),
                _ => {}
            }
            match m {
                Mop::Read { version, elements, .. } => {
                    let got = version.as_ref().map(id);
                    if let Some(e) = implied
                        && e != got
                    {
                        out.insert(DirectKind::Internal);
                    }
                    for e in elements {
                        match ix.install(e) {
                            None if !ix.ambiguous.contains(&id(e)) => {
                                out.insert(DirectKind::Garbage);
                            }
                            Some(i) if i.op != o && ix.ops[&i.op].outcome == Outcome::Fail => {
                                out.insert(DirectKind::G1a);
                            }
                            _ => {}
                        }
                    }
                    if let Some(v) = version {
                        match ix.install(v) {
                            None if !ix.ambiguous.contains(&id(v)) => {
                                out.insert(DirectKind::Garbage);
                            }
                            Some(i) if i.op != o => {
                                let w = &ix.ops[&i.op];
                                if w.outcome == Outcome::Fail {
                                    out.insert(DirectKind::G1a);
                                }
                                let later = w.mops.iter().skip(i.mop as usize + 1).any(|m| {
                                    installed(m).is_some_and(|(k, _)| k == key) || deletes(m, key)
                                });
                                if later {
                                    out.insert(DirectKind::G1b);
                                }
                            }
                            _ => {}
                        }
                    }
                    if !touched {
                        first_read = Some(got);
                    }
                    implied = Some(got);
                }
                Mop::Delete { .. } => {
                    wrote = true;
                    implied = Some(None);
                }
                _ => {
                    if let Some((_, v)) = installed(m) {
                        if let Some(Some(p)) = v.prev.map(Some)
                            && let Some(pi) = ix.installs.get(&p)
                            && pi.op != o
                            && ix.ops[&pi.op].outcome == Outcome::Fail
                        {
                            out.insert(DirectKind::DirtyUpdate);
                        }
                        wrote = true;
                        implied = Some(Some(id(v)));
                    }
                }
            }
            touched = true;
        }
        if wrote && let Some(Some(r)) = first_read {
            first_reads.entry(r).or_default().push(o);
        }
    }
    if first_reads.values().any(|v| v.len() >= 2) {
        out.insert(DirectKind::LostUpdate);
    }
    out.into_iter().collect()
}
fn cycle(ix: &Index<'_>, c: &CycleCertificate, embedded: bool) -> Result<(), Rejection> {
    let n = c.edges.len();
    if n == 0 {
        return reject("cycle", "no edges");
    }
    let mut froms = BTreeSet::new();
    for (i, e) in c.edges.iter().enumerate() {
        if e.to != c.edges[(i + 1) % n].from {
            return reject("cycle", format!("edge {i} does not lead to edge {}", (i + 1) % n));
        }
        if !froms.insert(e.from) {
            return reject("cycle", format!("operation {} starts two edges: not simple", e.from.0));
        }
    }
    let mut keys = BTreeSet::new();
    for (i, e) in c.edges.iter().enumerate() {
        match edge(ix, e.from, e.to, e.label, &e.evidence, embedded) {
            Ok(Some(k)) => {
                keys.insert(k);
            }
            Ok(None) => {}
            Err(r) => {
                return Err(Rejection { rule: r.rule, detail: format!("edge {i}: {}", r.detail) });
            }
        }
    }
    let labels: Vec<Label> = c.edges.iter().map(|e| e.label).collect();
    match classify(&labels) {
        Some(class) if class == c.class => {}
        Some(class) => {
            return reject("class", format!("the edges make {class}, not {}", c.class));
        }
        None => return reject("class", "a cycle with no dependency edge is no violation"),
    }
    let keys: Vec<Key> = keys.into_iter().collect();
    if keys != c.keys {
        return reject("keys", format!("the cycle's keys are {keys:?}, not {:?}", c.keys));
    }
    for k in &keys {
        if !c.dirty_keys.contains(k) && !direct_anomalies(ix, k).is_empty() {
            return reject("clean", format!("{k:?} carries a direct anomaly not declared"));
        }
    }
    for e in &c.edges {
        ix.present(e.from, &c.view, Scope::Certificate)?;
    }
    Ok(())
}
fn direct(ix: &Index<'_>, d: &DirectCertificate) -> Result<(), Rejection> {
    let op = ix.op(d.op)?;
    if !ix.committed_by(d.op, &d.commits)? {
        return reject("direct", format!("operation {} is not known to have committed", d.op.0));
    }
    let other = || -> Result<(OpRef, u32), Rejection> {
        match (d.other, d.other_mop) {
            (Some(o), Some(m)) => Ok((o, m)),
            _ => reject("direct", "the other operation is missing"),
        }
    };
    let v = d.version.as_ref();
    match d.kind {
        DirectKind::G1a => {
            let Some(v) = v else { return reject("direct", "no version") };
            ix.lists(d.op, d.mop, &d.key, v)?;
            let (o, m) = other()?;
            ix.installs(o, m, &d.key, v)?;
            if ix.op(o)?.outcome != Outcome::Fail {
                return reject("direct", "the writer did not fail");
            }
        }
        DirectKind::G1b => {
            let Some(v) = v else { return reject("direct", "no version") };
            ix.reads(d.op, d.mop, &d.key, Some(v))?;
            let (o, m) = other()?;
            if o == d.op {
                return reject("direct", "an intermediate read of one's own write");
            }
            ix.installs(o, m, &d.key, v)?;
            let later = ix.op(o)?.mops.iter().skip(m as usize + 1).any(|x| {
                installed(x).is_some_and(|(k, w)| k == &d.key && id(w) != id(v))
                    || deletes(x, &d.key)
            });
            if !later {
                return reject("direct", "the writer did not overwrite or delete it");
            }
        }
        DirectKind::Internal => {
            let Mop::Read { key, version, .. } = ix.mop(d.op, d.mop)? else {
                return reject("direct", "not a read");
            };
            if key != &d.key || !same(version.as_ref(), d.got.as_ref()) {
                return reject("direct", "the read did not return `got`");
            }
            let mut implied: Option<Option<Id>> = None;
            for m in op.mops.iter().take(d.mop as usize) {
                if let Mop::DeleteRange { range } = m
                    && range.contains(&d.key)
                {
                    implied = Some(None);
                    continue;
                }
                if m.key() != Some(&d.key) {
                    continue;
                }
                match m {
                    Mop::Read { version, .. } => implied = Some(version.as_ref().map(id)),
                    Mop::Delete { .. } => implied = Some(None),
                    _ => {
                        if let Some((_, w)) = installed(m) {
                            implied = Some(Some(id(w)));
                        }
                    }
                }
            }
            let Some(e) = implied else {
                return reject("direct", "nothing earlier implies a value");
            };
            if e != d.expected.as_ref().map(id) || e == d.got.as_ref().map(id) {
                return reject(
                    "direct",
                    "the earlier mops do not imply `expected`, or it equals `got`",
                );
            }
        }
        DirectKind::Garbage => {
            let Some(v) = v else { return reject("direct", "no version") };
            ix.lists(d.op, d.mop, &d.key, v)?;
            if ix.installs.contains_key(&id(v)) {
                return reject("direct", "the version is installed");
            }
        }
        DirectKind::LostUpdate => {
            let Some(v) = v else { return reject("direct", "no version") };
            let (o, om) = other()?;
            if o == d.op || !ix.committed_by(o, &d.commits)? {
                return reject("direct", "the other is not a different committed operation");
            }
            for (who, at) in [(d.op, d.mop), (o, om)] {
                ix.reads(who, at, &d.key, Some(v))?;
                let mops = &ix.op(who)?.mops;
                let first = mops.iter().position(|m| touches(m, &d.key));
                if first != Some(at as usize) {
                    return reject(
                        "direct",
                        format!("{}'s first mop on the key is not the read", who.0),
                    );
                }
                if !mops.iter().skip(at as usize + 1).any(|m| writes(m, &d.key)) {
                    return reject("direct", format!("{} did not then write the key", who.0));
                }
            }
        }
        DirectKind::DirtyUpdate => {
            let Some(v) = v else { return reject("direct", "no version") };
            ix.installs(d.op, d.mop, &d.key, v)?;
            let (o, m) = other()?;
            let Some((k, w)) = installed(ix.mop(o, m)?) else {
                return reject("direct", "the other mop installs nothing");
            };
            if k != &d.key || v.prev != Some(id(w)) || ix.op(o)?.outcome != Outcome::Fail {
                return reject("direct", "the predecessor is not a failed operation's version");
            }
        }
    }
    Ok(())
}
pub fn certificate(entries: &[Entry], c: &Certificate) -> Result<(), Rejection> {
    if c.format != FORMAT {
        return reject("format", format!("format {}, not {FORMAT}", c.format));
    }
    let mut ix = Index::new(entries);
    ix.embedded = c.embedded;
    match &c.finding {
        Finding::Cycle(cy) => cycle(&ix, cy, c.embedded),
        Finding::Direct(d) => direct(&ix, d),
    }
}
type State = BTreeMap<Key, VersionRef>;
fn replay_op(
    ix: &Index<'_>,
    r: OpRef,
    snapshot: &State,
    scans: bool,
    check_reads: bool,
) -> Result<Vec<(Key, Option<VersionRef>)>, Rejection> {
    let op = ix.op(r)?;
    let mut own: BTreeMap<Key, Option<VersionRef>> = BTreeMap::new();
    let mut writes = Vec::new();
    let view = |own: &BTreeMap<Key, Option<VersionRef>>, k: &Key| -> Option<VersionRef> {
        match own.get(k) {
            Some(v) => *v,
            None => snapshot.get(k).copied(),
        }
    };
    for (i, m) in op.mops.iter().enumerate() {
        match m {
            Mop::Read { key, version, .. } => {
                let now = view(&own, key);
                if check_reads && !same(now.as_ref(), version.as_ref()) {
                    return reject(
                        "replay-read",
                        format!(
                            "operation {} mop {i} read {version:?} of {key:?}; the replay has {now:?}",
                            r.0
                        ),
                    );
                }
            }
            Mop::Write { key, version } => {
                own.insert(key.clone(), Some(*version));
                writes.push((key.clone(), Some(*version)));
            }
            Mop::Delete { key } => {
                own.insert(key.clone(), None);
                writes.push((key.clone(), None));
            }
            Mop::Cas { key, expected, version, applied } => {
                let now = view(&own, key);
                let matches = same(now.as_ref(), expected.as_ref());
                if check_reads && *applied != matches {
                    return reject(
                        "replay-cas",
                        format!("operation {} mop {i}: cas on {now:?}", r.0),
                    );
                }
                if *applied {
                    own.insert(key.clone(), Some(*version));
                    writes.push((key.clone(), Some(*version)));
                }
            }
            Mop::DeleteRange { range } => {
                let mut keys: BTreeSet<Key> =
                    snapshot.keys().filter(|k| range.contains(k)).cloned().collect();
                keys.extend(own.keys().filter(|k| range.contains(k)).cloned());
                for k in keys {
                    own.insert(k.clone(), None);
                    writes.push((k, None));
                }
            }
            Mop::Scan { range, limit, reverse, rows } => {
                if !scans || !check_reads {
                    continue;
                }
                let mut all: BTreeMap<Key, VersionRef> = snapshot
                    .iter()
                    .filter(|(k, _)| range.contains(k))
                    .map(|(k, v)| (k.clone(), *v))
                    .collect();
                for (k, v) in &own {
                    if range.contains(k) {
                        match v {
                            Some(v) => {
                                all.insert(k.clone(), *v);
                            }
                            None => {
                                all.remove(k);
                            }
                        }
                    }
                }
                let mut want: Vec<(Key, Id)> = all.into_iter().map(|(k, v)| (k, id(&v))).collect();
                if *reverse {
                    want.reverse();
                }
                if let Some(l) = limit {
                    want.truncate(*l as usize);
                }
                let got: Vec<(Key, Id)> = rows.iter().map(|(k, v)| (k.clone(), id(v))).collect();
                if got != want {
                    return reject(
                        "replay-scan",
                        format!("operation {} mop {i}: the scan's rows differ", r.0),
                    );
                }
            }
            Mop::Stamp { .. } | Mop::Count { .. } => {}
        }
    }
    Ok(writes)
}
fn apply(state: &mut State, writes: &[(Key, Option<VersionRef>)]) {
    for (k, v) in writes {
        match v {
            Some(v) => {
                state.insert(k.clone(), *v);
            }
            None => {
                state.remove(k);
            }
        }
    }
}
fn view_witness(
    ix: &Index<'_>,
    w: &ViewWitness,
    scans: bool,
    embedded: bool,
    earlier: &[BTreeSet<OpRef>],
) -> Result<BTreeSet<OpRef>, Rejection> {
    let cut = &w.view;
    let mut want: BTreeSet<OpRef> = BTreeSet::new();
    let choice: BTreeMap<OpRef, &InfoChoice> = w.info.iter().map(|(o, c)| (*o, c)).collect();
    for (&o, op) in &ix.ops {
        let r = OpRef(o);
        if Index::era(op, cut) > cut.era {
            continue;
        }
        let attested = Index::era(op, cut) == cut.era || cut.present.iter().any(|(p, _)| *p == r);
        if !attested {
            continue;
        }
        match op.outcome {
            Outcome::Ok => {
                want.insert(r);
            }
            Outcome::Info => {
                if matches!(choice.get(&r), Some(InfoChoice::Committed { .. })) {
                    want.insert(r);
                }
            }
            Outcome::Fail => {}
        }
    }
    for (r, c) in &w.info {
        if ix.op(*r)?.outcome != Outcome::Info {
            return reject("witness-info", format!("operation {} is not info", r.0));
        }
        if let InfoChoice::Committed { returned: Some(ret) } = c {
            ix.returned(*r, ret, embedded)?;
        }
    }
    for (r, _) in &cut.present {
        ix.present(*r, cut, Scope::Witness { earlier })?;
    }
    let order: Vec<OpRef> = match &w.schedule {
        Schedule::Serial { order } | Schedule::Dependency { order, .. } => order.clone(),
        Schedule::Snapshot { steps } => steps
            .iter()
            .filter_map(|s| if let SnapStep::Commit(o) = s { Some(*o) } else { None })
            .collect(),
    };
    let have: BTreeSet<OpRef> = order.iter().copied().collect();
    if have.len() != order.len() {
        return reject("witness-members", "an operation is scheduled twice");
    }
    if have != want {
        let extra: Vec<_> = have.difference(&want).map(|o| o.0).collect();
        let missing: Vec<_> = want.difference(&have).map(|o| o.0).collect();
        return reject(
            "witness-members",
            format!("scheduled but not members {extra:?}; members not scheduled {missing:?}"),
        );
    }
    let ret = |r: OpRef| -> Option<u64> {
        let op = ix.ops.get(&r.0)?;
        if op.outcome == Outcome::Ok {
            return op.completed;
        }
        match choice.get(&r) {
            Some(InfoChoice::Committed { returned: Some(ret) }) => Some(ret.index()),
            _ => None,
        }
    };
    let (begin_at, commit_at): (BTreeMap<OpRef, usize>, BTreeMap<OpRef, usize>) = match &w.schedule
    {
        Schedule::Snapshot { steps } => {
            let mut b = BTreeMap::new();
            let mut c = BTreeMap::new();
            for (i, s) in steps.iter().enumerate() {
                match s {
                    SnapStep::Begin(o) => {
                        if b.insert(*o, i).is_some() {
                            return reject("witness-schedule", format!("{} begins twice", o.0));
                        }
                    }
                    SnapStep::Commit(o) => {
                        if !b.contains_key(o) || c.insert(*o, i).is_some() {
                            return reject(
                                "witness-schedule",
                                format!("{} commits before beginning, or twice", o.0),
                            );
                        }
                    }
                }
            }
            if b.len() != c.len() {
                return reject("witness-schedule", "a member begins and never commits");
            }
            (b, c)
        }
        _ => {
            let pos: BTreeMap<OpRef, usize> =
                order.iter().enumerate().map(|(i, o)| (*o, i)).collect();
            (pos.clone(), pos)
        }
    };
    if let Some((a, b)) = misordered(ix, &order, w.require, &ret, &begin_at, &commit_at)? {
        return reject("witness-order", format!("{} must come before {}", a.0, b.0));
    }
    match &w.schedule {
        Schedule::Serial { order } => {
            let mut state = State::new();
            for r in order {
                let writes = replay_op(ix, *r, &state, scans, true)?;
                apply(&mut state, &writes);
            }
        }
        Schedule::Snapshot { steps } => {
            let mut state = State::new();
            let mut snaps: BTreeMap<OpRef, State> = BTreeMap::new();
            let mut installed_at: Vec<(usize, BTreeSet<Key>)> = Vec::new();
            for (i, s) in steps.iter().enumerate() {
                match s {
                    SnapStep::Begin(o) => {
                        snaps.insert(*o, state.clone());
                    }
                    SnapStep::Commit(o) => {
                        let snap = snaps.remove(o).unwrap_or_default();
                        let writes = replay_op(ix, *o, &snap, scans, true)?;
                        let keys: BTreeSet<Key> = writes.iter().map(|(k, _)| k.clone()).collect();
                        let began = begin_at[o];
                        if installed_at
                            .iter()
                            .any(|(at, ks)| *at > began && ks.intersection(&keys).next().is_some())
                        {
                            return reject(
                                "witness-fcw",
                                format!("{} commits over a concurrent writer", o.0),
                            );
                        }
                        apply(&mut state, &writes);
                        installed_at.push((i, keys));
                    }
                }
            }
        }
        Schedule::Dependency { order, reads_from_earlier } => {
            let pos: BTreeMap<OpRef, usize> =
                order.iter().enumerate().map(|(i, o)| (*o, i)).collect();
            for (i, r) in order.iter().enumerate() {
                let op = ix.op(*r)?;
                for m in &op.mops {
                    if let Some((_, v)) = installed(m)
                        && let Some(p) = v.prev
                        && let Some(pi) = ix.installs.get(&p)
                        && pi.op != r.0
                        && let Some(&pp) = pos.get(&OpRef(pi.op))
                        && pp > i
                    {
                        return reject(
                            "witness-order",
                            format!("{} writes over a later member's version", r.0),
                        );
                    }
                }
                if *reads_from_earlier {
                    for m in &op.mops {
                        if let Mop::Read { version: Some(v), .. }
                        | Mop::Cas { expected: Some(v), applied: true, .. } = m
                        {
                            let Some(inst) = ix.install(v) else {
                                return reject(
                                    "witness-read",
                                    format!("{} read an uninstalled version", r.0),
                                );
                            };
                            if inst.op != r.0 && pos.get(&OpRef(inst.op)).is_none_or(|&p| p >= i) {
                                return reject(
                                    "witness-read",
                                    format!("{} read from a later or absent member", r.0),
                                );
                            }
                        }
                    }
                }
                replay_op(ix, *r, &State::new(), false, false)?;
            }
        }
    }
    Ok(have)
}
fn misordered(
    ix: &Index<'_>,
    order: &[OpRef],
    require: OrderRequirements,
    ret: &dyn Fn(OpRef) -> Option<u64>,
    begin_at: &BTreeMap<OpRef, usize>,
    commit_at: &BTreeMap<OpRef, usize>,
) -> Result<Option<(OpRef, OpRef)>, Rejection> {
    let mut found: Option<(usize, OpRef, OpRef)> = None;
    let mut note = |a: OpRef, b: OpRef| {
        let key = (begin_at[&b], a, b);
        if found.is_none_or(|f| key < f) {
            found = Some(key);
        }
    };
    if require.process {
        let mut by_process: BTreeMap<ProcessId, Vec<(u64, OpRef)>> = BTreeMap::new();
        for &r in order {
            let op = ix.op(r)?;
            by_process.entry(op.process).or_default().push((op.invoke, r));
        }
        for ops in by_process.values_mut() {
            ops.sort_unstable();
            for w in ops.windows(2) {
                let (a, b) = (w[0].1, w[1].1);
                if commit_at[&a] >= begin_at[&b] {
                    note(a, b);
                }
            }
        }
    }
    if require.realtime {
        let mut returned: Vec<(u64, OpRef)> =
            order.iter().filter_map(|&r| ret(r).map(|t| (t, r))).collect();
        returned.sort_unstable();
        let mut invoked: Vec<(u64, OpRef)> =
            order.iter().map(|&r| ix.op(r).map(|op| (op.invoke, r))).collect::<Result<_, _>>()?;
        invoked.sort_unstable();
        let mut next = 0;
        let mut latest: Option<(usize, OpRef)> = None;
        for (invoke, b) in invoked {
            while next < returned.len() && returned[next].0 < invoke {
                let a = returned[next].1;
                if latest.is_none_or(|(c, _)| commit_at[&a] > c) {
                    latest = Some((commit_at[&a], a));
                }
                next += 1;
            }
            if let Some((c, a)) = latest
                && a != b
                && c >= begin_at[&b]
            {
                note(a, b);
            }
        }
    }
    Ok(found.map(|(_, a, b)| (a, b)))
}
fn cuts(
    entries: &[Entry],
    w: &ConformanceWitness,
    contract: &Contract,
) -> Result<Vec<windows::Derived>, Rejection> {
    let derived = windows::derive(entries, contract, w.embedded);
    if let [only] = w.views.as_slice()
        && only.view.windows.is_empty()
    {
        return Ok(Vec::new());
    }
    if w.views.len() != derived.len() + 1 {
        return reject(
            "witness-windows",
            format!(
                "{} views, and the history's fault events give {} loss windows",
                w.views.len(),
                derived.len()
            ),
        );
    }
    for v in &w.views {
        let given = &v.view.windows;
        let agree = given.len() == derived.len()
            && given.iter().zip(&derived).all(|(g, d)| {
                g.open == d.open
                    && g.recovery == d.recovery
                    && g.synced == d.synced
                    && g.prefix == d.prefix
            });
        if !agree {
            return reject(
                "witness-windows",
                format!(
                    "view {} cuts at {:?}, and the history's fault events and the contract give {:?}",
                    v.view.era,
                    given
                        .iter()
                        .map(|g| (g.open, g.recovery, g.synced, g.prefix))
                        .collect::<Vec<_>>(),
                    derived
                        .iter()
                        .map(|d| (d.open, d.recovery, d.synced, d.prefix))
                        .collect::<Vec<_>>()
                ),
            );
        }
    }
    Ok(derived)
}
pub fn witness(
    entries: &[Entry],
    w: &ConformanceWitness,
    contract: &Contract,
) -> Result<(), Rejection> {
    if w.format != FORMAT {
        return reject("format", format!("format {}, not {FORMAT}", w.format));
    }
    let derived = cuts(entries, w, contract)?;
    let mut ix = Index::new(entries);
    ix.embedded = w.embedded;
    let mut views: Vec<BTreeSet<OpRef>> = Vec::with_capacity(w.views.len());
    for (i, v) in w.views.iter().enumerate() {
        if v.view.era as usize != i {
            return reject("witness-views", format!("view {i} is of era {}", v.view.era));
        }
        let members = view_witness(&ix, v, w.scope.scans, w.embedded, &views)?;
        if let Some(before) = views.last() {
            kept(&ix, &v.view, &derived[i - 1], before, &members)?;
        }
        views.push(members);
    }
    Ok(())
}
fn kept(
    ix: &Index<'_>,
    after: &ViewCut,
    window: &windows::Derived,
    before: &BTreeSet<OpRef>,
    members: &BTreeSet<OpRef>,
) -> Result<(), Rejection> {
    if window.emptied {
        return Ok(());
    }
    let ok_by = |r: &OpRef, by: u64| {
        ix.ops
            .get(&r.0)
            .is_some_and(|o| o.outcome == Outcome::Ok && o.completed.is_some_and(|c| c < by))
    };
    if window.synced
        && let Some(r) = before.iter().find(|r| ok_by(r, window.open) && !members.contains(r))
    {
        return reject(
            "witness-synced",
            format!(
                "operation {} was acknowledged before the synced window opened at {}, and view {} \
                 leaves it out",
                r.0, window.open, after.era
            ),
        );
    }
    if window.prefix {
        let writes = |r: &OpRef| ix.ops.get(&r.0).is_some_and(|o| o.mops.iter().any(Mop::is_write));
        let latest = members
            .iter()
            .filter(|r| writes(r))
            .filter_map(|r| ix.ops.get(&r.0))
            .filter(|o| Index::era(o, after) < after.era)
            .map(|o| o.invoke)
            .max();
        if let Some(latest) = latest
            && let Some(r) =
                before.iter().find(|r| writes(r) && ok_by(r, latest) && !members.contains(r))
        {
            return reject(
                "witness-prefix",
                format!(
                    "operation {} was acknowledged before a writer that survived the window opened \
                     at {} was invoked, and view {} leaves it out: the survivors are no prefix",
                    r.0, window.open, after.era
                ),
            );
        }
    }
    Ok(())
}
pub mod linear;
pub mod windows;
