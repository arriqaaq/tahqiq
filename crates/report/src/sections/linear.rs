use super::{Cell, key, note, op_name, table};
use crate::facts::Facts;
use crate::html::Html;
use crate::records::Records;
use crate::svg::{self, LEFT, Scale};
use crate::{Part, Section};
use check::linear::Account;
use check::linear::account::Decided;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, Clone, Copy)]
pub struct Linear;
pub const DRAWN: usize = 8;
#[derive(Debug, Serialize)]
struct Data {
    key: String,
    era: Option<u32>,
    decided_by: check::linear::account::Decided,
    operations: usize,
    omitted: u64,
    omitted_after: u64,
    partial: u64,
    steps: usize,
    stuck: Vec<u64>,
    refused: Vec<u64>,
    drawn: bool,
}
const ROW: f64 = 22.0;
fn draw(h: &mut Html, a: &Account, facts: &Facts) {
    let worker = |id: u64| {
        facts.ops.binary_search_by_key(&id, |o| o.invoke).ok().map(|i| facts.ops[i].worker)
    };
    let rows: BTreeSet<Option<u32>> = a.ops.iter().map(|o| worker(o.id)).collect();
    let row: BTreeMap<Option<u32>, usize> = rows.iter().enumerate().map(|(i, w)| (*w, i)).collect();
    let lo = a.ops.iter().map(|o| o.call).min().unwrap_or(0);
    let hi =
        a.ops.iter().map(|o| o.ret.unwrap_or(o.call)).max().unwrap_or(lo).max(lo.saturating_add(1));
    let s = Scale::new(lo, hi.saturating_add((hi - lo) / 50).saturating_add(1));
    let first_step = a.partial_len.saturating_sub(a.steps.len() as u64);
    let step: BTreeMap<u64, u64> =
        a.steps.iter().enumerate().map(|(i, st)| (st.op, first_step + i as u64 + 1)).collect();
    let stuck: BTreeSet<u64> = a.stuck.iter().copied().collect();
    let refused: BTreeSet<u64> = a.refused.iter().copied().collect();
    #[allow(clippy::cast_precision_loss)]
    let height = rows.len() as f64 * ROW + 40.0;
    svg::figure(h, height, &format!("operations on key {}", key(&a.key)), |h| {
        for (w, i) in &row {
            #[allow(clippy::cast_precision_loss)]
            let y = 10.0 + *i as f64 * ROW;
            let label = w.map_or_else(|| "not in history".into(), |w| format!("worker {w}"));
            svg::text(h, 4.0, y + 14.0, "label", &label);
            svg::line(h, (LEFT, y + ROW - 2.0), (svg::WIDTH - 10.0, y + ROW - 2.0), "grid", None);
        }
        for o in &a.ops {
            #[allow(clippy::cast_precision_loss)]
            let y = 10.0 + row[&worker(o.id)] as f64 * ROW;
            let x0 = s.x(o.call);
            let x1 = s.x(o.ret.unwrap_or(s.span().1));
            let mut class = String::from("lin");
            if step.contains_key(&o.id) {
                class.push_str(" placed");
            }
            if stuck.contains(&o.id) || refused.contains(&o.id) {
                class.push_str(" stuck");
            }
            if o.ret.is_none() {
                class.push_str(" open");
            }
            let what = match (step.get(&o.id), stuck.contains(&o.id), refused.contains(&o.id)) {
                (Some(k), _, _) => format!("step {k}"),
                (None, true, _) => match a.decided_by {
                    Decided::Chain { .. } => "in the chain's proof".into(),
                    Decided::Search => "could not go next".into(),
                },
                (None, false, true) => "the model refuses it next".into(),
                (None, false, false) => "not in the partial linearization".into(),
            };
            let end = match (o.ret, o.optional) {
                (None, _) => "open to the end".to_string(),
                (Some(r), true) => format!("taking effect by {r}, if at all"),
                (Some(r), false) => format!("return {r}"),
            };
            let tip = format!(
                "{}: {} (call {}, {end}{}); {what}",
                op_name(o.id),
                o.op,
                o.call,
                if o.optional { ", outcome unknown" } else { "" }
            );
            h.el("g", &[], |h| {
                h.leaf("title", &[], &tip);
                let w = (x1 - x0).max(2.0);
                h.void(
                    "rect",
                    &[
                        ("x", &svg::num(x0)),
                        ("y", &svg::num(y + 2.0)),
                        ("width", &svg::num(w)),
                        ("height", &svg::num(ROW - 7.0)),
                        ("rx", "2"),
                        ("class", &class),
                    ],
                );
                if let Some(k) = step.get(&o.id) {
                    svg::text(h, x0 + 2.0, y + 13.0, "step", &k.to_string());
                } else if stuck.contains(&o.id) || refused.contains(&o.id) {
                    svg::text(h, x0 + 2.0, y + 13.0, "step", "✗");
                }
            });
        }
        #[allow(clippy::cast_precision_loss)]
        let y = 14.0 + rows.len() as f64 * ROW;
        svg::axis(h, &s, y, 0, |v| v.to_string());
    });
}
fn names(ids: &[u64]) -> String {
    ids.iter().map(|s| op_name(*s)).collect::<Vec<_>>().join(", ")
}
fn data(a: &Account, drawn: bool) -> Data {
    Data {
        key: key(&a.key),
        era: a.era,
        decided_by: a.decided_by,
        operations: a.ops.len(),
        omitted: a.omitted_ops,
        omitted_after: a.omitted_after,
        partial: a.partial_len,
        steps: a.steps.len(),
        stuck: a.stuck.clone(),
        refused: a.refused.clone(),
        drawn,
    }
}
fn says(a: &Account) -> String {
    match a.decided_by {
        Decided::Chain { earlier, later } => {
            format!(
                "No linearization, by the chain of the key's conditional writes (the search ran out \
             of its budget, so there is no partial linearization): {} returned before {} was \
             invoked, though the chain orders {} first.",
                op_name(later),
                op_name(earlier),
                op_name(earlier)
            )
        }
        Decided::Search => {
            let stuck = if a.stuck.is_empty() {
                "no operation is recorded as stuck".to_string()
            } else {
                format!("{} could not go next", names(&a.stuck))
            };
            let refused = if a.refused.is_empty() {
                String::new()
            } else {
                format!("; the model also refuses {} there", names(&a.refused))
            };
            format!(
                "No linearization: the longest partial one places {} operations, and {stuck}{refused}.",
                a.partial_len
            )
        }
    }
}
fn account(h: &mut Html, a: &Account, facts: &Facts, n: usize) -> Data {
    h.el("div", &[("id", &format!("linear-{n}"))], |h| {
        h.el("h3", &[], |h| {
            h.text("Key ");
            h.el("code", &[], |h| h.bytes(&a.key.0));
            if let Some(e) = a.era {
                h.text(&format!(", the view of era {e}"));
            }
        });
        h.leaf("p", &[], &says(a));
        note(
            h,
            "Green: placed, numbered by step; red: could not go next (or the chain's proof); \
             dashed: open to the end of the history.",
        );
        if a.omitted_ops > 0 || a.omitted_after > 0 {
            note(
                h,
                &format!(
                    "Not in the account: {} earlier operations of the view, and {} invoked after \
                     the search stuck (which it never reached).",
                    a.omitted_ops, a.omitted_after
                ),
            );
        }
        draw(h, a, facts);
        let desc: BTreeMap<u64, &str> = a.ops.iter().map(|o| (o.id, o.op.as_str())).collect();
        let first = a.partial_len.saturating_sub(a.steps.len() as u64);
        let mut rows: Vec<Vec<Cell>> = Vec::new();
        rows.push(vec![
            if first == 0 { "start".into() } else { format!("after step {first}").into() },
            "".into(),
            "".into(),
            a.before.join(" | ").into(),
        ]);
        for (i, st) in a.steps.iter().enumerate() {
            rows.push(vec![
                Cell::Num(first.saturating_add(i as u64 + 1)),
                op_name(st.op).into(),
                desc.get(&st.op).copied().unwrap_or("(not in the account)").into(),
                st.states.join(" | ").into(),
            ]);
        }
        let last =
            if a.decided_by == Decided::Search { "could not go next" } else { "chain's proof" };
        for s in &a.stuck {
            rows.push(vec![
                last.into(),
                op_name(*s).into(),
                desc.get(s).copied().unwrap_or("(not in the account)").into(),
                "".into(),
            ]);
        }
        for s in &a.refused {
            rows.push(vec![
                "refused next".into(),
                op_name(*s).into(),
                desc.get(s).copied().unwrap_or("(not in the account)").into(),
                "".into(),
            ]);
        }
        if first > 0 {
            note(
                h,
                &format!(
                    "The first {first} steps are not in the account; its last {} are.",
                    a.steps.len()
                ),
            );
        }
        table(h, &["step", "operation", "what it did", "states after"], &rows);
    });
    data(a, true)
}
impl Section for Linear {
    fn id(&self) -> &'static str {
        "linear"
    }
    fn title(&self) -> &'static str {
        "Linearizability"
    }
    fn build(&self, r: &Records, facts: &Facts) -> Option<Part> {
        let accounts: Vec<&Account> =
            r.result.as_ref()?.failures.iter().filter_map(|f| f.linear.as_deref()).collect();
        if accounts.is_empty() {
            return None;
        }
        let mut h = Html::new();
        let mut out: Vec<Data> = accounts
            .iter()
            .take(DRAWN)
            .enumerate()
            .map(|(n, a)| account(&mut h, a, facts, n))
            .collect();
        if accounts.len() > DRAWN {
            h.leaf("h3", &[], &format!("{} more keys", accounts.len() - DRAWN));
            let rows: Vec<Vec<Cell>> = accounts[DRAWN..]
                .iter()
                .map(|a| {
                    vec![
                        Cell::Bytes(a.key.0.clone()),
                        a.era.map_or_else(String::new, |e| e.to_string()).into(),
                        says(a).into(),
                    ]
                })
                .collect();
            table(&mut h, &["key", "era", "account"], &rows);
            note(
                &mut h,
                &format!(
                    "The first {DRAWN} keys are drawn; every account is whole in result.json."
                ),
            );
            out.extend(accounts[DRAWN..].iter().map(|a| data(a, false)));
        }
        Some(Part { data: crate::json(&out), body: h })
    }
}
