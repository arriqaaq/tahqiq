use super::model::{RegisterOp, RegisterOut};
use super::ops::{self, KeyOps};
use super::search::Op;
use crate::graph::Txns;
use history::Key;
use history::certificate::OpRef;
use std::collections::BTreeMap;
#[must_use]
pub fn view(k: &KeyOps, txns: &Txns, era: u32) -> Vec<Op<RegisterOp, RegisterOut>> {
    let mut out = Vec::new();
    for op in &k.ops {
        let Some(t) = txns.by_op(OpRef(op.id)) else { continue };
        let tx = txns.get(t);
        if tx.era > era || tx.lost_in.is_some_and(|w| w < era) {
            continue;
        }
        let undecided = tx.era < era && tx.unknown_in.is_some_and(|w| w < era);
        if !undecided {
            let survived = tx.era < era && op.output.is_none();
            match k.effects.get(&op.id).filter(|_| survived) {
                Some(e) => {
                    out.push(Op { output: Some(e.clone()), ..op.clone() });
                }
                None => out.push(op.clone()),
            }
            continue;
        }
        let changes_nothing =
            matches!(op.output, Some(RegisterOut::Read(_) | RegisterOut::Cas(false)))
                || op.input == RegisterOp::Read;
        if changes_nothing {
            continue;
        }
        out.push(Op { output: None, ..op.clone() });
    }
    ops::prune(&mut out, |v| k.named(v));
    out
}
#[must_use]
pub fn views(
    keys: &BTreeMap<Key, KeyOps>,
    txns: &Txns,
    era: u32,
) -> BTreeMap<Key, Vec<Op<RegisterOp, RegisterOut>>> {
    keys.iter().map(|(key, k)| (key.clone(), view(k, txns, era))).collect()
}
