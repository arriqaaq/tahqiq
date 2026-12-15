use super::facts::{Install, vid};
use super::{Analysis, Class, Facts, KeyTree, Mopped, Read, Vid, show};
use crate::lattice::Direct;
use history::certificate::{DirectCertificate, DirectKind, Evidence, Label, OrderBasis};
use history::{Key, Mop, Outcome};
pub fn add(f: &Facts<'_>, key: &Key, rs: &[Read<'_>], tree: &KeyTree, a: &mut Analysis) {
    if let Some(why) = &tree.incompatible {
        let at = rs
            .iter()
            .find(|r| r.list.is_some())
            .map_or(history::certificate::OpRef(0), |r| f.op(r.t));
        a.report(
            Class::Direct(Direct::IncompatibleOrder),
            key,
            at,
            format!("{}: {why}", show(key)),
            None,
        );
    }
    let reads: Vec<&Read<'_>> = rs
        .iter()
        .chain(f.info_reads.get(key).into_iter().flatten().filter(|r| f.committed.contains(&r.t)))
        .collect();
    for r in &reads {
        let Some(v) = r.version else { continue };
        let Some(i) = f.installer(vid(v)) else { continue };
        let ev = Evidence::Wr { key: key.clone(), version: *v, write_mop: i.mop, read_mop: r.mop };
        a.edges.push(i.t, r.t, Label::Wr, Some(ev));
    }
    if tree.incompatible.is_some() {
        return;
    }
    for (&c, &p) in &tree.parent {
        let Some(p) = p else { continue };
        a.order.insert(c, p);
        let (Some(ip), Some(ic)) = (f.installer(p), f.installer(c)) else { continue };
        dirty_update(f, key, &ip, &ic, p, a);
        let Some(basis) = basis(f, key, tree, Some(p), &ic, None) else { continue };
        let ev = Evidence::Ww {
            key: key.clone(),
            before: *ip.version,
            after: *ic.version,
            from_mop: ip.mop,
            to_mop: ic.mop,
            basis,
        };
        a.edges.push(ip.t, ic.t, Label::Ww, Some(ev));
    }
    let children = tree.children();
    for r in &reads {
        let p = r.version.map(vid);
        if p.is_some_and(|p| !tree.parent.contains_key(&p)) {
            continue;
        }
        for &c in children.get(&p).into_iter().flatten() {
            let Some(ic) = f.installer(c) else { continue };
            let Some(basis) = basis(f, key, tree, p, &ic, Some((r.t, r.mop))) else { continue };
            let ev = Evidence::Rw {
                key: key.clone(),
                read: r.version.copied(),
                after: *ic.version,
                read_mop: r.mop,
                write_mop: ic.mop,
                basis,
            };
            let scanned = matches!(f.ops[r.t.ix()][r.mop as usize], Mop::Scan { .. });
            if scanned && r.version.is_none() {
                let ev = Evidence::Predicate { scan_mop: r.mop, item: Box::new(ev) };
                a.edges.push(r.t, ic.t, Label::Rwp, Some(ev));
            } else {
                a.edges.push(r.t, ic.t, Label::Rw, Some(ev));
            }
        }
    }
}
fn basis(
    f: &Facts<'_>,
    key: &Key,
    tree: &KeyTree,
    p: Option<Vid>,
    c: &Install<'_>,
    reader: Option<Mopped>,
) -> Option<OrderBasis> {
    let cv = vid(c.version);
    if let (Some(_), Some(&(t, mop))) = (p, tree.unlisted.get(&cv)) {
        let (by, mop) = reader.unwrap_or((t, mop));
        return Some(OrderBasis::Unlisted { by: f.op(by), mop });
    }
    match p {
        None => (c.version.prev.is_none() && reader.is_some_and(|r| f.unborn(key, r.0, r.1)))
            .then_some(OrderBasis::Root),
        Some(p) if c.version.prev == Some(p) => Some(OrderBasis::Predecessor),
        Some(_) => tree
            .listed_by
            .get(&cv)
            .filter(|_| !tree.hung.contains(&cv))
            .map(|&(t, mop)| OrderBasis::Listed { by: f.op(t), mop }),
    }
}
fn dirty_update(
    f: &Facts<'_>,
    key: &Key,
    ip: &Install<'_>,
    ic: &Install<'_>,
    p: Vid,
    a: &mut Analysis,
) {
    if f.outcome(ip.t) != Outcome::Fail || f.outcome(ic.t) != Outcome::Ok || ip.t == ic.t {
        return;
    }
    let cert = (ic.version.prev == Some(p)).then(|| DirectCertificate {
        kind: DirectKind::DirtyUpdate,
        key: key.clone(),
        op: f.op(ic.t),
        mop: ic.mop,
        version: Some(*ic.version),
        expected: None,
        got: None,
        other: Some(f.op(ip.t)),
        other_mop: Some(ip.mop),
        commits: Vec::new(),
    });
    let d = format!(
        "{} wrote {} after {}.{}, written by {}, which failed",
        f.op(ic.t).0,
        show(key),
        p.0,
        p.1,
        f.op(ip.t).0
    );
    a.report(Class::Direct(Direct::DirtyUpdate), key, f.op(ic.t), d, cert);
}
