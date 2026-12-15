use super::{Cell, note, table};
use crate::facts::{Facts, variant};
use crate::html::Html;
use crate::records::Records;
use crate::{Part, Section};
use disk::journal::Record;
use serde::Serialize;
use std::collections::BTreeMap;
#[derive(Debug, Clone, Copy)]
pub struct Journals;
pub const UNCLASSIFIED: &str = "(unclassified)";
#[derive(Debug, Default, Serialize)]
struct Class {
    operations: u64,
    bytes: u64,
    changed: u64,
    failed: u64,
    by_operation: BTreeMap<String, u64>,
    faults: BTreeMap<String, u64>,
}
#[derive(Debug, Serialize)]
struct Crash {
    seq: u64,
    incarnation: u64,
    shape: String,
    profile: String,
    pages_kept: u64,
    pages_lost: u64,
    pages_torn: u64,
    pages_failed: u64,
    undone: usize,
    files: usize,
}
#[derive(Debug, Serialize)]
struct Node {
    node: u32,
    torn: bool,
    classes: BTreeMap<String, Class>,
    crashes: Vec<Crash>,
    damage: Vec<String>,
    cleared: u64,
    wipes: u64,
}
fn node(j: &crate::records::Journal) -> Node {
    let mut n = Node {
        node: j.node,
        torn: j.torn,
        classes: BTreeMap::new(),
        crashes: Vec::new(),
        damage: Vec::new(),
        cleared: 0,
        wipes: 0,
    };
    for r in &j.records {
        match r {
            Record::Op(e) => {
                let class =
                    e.key.class.as_ref().map_or_else(|| UNCLASSIFIED.to_string(), |c| c.0.clone());
                let c = n.classes.entry(class).or_default();
                c.operations += 1;
                c.bytes += e.size;
                c.changed += u64::from(e.changed);
                c.failed += u64::from(e.errno.is_some());
                *c.by_operation.entry(variant(&e.key.op)).or_default() += 1;
                if e.action != disk::policy::Action::Pass {
                    *c.faults.entry(action_name(&e.action)).or_default() += 1;
                }
            }
            Record::Crash { seq, incarnation, report } => {
                n.crashes.push(Crash {
                    seq: *seq,
                    incarnation: *incarnation,
                    shape: variant(&report.shape),
                    profile: variant(&report.profile),
                    pages_kept: report.pages_kept,
                    pages_lost: report.pages_lost,
                    pages_torn: report.pages_torn,
                    pages_failed: report.pages_failed,
                    undone: report.undone.len(),
                    files: report.files.len(),
                });
            }
            Record::Damage { damaged, .. } => {
                n.damage.push(format!(
                    "damage {}: {} of {} ({}) at {}+{}, incarnation {}",
                    damaged.id,
                    damaged.how.name(),
                    damaged.path,
                    damaged.class.as_ref().map_or(UNCLASSIFIED, |c| c.0.as_str()),
                    damaged.offset,
                    damaged.len,
                    damaged.incarnation
                ));
            }
            Record::DamageCleared { .. } => n.cleared += 1,
            Record::Wipe { .. } => n.wipes += 1,
            Record::Call { .. } => {}
        }
    }
    n
}
fn action_name(a: &disk::policy::Action) -> String {
    match serde_json::to_value(a) {
        Ok(v) => {
            v.get("action").and_then(|x| x.as_str()).map_or_else(|| v.to_string(), str::to_string)
        }
        Err(e) => format!("({e})"),
    }
}
fn counts(m: &BTreeMap<String, u64>) -> String {
    m.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ")
}
impl Section for Journals {
    fn id(&self) -> &'static str {
        "journal"
    }
    fn title(&self) -> &'static str {
        "Disk journal"
    }
    fn build(&self, r: &Records, _: &Facts) -> Option<Part> {
        if r.journals.is_empty() {
            return None;
        }
        let nodes: Vec<Node> = r.journals.iter().map(node).collect();
        let mut h = Html::new();
        for n in &nodes {
            h.leaf("h3", &[], &format!("Node {}", n.node));
            if n.torn {
                note(
                    &mut h,
                    "The journal ends in a record cut short; every record before it is whole.",
                );
            }
            let rows: Vec<Vec<Cell>> = n
                .classes
                .iter()
                .map(|(class, c)| {
                    vec![
                        class.clone().into(),
                        Cell::Num(c.operations),
                        Cell::Num(c.bytes),
                        Cell::Num(c.changed),
                        Cell::Num(c.failed),
                        counts(&c.by_operation).into(),
                        counts(&c.faults).into(),
                    ]
                })
                .collect();
            table(
                &mut h,
                &[
                    "file class",
                    "operations",
                    "bytes",
                    "changed",
                    "failed",
                    "by operation",
                    "faults",
                ],
                &rows,
            );
            if !n.crashes.is_empty() {
                let rows: Vec<Vec<Cell>> = n
                    .crashes
                    .iter()
                    .take(crate::TABLE_ROWS)
                    .map(|c| {
                        vec![
                            Cell::Num(c.seq),
                            Cell::Num(c.incarnation),
                            c.shape.clone().into(),
                            c.profile.clone().into(),
                            Cell::Num(c.pages_kept),
                            Cell::Num(c.pages_lost),
                            Cell::Num(c.pages_torn),
                            Cell::Num(c.pages_failed),
                            Cell::Num(c.undone as u64),
                            Cell::Num(c.files as u64),
                        ]
                    })
                    .collect();
                table(
                    &mut h,
                    &[
                        "power loss at",
                        "incarnation",
                        "shape",
                        "profile",
                        "pages kept",
                        "lost",
                        "torn",
                        "failed",
                        "namespace ops undone",
                        "files unsynced",
                    ],
                    &rows,
                );
                if n.crashes.len() > crate::TABLE_ROWS {
                    super::note(
                        &mut h,
                        &format!(
                            "The first {} of {} power losses are listed.",
                            crate::TABLE_ROWS,
                            n.crashes.len()
                        ),
                    );
                }
            }
            if !n.damage.is_empty() || n.wipes > 0 {
                h.el("ul", &[], |h| {
                    for d in n.damage.iter().take(crate::TABLE_ROWS) {
                        h.leaf("li", &[], d);
                    }
                    if n.damage.len() > crate::TABLE_ROWS {
                        h.leaf(
                            "li",
                            &[],
                            &format!("and {} more damage", n.damage.len() - crate::TABLE_ROWS),
                        );
                    }
                    if n.cleared > 0 {
                        h.leaf("li", &[], &format!("{} damage cleared", n.cleared));
                    }
                    if n.wipes > 0 {
                        h.leaf("li", &[], &format!("{} wipes", n.wipes));
                    }
                });
            }
        }
        Some(Part { data: crate::json(&nodes), body: h })
    }
}
