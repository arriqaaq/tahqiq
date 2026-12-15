use super::facts::vid;
use super::{Analysis, Facts, KeyTree};
use history::Key;
use history::certificate::{Evidence, Label};
pub fn add(f: &Facts<'_>, key: &Key, tree: &KeyTree, a: &mut Analysis) {
    if tree.incompatible.is_some() {
        return;
    }
    let Some(deads) = f.deads.get(key) else { return };
    let readers: Vec<_> = f
        .reads
        .get(key)
        .into_iter()
        .flatten()
        .chain(f.info_reads.get(key).into_iter().flatten().filter(|r| f.committed.contains(&r.t)))
        .collect();
    for d in deads.iter().filter(|d| f.is_committed(d.deleter)) {
        let (Some(Some(p)), Some(seen_mop)) = (d.replaced, d.seen_mop) else { continue };
        let Some(ip) = f.installer(p).filter(|i| i.key == key && i.t != d.deleter) else {
            continue;
        };
        let ev = Evidence::WwDeleted {
            key: key.clone(),
            before: *ip.version,
            from_mop: ip.mop,
            seen_mop,
            delete_mop: d.mop,
        };
        a.edges.push(ip.t, d.deleter, Label::Ww, Some(ev));
        for r in &readers {
            let Some(v) = r.version.filter(|v| vid(v) == p) else { continue };
            let ev = Evidence::RwDeleted {
                key: key.clone(),
                read: *v,
                read_mop: r.mop,
                seen_mop,
                delete_mop: d.mop,
            };
            a.edges.push(r.t, d.deleter, Label::Rw, Some(ev));
        }
    }
}
