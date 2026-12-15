use super::facts::vid;
use super::{Analysis, Facts, KeyTree, Mopped, Read, VersionOrder, Vid, name};
use history::Key;
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, Clone, Copy, Default)]
pub struct Lists;
impl VersionOrder for Lists {
    fn tree(&self, f: &Facts<'_>, key: &Key, rs: &[Read<'_>], _: &mut Analysis) -> KeyTree {
        let mut tree = KeyTree::default();
        let blind =
            f.installs.values().filter(|i| i.key == key).filter(|i| !f.read_first(i)).count();
        let put = f.installs.values().filter(|i| i.key == key).count() - blind;
        if blind > 0 && put > 0 {
            tree.undecided = Some(format!(
                "{} has blind appends and read-then-put ones: its order is not decided by its lists",
                super::show(key)
            ));
        }
        let eras = paths(f, rs, &mut tree);
        hang(f, key, rs, &mut tree);
        if tree.incompatible.is_none() {
            tree.incompatible = branches(f, key, &tree, &eras);
        }
        tree
    }
}
fn paths(f: &Facts<'_>, rs: &[Read<'_>], tree: &mut KeyTree) -> BTreeMap<Vid, (usize, usize)> {
    let mut eras: BTreeMap<Vid, (usize, usize)> = BTreeMap::new();
    for r in rs {
        let Some(list) = r.list else { continue };
        let ids: Vec<Vid> = list.iter().map(vid).collect();
        if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
            continue;
        }
        for (j, &e) in ids.iter().enumerate() {
            let p = (j > 0).then(|| ids[j - 1]);
            match tree.parent.get(&e) {
                None => {
                    tree.parent.insert(e, p);
                    tree.listed_by.insert(e, (r.t, r.mop));
                }
                Some(q) if *q != p => {
                    let q = *q;
                    tree.incompatible.get_or_insert_with(|| {
                        format!(
                            "{} lists {}.{} after {}, an earlier read after {}",
                            f.op(r.t).0,
                            e.0,
                            e.1,
                            name(p),
                            name(q)
                        )
                    });
                }
                Some(_) => {}
            }
            let x = eras.entry(e).or_insert((r.era, r.era));
            x.0 = x.0.min(r.era);
            x.1 = x.1.max(r.era);
        }
    }
    eras
}
fn hang(f: &Facts<'_>, key: &Key, rs: &[Read<'_>], tree: &mut KeyTree) {
    let mut trunk: BTreeMap<usize, (Vid, Mopped)> = BTreeMap::new();
    let mut longest: BTreeMap<usize, usize> = BTreeMap::new();
    for r in rs {
        if let Some(l) = r.list
            && let Some(last) = l.last()
            && longest.get(&r.era).is_none_or(|&n| l.len() > n)
        {
            longest.insert(r.era, l.len());
            trunk.insert(r.era, (vid(last), (r.t, r.mop)));
        }
    }
    for (&v, i) in &f.installs {
        if i.key != key
            || tree.parent.contains_key(&v)
            || f.ambiguous.contains(&v)
            || !f.is_committed(i.t)
        {
            continue;
        }
        match i.version.prev {
            Some(p) if tree.parent.contains_key(&p) => {
                tree.parent.insert(v, Some(p));
                tree.hung.insert(v);
            }
            None if f.read_absent_first(i) => {
                tree.parent.insert(v, None);
                tree.hung.insert(v);
            }
            None if !f.listed_anywhere.contains(&v) && !f.deleted.contains_key(key) => {
                match trunk.get(&f.era(i.t)) {
                    Some(&(last, by)) => {
                        tree.parent.insert(v, Some(last));
                        tree.unlisted.insert(v, by);
                    }
                    None => {
                        tree.parent.insert(v, None);
                    }
                }
                tree.hung.insert(v);
            }
            _ => {}
        }
    }
}
fn branches(
    f: &Facts<'_>,
    key: &Key,
    tree: &KeyTree,
    eras: &BTreeMap<Vid, (usize, usize)>,
) -> Option<String> {
    for (p, cs) in &tree.children() {
        let observed: Vec<Vid> = cs.iter().copied().filter(|c| eras.contains_key(c)).collect();
        for (x, &c1) in observed.iter().enumerate() {
            for &c2 in &observed[x + 1..] {
                let (a1, b1) = eras[&c1];
                let (a2, b2) = eras[&c2];
                let separated = b1 < a2 || b2 < a1;
                let read_parent = |c: Vid| {
                    f.installer(c).is_some_and(|i| match p {
                        Some(p) => i.version.prev == Some(*p),
                        None => f.read_absent_first(&i),
                    })
                };
                let fork = read_parent(c1) && read_parent(c2);
                let life = p.is_none()
                    && f.deleted.contains_key(key)
                    && [c1, c2]
                        .iter()
                        .any(|c| f.installer(*c).is_some_and(|i| f.read_absent_first(&i)));
                if !separated && !life && !fork {
                    return Some(format!(
                        "{}.{} and {}.{} both follow {} within one era",
                        c1.0,
                        c1.1,
                        c2.0,
                        c2.1,
                        name(*p)
                    ));
                }
            }
        }
    }
    None
}
