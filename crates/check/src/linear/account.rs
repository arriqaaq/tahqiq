use super::model::Model;
use super::search::Op;
use history::Key;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
pub const OPS: usize = 256;
pub const STEPS: usize = 128;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "by")]
pub enum Decided {
    #[default]
    Search,
    Chain {
        earlier: u64,
        later: u64,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountOp {
    pub id: u64,
    pub call: u64,
    pub ret: Option<u64>,
    pub op: String,
    pub optional: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub op: u64,
    pub states: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub key: Key,
    pub era: Option<u32>,
    pub ops: Vec<AccountOp>,
    pub omitted_ops: u64,
    pub partial_len: u64,
    pub before: Vec<String>,
    pub steps: Vec<Step>,
    pub stuck: Vec<u64>,
    #[serde(default)]
    pub decided_by: Decided,
    #[serde(default)]
    pub refused: Vec<u64>,
    #[serde(default)]
    pub omitted_after: u64,
}
fn states_at_end<M: Model>(
    model: &M,
    ops: &[Op<M::Input, M::Output>],
    partial: &[u64],
) -> BTreeSet<M::State> {
    let by_id: BTreeMap<u64, &Op<M::Input, M::Output>> = ops.iter().map(|o| (o.id, o)).collect();
    let mut states: BTreeSet<M::State> = model.init().into_iter().collect();
    for id in partial {
        let mut next = BTreeSet::new();
        if let Some(op) = by_id.get(id) {
            for s in &states {
                next.extend(model.step(s, &op.input, op.output.as_ref()));
            }
        }
        states = next;
    }
    states
}
pub fn states_along<M: Model>(
    model: &M,
    ops: &[Op<M::Input, M::Output>],
    partial: &[u64],
) -> (Vec<String>, Vec<Vec<String>>) {
    let by_id: BTreeMap<u64, &Op<M::Input, M::Output>> = ops.iter().map(|o| (o.id, o)).collect();
    let mut states: BTreeSet<M::State> = model.init().into_iter().collect();
    let show = |s: &BTreeSet<M::State>| s.iter().map(|x| model.show(x)).collect::<Vec<_>>();
    let initial = show(&states);
    let mut out = Vec::with_capacity(partial.len());
    for id in partial {
        let mut next = BTreeSet::new();
        if let Some(op) = by_id.get(id) {
            for s in &states {
                next.extend(model.step(s, &op.input, op.output.as_ref()));
            }
        }
        states = next;
        out.push(show(&states));
    }
    (initial, out)
}
pub fn account<M: Model>(
    model: &M,
    key: &Key,
    era: Option<u32>,
    ops: &[Op<M::Input, M::Output>],
    partial: &[u64],
    stuck: &[u64],
    decided_by: Decided,
) -> Account {
    let (initial, after) = states_along(model, ops, partial);
    let first_kept = partial.len().saturating_sub(STEPS);
    let before = if first_kept == 0 { initial } else { after[first_kept - 1].clone() };
    let steps: Vec<Step> = partial[first_kept..]
        .iter()
        .zip(&after[first_kept..])
        .map(|(&op, states)| Step { op, states: states.clone() })
        .collect();
    let mut named: BTreeSet<u64> =
        steps.iter().map(|s| s.op).chain(stuck.iter().copied()).collect();
    if let Decided::Chain { earlier, later } = decided_by {
        named.extend([earlier, later]);
    }
    let limit = stuck
        .first()
        .and_then(|s| ops.iter().find(|o| o.id == *s))
        .and_then(|o| o.ret)
        .unwrap_or(u64::MAX);
    let mut window: Vec<&Op<M::Input, M::Output>> =
        ops.iter().filter(|o| o.call <= limit || named.contains(&o.id)).collect();
    window.sort_by_key(|o| (o.call, o.id));
    let omitted_after = (ops.len() - window.len()) as u64;
    let latest = window.len().saturating_sub(OPS);
    let kept: Vec<&Op<M::Input, M::Output>> = window
        .iter()
        .enumerate()
        .filter(|(i, o)| *i >= latest || named.contains(&o.id))
        .map(|(_, o)| *o)
        .collect();
    let omitted_ops = (window.len() - kept.len()) as u64;
    let refused: Vec<u64> = if decided_by == Decided::Search {
        let placed: BTreeSet<u64> = partial.iter().copied().collect();
        let states = states_at_end(model, ops, partial);
        kept.iter()
            .filter(|o| {
                o.call <= limit
                    && o.ret.is_none_or(|r| r >= limit)
                    && !placed.contains(&o.id)
                    && !stuck.contains(&o.id)
                    && states.iter().all(|s| model.step(s, &o.input, o.output.as_ref()).is_empty())
            })
            .map(|o| o.id)
            .collect()
    } else {
        Vec::new()
    };
    Account {
        key: key.clone(),
        era,
        ops: kept
            .into_iter()
            .map(|o| AccountOp {
                id: o.id,
                call: o.call,
                ret: o.ret,
                op: model.describe(&o.input, o.output.as_ref()),
                optional: o.optional(),
            })
            .collect(),
        omitted_ops,
        partial_len: partial.len() as u64,
        before,
        steps,
        stuck: stuck.to_vec(),
        decided_by,
        refused,
        omitted_after,
    }
}
