use super::{Cell, note, table};
use crate::facts::{Facts, variant};
use crate::html::Html;
use crate::records::Records;
use crate::{Part, Section};
use serde::Serialize;
#[derive(Debug, Clone, Copy)]
pub struct Reproduction;
#[derive(Debug, Serialize)]
struct Data {
    outcome: String,
    summary: String,
    lower_bound: Option<f64>,
    ceiling: f64,
    range: Option<String>,
    stopped: Option<String>,
    replays: usize,
}
impl Section for Reproduction {
    fn id(&self) -> &'static str {
        "reproduction"
    }
    fn title(&self) -> &'static str {
        "Reproduction"
    }
    fn build(&self, r: &Records, _: &Facts) -> Option<Part> {
        let f = r.failure.as_ref()?;
        let mut h = Html::new();
        h.el("p", &[], |h| {
            h.leaf("strong", &[], &f.outcome);
            h.text(": ");
            h.text(&f.summary);
        });
        if let Some(fp) = &f.fingerprint {
            note(
                &mut h,
                &format!(
                    "Matched against {} / {} / {} ({}).",
                    fp.source,
                    fp.clause,
                    fp.class,
                    variant(&fp.family)
                ),
            );
        }
        if let Some(lb) = f.lower_bound {
            h.leaf(
                "p",
                &[],
                &format!(
                    "Rate: at least {lb:.2} (Wilson lower bound, z = {:.2}; the highest an anchor can be is {:.2}).",
                    f.z, f.ceiling
                ),
            );
        }
        if let Some(range) = &f.range {
            h.leaf("p", &[("class", "bad")], range);
        }
        if let Some(s) = &f.stopped {
            h.leaf("p", &[("class", "bad")], &format!("Stopped: {s}"));
        }
        let rows: Vec<Vec<Cell>> = f
            .replays
            .iter()
            .map(|x| {
                vec![
                    Cell::Num(u64::from(x.n)),
                    x.phase.clone().into(),
                    x.outcome.clone().into(),
                    x.validity.map_or_else(String::new, |v| variant(&v)).into(),
                    x.fingerprint
                        .as_ref()
                        .map_or_else(String::new, |fp| {
                            format!("{}/{}/{}", fp.source, fp.clause, fp.class)
                        })
                        .into(),
                    x.error.clone().unwrap_or_default().into(),
                ]
            })
            .collect();
        if !rows.is_empty() {
            table(
                &mut h,
                &["replay", "phase", "outcome", "verdict", "fingerprint", "error"],
                &rows,
            );
        }
        let d = Data {
            outcome: f.outcome.clone(),
            summary: f.summary.clone(),
            lower_bound: f.lower_bound,
            ceiling: f.ceiling,
            range: f.range.clone(),
            stopped: f.stopped.clone(),
            replays: f.replays.len(),
        };
        Some(Part { data: crate::json(&d), body: h })
    }
}
