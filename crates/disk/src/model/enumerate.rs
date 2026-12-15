use super::plan::{CrashChoices, CrashShape, Unsynced};
use super::state::StableModel;
use std::collections::{BTreeMap, BTreeSet};
use types::FsProfile;
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Targeted {
    Prefix { n: usize },
    Torn { at: usize, sectors: usize },
    Pair { a: usize, b: usize },
    Version { at: usize, version: u32 },
    Subset { of: Vec<usize> },
}
impl Targeted {
    #[must_use]
    pub fn is_targeted(&self) -> bool {
        !matches!(self, Targeted::Subset { .. })
    }
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Targeted::Prefix { n } => format!("prefix {n}"),
            Targeted::Torn { at, sectors } => format!("torn {at} at {sectors}"),
            Targeted::Pair { a, b } => format!("pair {a} {b}"),
            Targeted::Version { at, version } => format!("version {at} of {version}"),
            Targeted::Subset { of } => {
                let of: Vec<String> = of.iter().map(ToString::to_string).collect();
                format!("subset {}", of.join(" "))
            }
        }
    }
}
fn subsets(n: usize, k: usize) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let mut cur = Vec::with_capacity(k);
    fn go(start: usize, n: usize, k: usize, cur: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if cur.len() == k {
            out.push(cur.clone());
            return;
        }
        for i in start..n {
            cur.push(i);
            go(i + 1, n, k, cur, out);
            cur.pop();
        }
    }
    go(0, n, k, &mut cur, &mut out);
    out
}
impl StableModel {
    #[must_use]
    pub fn enumerate(
        &self,
        fs: FsProfile,
        sector: u32,
        cap: usize,
    ) -> Vec<(Targeted, CrashChoices)> {
        let sectors = super::plan::sectors_of(sector);
        let changes = self.unsynced(fs);
        let n = changes.len();
        let choices = |keep: BTreeSet<Unsynced>, tears, shape| CrashChoices {
            shape,
            keep,
            tears,
            older: BTreeMap::new(),
        };
        let upto = |k: usize| -> BTreeSet<Unsynced> { changes[..k].iter().copied().collect() };
        let mut out = Vec::new();
        for k in 0..=n {
            out.push((
                Targeted::Prefix { n: k },
                choices(upto(k), BTreeMap::new(), CrashShape::Prefix),
            ));
        }
        for (at, c) in changes.iter().enumerate() {
            let Unsynced::Page { file, page } = *c else { continue };
            let grown: Vec<Unsynced> = self
                .files
                .get(&file)
                .and_then(|f| f.pages.get(&page))
                .map(|p| p.written)
                .map(|(seq, event)| {
                    changes
                        .iter()
                        .filter(|u| match u {
                            Unsynced::Size { seq: s } | Unsynced::Meta { seq: s } => {
                                self.sizes.iter().any(|z| {
                                    z.seq == *s
                                        && z.seq == seq
                                        && z.event == event
                                        && z.file == file
                                })
                            }
                            _ => false,
                        })
                        .copied()
                        .collect()
                })
                .unwrap_or_default();
            for s in 1..sectors {
                let mut keep = upto(at);
                keep.insert(*c);
                keep.extend(grown.iter().copied());
                let tear: Vec<bool> = (0..sectors).map(|i| i < s).collect();
                let tears = BTreeMap::from([((file, page), tear)]);
                out.push((
                    Targeted::Torn { at, sectors: s },
                    choices(keep, tears, CrashShape::Prefix),
                ));
            }
        }
        for (at, c) in changes.iter().enumerate() {
            let Unsynced::Page { file, page } = *c else { continue };
            let versions = self.older_versions(file, page);
            for version in 1..u32::try_from(versions).unwrap_or(u32::MAX) {
                let older = BTreeMap::from([((file, page), vec![version; sectors])]);
                out.push((
                    Targeted::Version { at, version },
                    CrashChoices {
                        shape: CrashShape::Prefix,
                        keep: upto(at),
                        tears: BTreeMap::new(),
                        older,
                    },
                ));
            }
        }
        for b in 1..n {
            for (a, left_out) in changes.iter().enumerate().take(b) {
                let mut keep = upto(b + 1);
                keep.remove(left_out);
                out.push((
                    Targeted::Pair { a, b },
                    choices(keep, BTreeMap::new(), CrashShape::PrefixWithHole),
                ));
            }
        }
        for size in 1..=cap.min(n) {
            for of in subsets(n, size) {
                let keep = of.iter().map(|i| changes[*i]).collect();
                out.push((
                    Targeted::Subset { of },
                    choices(keep, BTreeMap::new(), CrashShape::NearDurable),
                ));
            }
        }
        out
    }
}
