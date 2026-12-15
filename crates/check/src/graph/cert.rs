use super::search::Witness;
use super::survival::LossWindow;
use super::txn::TxnIx;
use super::view::ViewGraph;
use history::certificate::{
    Attestation, Certificate, CycleCertificate, CycleEdge, Evidence, FORMAT, Finding, Label, OpRef,
    OrderBasis, Return, ViewCut,
};
use history::{Key, Outcome, VersionRef};
use std::collections::{BTreeMap, BTreeSet};
use types::ProcessId;
#[derive(Debug, Clone, Copy)]
pub struct CertContext<'a> {
    pub view: &'a ViewGraph<'a>,
    pub windows: &'a [LossWindow],
    pub attest: &'a BTreeMap<TxnIx, Attestation>,
    pub embedded: bool,
    pub dirty_keys: &'a BTreeSet<Key>,
    pub chosen: bool,
}
fn placeholder() -> Evidence {
    Evidence::Process { process: ProcessId(u64::MAX) }
}
enum Rest {
    Op(OpRef),
    Writer(types::TxnId),
}
fn rests_on(a: &Attestation) -> Vec<Rest> {
    match a {
        Attestation::Observed { .. } | Attestation::Acknowledged | Attestation::Chosen => vec![],
        Attestation::Deleted { version, .. } => vec![Rest::Writer(version.writer)],
        Attestation::DeletedRead { by, version } => {
            vec![Rest::Writer(version.writer), Rest::Op(*by)]
        }
        Attestation::ReadBy { by } => vec![Rest::Op(*by)],
        Attestation::ReadOnly { of } => of.iter().map(|o| Rest::Op(*o)).collect(),
        Attestation::Prefix { after } => vec![Rest::Op(*after)],
        Attestation::Then { before, after, .. } => {
            let mut out = rests_on(before);
            out.extend(rests_on(after));
            out
        }
    }
}
#[must_use]
pub fn view_cut(ctx: &CertContext<'_>, ops: &[TxnIx]) -> ViewCut {
    let era = ctx.view.era;
    let windows: Vec<history::certificate::Window> = ctx.windows.iter().map(|w| w.window).collect();
    let txns = ctx.view.txns();
    let mut present = Vec::new();
    let mut sources: Option<BTreeMap<u32, Vec<u32>>> = None;
    let mut work: Vec<TxnIx> = ops.iter().rev().copied().collect();
    let mut seen: BTreeSet<TxnIx> = BTreeSet::new();
    while let Some(t) = work.pop() {
        if !seen.insert(t) {
            continue;
        }
        let tx = txns.get(t);
        if tx.era >= era {
            continue;
        }
        let crossed = windows.get(tx.era as usize..era as usize).unwrap_or_default();
        let why = if let Some(a) = ctx.attest.get(&t) {
            Some(a.clone())
        } else if let Some(first) = crossed.first()
            && tx.outcome == Outcome::Ok
            && crossed.iter().all(|w| w.synced)
            && tx.complete.is_some_and(|c| c < first.open)
        {
            Some(Attestation::Acknowledged)
        } else if ctx.chosen && tx.unknown_in.is_some_and(|k| k < era) {
            Some(Attestation::Chosen)
        } else if tx.read_only && tx.outcome == Outcome::Ok {
            let src = sources.get_or_insert_with(|| {
                let mut m: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
                for e in ctx.view.data_slice() {
                    if matches!(e.label, Label::Wr | Label::Wrp) {
                        m.entry(e.to.0).or_default().push(e.from.0);
                    }
                }
                m
            });
            let mut of: Vec<OpRef> = src
                .get(&t.0)
                .map(|v| v.iter().map(|&x| txns.get(TxnIx(x)).op).collect())
                .unwrap_or_default();
            of.sort_unstable();
            of.dedup();
            Some(Attestation::ReadOnly { of })
        } else {
            None
        };
        if let Some(why) = why {
            for r in rests_on(&why) {
                let u = match r {
                    Rest::Op(o) => txns.by_op(o),
                    Rest::Writer(w) => txns.by_writer(w),
                };
                work.extend(u.filter(|u| ctx.view.in_view[u.ix()] && !seen.contains(u)));
            }
            present.push((tx.op, why));
        }
    }
    present.sort_by_key(|(op, _)| *op);
    ViewCut { era, windows, present }
}
fn keys_of(edges: &[CycleEdge]) -> Vec<Key> {
    let mut keys: Vec<Key> = edges
        .iter()
        .filter_map(|e| match &e.evidence {
            Evidence::Ww { key, .. }
            | Evidence::Wr { key, .. }
            | Evidence::Rw { key, .. }
            | Evidence::WwDeleted { key, .. }
            | Evidence::RwDeleted { key, .. } => Some(key.clone()),
            Evidence::Predicate { item, .. } => match &**item {
                Evidence::Ww { key, .. } | Evidence::Wr { key, .. } | Evidence::Rw { key, .. } => {
                    Some(key.clone())
                }
                _ => None,
            },
            _ => None,
        })
        .collect();
    keys.sort();
    keys.dedup();
    keys
}
#[must_use]
pub fn cycle_certificate(ctx: &CertContext<'_>, w: &Witness) -> Certificate {
    let txns = ctx.view.txns();
    let edges: Vec<CycleEdge> = w
        .steps
        .iter()
        .map(|s| CycleEdge {
            from: txns.get(TxnIx(s.from)).op,
            to: txns.get(TxnIx(s.to)).op,
            label: s.label,
            evidence: ctx.view.evidence(s.from, s.to, s.label).unwrap_or_else(placeholder),
        })
        .collect();
    let keys = keys_of(&edges);
    let dirty_keys: Vec<Key> =
        keys.iter().filter(|k| ctx.dirty_keys.contains(*k)).cloned().collect();
    let on_cycle: Vec<TxnIx> = w.steps.iter().map(|s| TxnIx(s.from)).collect();
    Certificate {
        format: FORMAT,
        embedded: ctx.embedded,
        finding: Finding::Cycle(CycleCertificate {
            view: view_cut(ctx, &on_cycle),
            class: w.class,
            edges,
            keys,
            dirty_keys,
        }),
    }
}
fn key_text(k: &Key) -> String {
    String::from_utf8_lossy(&k.0).escape_default().to_string()
}
fn version_text(v: &VersionRef) -> String {
    format!("{}.{}", v.writer, v.seq)
}
fn basis_text(b: &OrderBasis) -> &'static str {
    match b {
        OrderBasis::Predecessor => "its writer replaced it",
        OrderBasis::Chain { .. } => "a chain of writers replaced it",
        OrderBasis::Root => "it is a first version",
        OrderBasis::Listed { .. } => "a list read shows it earlier",
        OrderBasis::Unlisted { .. } => "no list holds the later one",
    }
}
fn return_text(r: &Return) -> String {
    match r {
        Return::Completion { index } => format!("completed at index {index}"),
        Return::Observed { index, by, .. } => {
            format!(
                "took effect by index {index}, when an operation (index {}) read its effect",
                by.0
            )
        }
        Return::Reap { index, .. } => {
            format!("could take effect no later than the reap of its process at index {index}")
        }
    }
}
fn sentence(e: &CycleEdge, a: &str, b: &str) -> String {
    match (&e.label, &e.evidence) {
        (_, Evidence::Ww { key, before, after, basis, .. }) => {
            format!(
                "{a} installed version {} of {} before {b} installed version {} ({})",
                version_text(before),
                key_text(key),
                version_text(after),
                basis_text(basis)
            )
        }
        (_, Evidence::Wr { key, version, .. }) => {
            format!(
                "{b} read {} = version {}, which {a} installed",
                key_text(key),
                version_text(version)
            )
        }
        (_, Evidence::Rw { key, read, after, basis, .. }) => {
            let seen = read
                .as_ref()
                .map_or_else(|| "absent".to_string(), |v| format!("version {}", version_text(v)));
            format!(
                "{a} read {} as {seen}, and {b} later installed version {} ({})",
                key_text(key),
                version_text(after),
                basis_text(basis)
            )
        }
        (_, Evidence::WwDeleted { key, before, .. }) => {
            format!(
                "{a} installed version {} of {}, which {b} read and then deleted",
                version_text(before),
                key_text(key)
            )
        }
        (_, Evidence::RwDeleted { key, read, .. }) => {
            format!(
                "{a} read {} as version {}, and {b} later deleted it, having read that version too",
                key_text(key),
                version_text(read)
            )
        }
        (_, Evidence::Predicate { item, .. }) => {
            let inner =
                CycleEdge { from: e.from, to: e.to, label: e.label, evidence: (**item).clone() };
            format!("{} (through a predicate read)", sentence(&inner, a, b))
        }
        (_, Evidence::Process { process }) => {
            format!("process {process} executed {a} before {b}")
        }
        (_, Evidence::Realtime { returned, invoked }) => {
            format!("{a} {}, before {b} was invoked at index {invoked}", return_text(returned))
        }
    }
}
#[must_use]
pub fn explain(c: &CycleCertificate) -> String {
    use core::fmt::Write;
    let mut names: BTreeMap<OpRef, String> = BTreeMap::new();
    for e in &c.edges {
        let n = names.len() + 1;
        names.entry(e.from).or_insert_with(|| format!("T{n}"));
    }
    let mut out = format!("{} cycle. Let:\n", c.class);
    let mut by_name: Vec<(&String, &OpRef)> = names.iter().map(|(o, n)| (n, o)).collect();
    by_name.sort_by_key(|(n, _)| n[1..].parse::<usize>().unwrap_or(0));
    for (n, o) in by_name {
        let _ = writeln!(out, "  {n} = the operation invoked at index {}", o.0);
    }
    out.push_str("\nThen:\n");
    let last = c.edges.len().saturating_sub(1);
    for (i, e) in c.edges.iter().enumerate() {
        let (a, b) = (&names[&e.from], &names[&e.to]);
        let lead = if i == last && i > 0 { "However, " } else { "" };
        let end = if i == last { ": a contradiction!" } else { "." };
        let _ = writeln!(out, "  - {lead}{a} < {b}, because {}{end}", sentence(e, a, b));
    }
    out
}
