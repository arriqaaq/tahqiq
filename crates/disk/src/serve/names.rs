use crate::model::ORPHANS;
use std::collections::{BTreeMap, BTreeSet};
pub const ROOT: u64 = 1;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
}
#[derive(Debug, Clone)]
struct Node {
    kind: Kind,
    ident: (u64, u64),
    names: BTreeSet<String>,
    saved: Vec<(String, bool)>,
    lookups: u64,
}
#[derive(Debug, Clone)]
pub(crate) struct Names {
    nodes: BTreeMap<u64, Node>,
    by_ident: BTreeMap<(u64, u64), u64>,
    by_saved: BTreeMap<String, u64>,
    next: u64,
}
impl Names {
    pub(crate) fn new(root: (u64, u64)) -> Names {
        let node = Node {
            kind: Kind::Dir,
            ident: root,
            names: BTreeSet::from([String::new()]),
            saved: Vec::new(),
            lookups: 1,
        };
        Names {
            nodes: BTreeMap::from([(ROOT, node)]),
            by_ident: BTreeMap::from([(root, ROOT)]),
            by_saved: BTreeMap::new(),
            next: ROOT + 1,
        }
    }
    pub(crate) fn rebuilt(&self, root: (u64, u64)) -> Names {
        let mut t = Names::new(root);
        t.next = self.next;
        t
    }
    pub(crate) fn learn(&mut self, ident: (u64, u64), kind: Kind, path: &str) -> u64 {
        let ino = self.note(ident, kind, path);
        if let Some(n) = self.nodes.get_mut(&ino) {
            n.lookups += 1;
        }
        ino
    }
    pub(crate) fn note(&mut self, ident: (u64, u64), kind: Kind, path: &str) -> u64 {
        let ino = match self.by_ident.get(&ident) {
            Some(&i) => i,
            None => {
                let i = self.next;
                self.next += 1;
                self.nodes.insert(
                    i,
                    Node { kind, ident, names: BTreeSet::new(), saved: Vec::new(), lookups: 0 },
                );
                self.by_ident.insert(ident, i);
                i
            }
        };
        if let Some(n) = self.nodes.get_mut(&ino) {
            n.names.insert(path.to_string());
        }
        ino
    }
    pub(crate) fn kind(&self, ino: u64) -> Option<Kind> {
        self.nodes.get(&ino).map(|n| n.kind)
    }
    pub(crate) fn path(&self, ino: u64) -> Option<String> {
        self.nodes.get(&ino)?.names.first().cloned()
    }
    pub(crate) fn model_path(&self, ino: u64) -> Option<String> {
        let n = self.nodes.get(&ino)?;
        if let Some(p) = n.names.first() {
            return Some(p.clone());
        }
        let (name, _) = n.saved.iter().find(|(_, r)| !r).or_else(|| n.saved.first())?;
        Some(format!("{ORPHANS}/{name}"))
    }
    pub(crate) fn name_count(&self, ino: u64) -> usize {
        self.nodes.get(&ino).map_or(0, |n| n.names.len())
    }
    pub(crate) fn at(&self, path: &str) -> Option<u64> {
        self.nodes.iter().find(|(_, n)| n.names.contains(path)).map(|(&i, _)| i)
    }
    pub(crate) fn linked(&mut self, ino: u64, path: &str) {
        if let Some(n) = self.nodes.get_mut(&ino) {
            n.names.insert(path.to_string());
        }
    }
    pub(crate) fn removed(&mut self, ino: u64, path: &str, saved: Option<&str>) {
        if let Some(n) = self.nodes.get_mut(&ino) {
            n.names.remove(path);
            if let Some(s) = saved {
                n.saved.push((s.to_string(), false));
                self.by_saved.insert(s.to_string(), ino);
            }
        }
        self.drop_if_gone(ino);
    }
    pub(crate) fn renamed(&mut self, ino: u64, from: &str, to: &str) {
        let dir = self.kind(ino) == Some(Kind::Dir);
        for n in self.nodes.values_mut() {
            let moved: Vec<String> = n
                .names
                .iter()
                .filter(|p| *p == from || (dir && p.starts_with(&format!("{from}/"))))
                .cloned()
                .collect();
            for p in moved {
                n.names.remove(&p);
                n.names.insert(format!("{to}{}", &p[from.len()..]));
            }
        }
    }
    pub(crate) fn released(&mut self, names: &[String]) {
        for s in names {
            if let Some(&ino) = self.by_saved.get(s)
                && let Some(n) = self.nodes.get_mut(&ino)
            {
                for (name, r) in &mut n.saved {
                    if name == s {
                        *r = true;
                    }
                }
                self.drop_if_gone(ino);
            }
        }
    }
    pub(crate) fn forget(&mut self, ino: u64, count: u64) {
        if ino == ROOT {
            return;
        }
        if let Some(n) = self.nodes.get_mut(&ino) {
            n.lookups = n.lookups.saturating_sub(count);
        }
        self.drop_if_gone(ino);
    }
    fn drop_if_gone(&mut self, ino: u64) {
        let Some(n) = self.nodes.get(&ino) else { return };
        if ino == ROOT || !n.names.is_empty() {
            return;
        }
        if n.lookups == 0 {
            if let Some(n) = self.nodes.remove(&ino) {
                self.unident(n.ident, ino);
                for (s, _) in n.saved {
                    if self.by_saved.get(&s) == Some(&ino) {
                        self.by_saved.remove(&s);
                    }
                }
            }
        } else if n.saved.iter().all(|(_, r)| *r) {
            let ident = n.ident;
            self.unident(ident, ino);
        }
    }
    fn unident(&mut self, ident: (u64, u64), ino: u64) {
        if self.by_ident.get(&ident) == Some(&ino) {
            self.by_ident.remove(&ident);
        }
    }
}
