use crate::coverage::{Behaviour, Cell, Coverage, SIMILAR};
use crate::swarm::{Draw, Level};
use random::Choices;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
pub const STREAM: &str = "guide";
pub const FRESH: f64 = 0.25;
const RAW: u64 = 1 << 32;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guided {
    pub draw: Draw,
    pub parent: String,
    pub mutation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<Within>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum Within {
    Remove {
        pick: u64,
    },
    Move {
        pick: u64,
        to: u64,
    },
    AddKill {
        at: u64,
    },
    Swarm {
        #[serde(default)]
        at: u64,
        branch: u64,
    },
    Suffix {
        at: u64,
        branch: u64,
    },
}
#[derive(Debug, Clone, Copy)]
enum Place {
    To(crate::causes::faults::Destination),
    Offset(u64),
}
#[derive(Debug, Clone)]
pub enum Made {
    Plan(Box<crate::replay::Plan>),
    Cut(Box<crate::cut::Cut>),
}
pub fn resolve(
    w: &Within,
    entries: &[history::Entry],
    counts: &crate::causes::faults::Counts,
    draw: Option<&Draw>,
    drive_ns: u64,
    drive_txns: Option<u64>,
    sector: u64,
) -> Result<(Made, String), String> {
    use crate::causes::faults;
    let (plan, list) = faults::list(entries);
    let timeline = faults::Timeline::of(entries);
    let n = timeline.transactions();
    let point = |at: u64| usize::try_from(at % (n as u64 + 1)).unwrap_or(0);
    let nth = |pick: u64, len: usize| usize::try_from(pick % len as u64).unwrap_or(0);
    let cut = |p: crate::cut::Point| -> Result<Made, String> {
        let mut c = crate::cut::cut(entries, p, drive_ns, drive_txns)?;
        c.record.draw = draw.cloned();
        Ok(Made::Cut(Box::new(c)))
    };
    match *w {
        Within::Remove { pick } => {
            if list.is_empty() {
                return Err("its run recorded no fault to remove".into());
            }
            let f = &list[nth(pick, list.len())];
            let p = faults::without(&plan, f, counts);
            Ok((Made::Plan(Box::new(p)), format!("remove fault {}: {}", f.id, f.label)))
        }
        Within::Move { pick, to } => {
            let movable: Vec<(&faults::Fault, Vec<Place>)> = list
                .iter()
                .map(|f| {
                    let mut places: Vec<Place> = faults::destinations(f, &plan, &timeline, counts)
                        .into_iter()
                        .map(Place::To)
                        .collect();
                    places.extend(
                        faults::read_places(f, &plan, counts, sector)
                            .into_iter()
                            .map(Place::Offset),
                    );
                    (f, places)
                })
                .filter(|(_, p)| !p.is_empty())
                .collect();
            if movable.is_empty() {
                return Err("its run recorded no fault with a place to move to".into());
            }
            let packages: Vec<&str> = movable
                .iter()
                .map(|(f, _)| f.package.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let package = packages[nth(pick, packages.len())];
            let of: Vec<&(&faults::Fault, Vec<Place>)> =
                movable.iter().filter(|(f, _)| f.package == package).collect();
            let (f, places) = of[nth(pick / packages.len() as u64, of.len())];
            match places[nth(to, places.len())] {
                Place::To(dest) => {
                    let p = faults::moved_to(&plan, f, dest, &timeline, counts)
                        .ok_or_else(|| format!("fault {} cannot be moved to {dest:?}", f.id))?;
                    Ok((
                        Made::Plan(Box::new(p)),
                        format!("move fault {} to {dest:?}: {}", f.id, f.label),
                    ))
                }
                Place::Offset(o) => {
                    let p = faults::read_moved(&plan, f, o)
                        .ok_or_else(|| format!("fault {}'s corruption cannot move", f.id))?;
                    Ok((
                        Made::Plan(Box::new(p)),
                        format!("move fault {}'s corruption to offset {o}: {}", f.id, f.label),
                    ))
                }
            }
        }
        Within::AddKill { at } => {
            let k = point(at);
            let (p, dropped) = faults::with_kill(&plan, &list, k, &timeline);
            let label = if dropped.is_empty() {
                format!("add kill before transaction {k}")
            } else {
                format!(
                    "add kill before transaction {k}, dropping faults {dropped:?} (the killed \
                     incarnation's, after the point: no exact place in the next)"
                )
            };
            Ok((Made::Plan(Box::new(p)), label))
        }
        Within::Swarm { at, branch } => {
            let k = if n == 0 { 0 } else { usize::try_from(at % n as u64).unwrap_or(0) };
            let c = cut(crate::cut::Point { intents: k, faults: 0, branch })?;
            Ok((c, format!("first {k} intents, new swarm")))
        }
        Within::Suffix { at, branch } => {
            let k = point(at);
            Ok((
                cut(crate::cut::Point::at(k, branch))?,
                format!("new suffix after transaction {k}"),
            ))
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub seed: String,
    pub draw: Draw,
    pub novelty: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Brought {
    Cell(String, Cell),
    Mark(String, u64),
}
const ENERGY: u64 = 1 << 20;
#[derive(Debug, Clone, Default)]
pub struct Corpus {
    pub entries: Vec<Entry>,
    brought: Vec<Vec<Brought>>,
    cells: BTreeMap<String, BTreeSet<Cell>>,
    marks: BTreeMap<String, u64>,
    behaviours: Vec<Behaviour>,
    hits: BTreeMap<(String, Cell), u64>,
    run_marks: Vec<BTreeMap<String, u64>>,
}
impl Corpus {
    fn reached(&mut self, c: &Coverage) -> (Vec<Brought>, u64) {
        let mut brought = Vec::new();
        for (k, set) in &c.cells {
            let seen = self.cells.entry(k.clone()).or_default();
            for cell in set {
                *self.hits.entry((k.clone(), cell.clone())).or_insert(0) += 1;
                if seen.insert(cell.clone()) {
                    brought.push(Brought::Cell(k.clone(), cell.clone()));
                }
            }
        }
        for (k, v) in &c.watermarks {
            let m = self.marks.entry(k.clone()).or_insert(0);
            if *v > *m {
                *m = *v;
                brought.push(Brought::Mark(k.clone(), *v));
            }
        }
        self.run_marks.push(c.watermarks.clone());
        let mut behaviours = 0u64;
        for b in c.behaviour.values() {
            if self.behaviours.iter().all(|s| s.similarity(b) < SIMILAR) {
                self.behaviours.push(b.clone());
                behaviours += 1;
            }
        }
        (brought, behaviours)
    }
    pub fn fold(&mut self, seed: &str, draw: &Draw, c: &Coverage) -> u64 {
        self.fold_kept(seed, draw, c, None)
    }
    pub fn fold_kept(&mut self, seed: &str, draw: &Draw, c: &Coverage, dir: Option<String>) -> u64 {
        let (brought, behaviours) = self.reached(c);
        let novelty = brought.len() as u64 + behaviours;
        if novelty > 0 {
            self.entries.push(Entry { seed: seed.to_string(), draw: draw.clone(), novelty, dir });
            self.brought.push(brought);
        }
        novelty
    }
    fn frequency(&self, b: &Brought) -> u64 {
        match b {
            Brought::Cell(k, c) => self.hits.get(&(k.clone(), c.clone())).copied().unwrap_or(0),
            Brought::Mark(k, v) => {
                self.run_marks.iter().filter(|m| m.get(k).is_some_and(|x| x >= v)).count() as u64
            }
        }
    }
    #[must_use]
    pub fn energies(&self) -> Vec<u64> {
        let runs = self.run_marks.len().max(1) as u64;
        self.brought
            .iter()
            .map(|b| {
                let f = b.iter().map(|x| self.frequency(x)).min().unwrap_or(runs);
                ENERGY / f.max(1)
            })
            .collect()
    }
    pub fn next(
        &self,
        packages: &[&str],
        needs: fn(&str) -> &'static [&'static str],
        rng: &mut Choices,
    ) -> Option<Guided> {
        let fresh = rng.chance(FRESH);
        let raw = rng.choose(RAW);
        let op = rng.choose(9);
        let which = rng.choose(packages.len().max(1) as u64) as usize;
        let shift = rng.choose(6) as usize;
        let (pick, to, branch) = (rng.choose(RAW), rng.choose(RAW), rng.choose(RAW));
        let another = crate::swarm::draw_among(packages, needs, rng);
        if fresh || self.entries.is_empty() || packages.is_empty() {
            return None;
        }
        let energies = self.energies();
        let total: u64 = energies.iter().sum();
        let mut at =
            u64::try_from(u128::from(raw) * u128::from(total) / u128::from(RAW)).unwrap_or(0);
        let mut chosen = 0usize;
        for (i, e) in energies.iter().enumerate() {
            if at < *e {
                chosen = i;
                break;
            }
            at -= e;
        }
        let parent = &self.entries[chosen];
        let p = packages[which].to_string();
        let within = match op {
            4 => Some((Within::Remove { pick }, "remove")),
            5 => Some((Within::Move { pick, to }, "move")),
            6 => Some((Within::AddKill { at: to }, "add kill")),
            7 => Some((Within::Swarm { at: to, branch }, "swarm")),
            8 => Some((Within::Suffix { at: to, branch }, "suffix")),
            _ => None,
        };
        if let Some((w, name)) = within {
            let draw =
                if matches!(w, Within::Swarm { .. }) { another } else { parent.draw.clone() };
            return Some(Guided {
                draw,
                parent: parent.seed.clone(),
                mutation: name.into(),
                within: Some(w),
            });
        }
        if op == 0 {
            return Some(Guided {
                draw: parent.draw.clone(),
                parent: parent.seed.clone(),
                mutation: "same".into(),
                within: None,
            });
        }
        let mut on: BTreeMap<String, Level> = if parent.draw.all {
            packages.iter().map(|k| ((*k).to_string(), Level::Configured)).collect()
        } else {
            parent.draw.on.clone()
        };
        let mutation = if !on.contains_key(&p) {
            on.insert(p.clone(), Level::Mid);
            format!("add {p}")
        } else if op == 1 && on.len() > 1 {
            on.remove(&p);
            format!("remove {p}")
        } else {
            let current = on[&p];
            let others: Vec<Level> = Level::ALL.iter().copied().filter(|l| *l != current).collect();
            let level = others[shift % others.len()];
            on.insert(p.clone(), level);
            format!("level {p} {level:?}").to_lowercase()
        };
        let wanted: Vec<String> =
            on.keys().flat_map(|k| needs(k).iter().map(|n| (*n).to_string())).collect();
        for n in wanted {
            if mutation == format!("remove {n}") {
                on.retain(|k, _| !needs(k).contains(&n.as_str()));
            } else {
                on.entry(n).or_insert(Level::Mid);
            }
        }
        if on.is_empty() {
            return Some(Guided {
                draw: parent.draw.clone(),
                parent: parent.seed.clone(),
                mutation: "same".into(),
                within: None,
            });
        }
        Some(Guided {
            draw: Draw { all: false, on },
            parent: parent.seed.clone(),
            mutation,
            within: None,
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub index: u64,
    pub seed: String,
    pub guided: Option<Guided>,
    pub novelty: u64,
}
