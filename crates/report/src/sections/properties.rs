use super::{Cell, note, table};
use crate::facts::{Facts, variant};
use crate::html::Html;
use crate::records::Records;
use crate::{Part, Section};
use serde::Serialize;
#[derive(Debug, Clone, Copy)]
pub struct Properties;
#[derive(Debug, Serialize)]
struct Row {
    property: String,
    kind: String,
    state: String,
    passes: u64,
    fails: u64,
    failed_in: Vec<String>,
}
#[derive(Debug, Serialize)]
struct Data {
    properties: Vec<Row>,
    errors: Vec<String>,
    incomplete: Vec<(String, String)>,
}
impl Section for Properties {
    fn id(&self) -> &'static str {
        "properties"
    }
    fn title(&self) -> &'static str {
        "Properties"
    }
    fn build(&self, r: &Records, _: &Facts) -> Option<Part> {
        let l = &r.result.as_ref()?.properties;
        if l.properties.is_empty() && l.errors.is_empty() && l.processes.is_empty() {
            return None;
        }
        let mut rows: Vec<(u8, Row)> = l
            .properties
            .iter()
            .map(|(msg, rec)| {
                let state = l.state(msg).unwrap_or(run::properties::State::Unjudged);
                let rank = match state {
                    run::properties::State::Failed => 0,
                    run::properties::State::Unjudged => 1,
                    run::properties::State::Unmet => 2,
                    run::properties::State::Unreached => 3,
                    run::properties::State::Met => 4,
                };
                (
                    rank,
                    Row {
                        property: msg.clone(),
                        kind: rec.kind.name().to_string(),
                        state: variant(&state),
                        passes: rec.outcomes.passes,
                        fails: rec.outcomes.fails,
                        failed_in: rec.failed_in.iter().cloned().collect(),
                    },
                )
            })
            .collect();
        rows.sort_by_key(|(rank, _)| *rank);
        let rows: Vec<Row> = rows.into_iter().map(|(_, r)| r).collect();
        let mut h = Html::new();
        note(
            &mut h,
            "A state is the ledger's: met, failed, reached but unmet, unreached, or unjudged (a catalog error). A run never fails a property it did not reach.",
        );
        let cells: Vec<Vec<Cell>> = rows
            .iter()
            .take(crate::TABLE_ROWS)
            .map(|r| {
                vec![
                    r.property.clone().into(),
                    r.kind.clone().into(),
                    r.state.clone().into(),
                    Cell::Num(r.passes),
                    Cell::Num(r.fails),
                    r.failed_in.join(", ").into(),
                ]
            })
            .collect();
        table(&mut h, &["property", "kind", "state", "passes", "fails", "failed in"], &cells);
        if rows.len() > crate::TABLE_ROWS {
            note(
                &mut h,
                &format!(
                    "The first {} of {} properties are listed (failed first); every one is in report.json.",
                    crate::TABLE_ROWS,
                    rows.len()
                ),
            );
        }
        let incomplete: Vec<(String, String)> = l
            .processes
            .iter()
            .filter(|(_, p)| p.catalog != run::properties::Catalogued::Whole || p.torn > 0)
            .map(|(n, p)| {
                (n.clone(), format!("catalog {}, {} torn lines", variant(&p.catalog), p.torn))
            })
            .collect();
        if !incomplete.is_empty() {
            h.leaf("h3", &[], "Processes whose record was not whole");
            let c: Vec<Vec<Cell>> =
                incomplete.iter().map(|(a, b)| vec![a.clone().into(), b.clone().into()]).collect();
            table(&mut h, &["process", "record"], &c);
        }
        let errors = l.catalog_errors();
        if !errors.is_empty() {
            h.leaf("h3", &[], "Catalog errors");
            h.el("ul", &[], |h| {
                for e in &errors {
                    h.leaf("li", &[("class", "bad")], e);
                }
            });
        }
        let d = Data { properties: rows, errors, incomplete };
        Some(Part { data: crate::json(&d), body: h })
    }
}
