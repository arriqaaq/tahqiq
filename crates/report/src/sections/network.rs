use super::{Cell, note, table};
use crate::TABLE_ROWS;
use crate::facts::{Band, Facts};
use crate::html::Html;
use crate::records::Records;
use crate::svg::{self, Scale};
use crate::{Part, Section};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, Clone, Copy)]
pub struct Network;
#[derive(Debug, Serialize)]
struct Data<'a> {
    partitions: Vec<&'a Band>,
    packets: Vec<&'a Band>,
}
const ROW: f64 = 14.0;
impl Section for Network {
    fn id(&self) -> &'static str {
        "network"
    }
    fn title(&self) -> &'static str {
        "Network"
    }
    #[allow(clippy::cast_precision_loss)]
    fn build(&self, _: &Records, f: &Facts) -> Option<Part> {
        let partitions: Vec<&Band> = f.bands.iter().filter(|b| b.kind == "partition").collect();
        let packets: Vec<&Band> = f.bands.iter().filter(|b| b.kind == "packet").collect();
        if partitions.is_empty() && packets.is_empty() {
            return None;
        }
        let (t0, t1) = f.span.unwrap_or((0, 1));
        let mut h = Html::new();
        let pairs: BTreeSet<&(String, String)> =
            partitions.iter().flat_map(|p| p.pairs.iter()).collect();
        let ended = |b: &Band, at: &BTreeMap<u64, u64>| match (b.ended_by, b.end) {
            (Some(how), Some(t)) => {
                let entry = at.get(&t).map(|i| format!(" at entry {i}")).unwrap_or_default();
                format!("{how}{entry}, {}", svg::duration(t.saturating_sub(t0)))
            }
            _ => "never healed".into(),
        };
        let at: BTreeMap<u64, u64> =
            f.times.iter().enumerate().rev().map(|(i, t)| (*t, i as u64)).collect();
        if !pairs.is_empty() {
            let s = Scale::new(t0, t1);
            let row: BTreeMap<&(String, String), usize> =
                pairs.iter().enumerate().map(|(i, p)| (*p, i)).collect();
            let height = 10.0 + pairs.len() as f64 * ROW + 30.0;
            svg::figure(&mut h, height, "pairs cut over time", |h| {
                for (p, i) in &row {
                    let y = 10.0 + *i as f64 * ROW;
                    svg::text(h, 4.0, y + 11.0, "label", &format!("{} / {}", p.0, p.1));
                }
                for (k, part) in partitions.iter().enumerate() {
                    for p in &part.pairs {
                        let y = 10.0 + row[p] as f64 * ROW;
                        let x0 = s.x(part.start);
                        let x1 = s.x(part.end.unwrap_or(t1));
                        let tip = format!(
                            "partition {k}: {} / {} cut from entry {}; {}",
                            p.0,
                            p.1,
                            part.from,
                            ended(part, &at)
                        );
                        svg::rect(h, x0, y + 2.0, x1 - x0, ROW - 4.0, "part", Some(tip.as_bytes()));
                    }
                }
                svg::axis(h, &s, 12.0 + pairs.len() as f64 * ROW, t0, svg::duration);
            });
        }
        let rows = |bands: &[&Band]| -> Vec<Vec<Cell>> {
            bands
                .iter()
                .take(TABLE_ROWS)
                .map(|b| {
                    vec![
                        Cell::Num(b.from),
                        svg::duration(b.start.saturating_sub(t0)).into(),
                        b.node.map_or_else(String::new, |n| format!("node {n}")).into(),
                        b.label.clone().into(),
                        ended(b, &at).into(),
                    ]
                })
                .collect()
        };
        for (what, bands) in [("partitions", &partitions), ("packet faults", &packets)] {
            if bands.is_empty() {
                continue;
            }
            h.leaf("h3", &[], &format!("{} {what}", bands.len()));
            table(&mut h, &["installed at", "time", "node", "what", "ended"], &rows(bands));
            if bands.len() > TABLE_ROWS {
                note(&mut h, &format!("The first {TABLE_ROWS} of {} are listed.", bands.len()));
            }
        }
        Some(Part { data: crate::json(&Data { partitions, packets }), body: h })
    }
}
