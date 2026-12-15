use super::model::{RegisterOp, RegisterOut, Vid};
use super::search::Op;
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Linearizable(Vec<u64>),
    Violated { earlier: u64, later: u64 },
}
#[must_use]
pub fn decide(ops: &[Op<RegisterOp, RegisterOut>]) -> Option<Decision> {
    let mut by_expected: BTreeMap<Option<Vid>, usize> = BTreeMap::new();
    for (i, op) in ops.iter().enumerate() {
        match (&op.input, &op.output) {
            (RegisterOp::Read, Some(RegisterOut::Read(_))) => {}
            (RegisterOp::Cas { expected, new: Some(_) }, Some(RegisterOut::Cas(true)) | None) => {
                if by_expected.insert(*expected, i).is_some() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    let mut place: BTreeMap<Option<Vid>, u64> = BTreeMap::from([(None, 0)]);
    let mut chain: Vec<usize> = Vec::new();
    let mut at: Option<Vid> = None;
    while let Some(&w) = by_expected.get(&at) {
        if chain.len() == by_expected.len() {
            return None;
        }
        let RegisterOp::Cas { new: Some(v), .. } = ops[w].input else { unreachable!() };
        chain.push(w);
        place.insert(Some(v), 2 * chain.len() as u64);
        at = Some(v);
    }
    if chain.len() != by_expected.len() {
        return None;
    }
    let mut shown: BTreeSet<Vid> = BTreeSet::new();
    for op in ops {
        if let Some(RegisterOut::Read(Some(v))) = &op.output {
            shown.insert(*v);
        }
    }
    for &w in chain.iter().rev() {
        let RegisterOp::Cas { expected, new: Some(v) } = ops[w].input else { unreachable!() };
        if (ops[w].output.is_some() || shown.contains(&v))
            && let Some(e) = expected
        {
            shown.insert(e);
        }
    }
    let mut placed: Vec<(u64, u64, &Op<RegisterOp, RegisterOut>)> = Vec::with_capacity(ops.len());
    for (n, &w) in chain.iter().enumerate() {
        let RegisterOp::Cas { new: Some(v), .. } = ops[w].input else { unreachable!() };
        if ops[w].output.is_none() && !shown.contains(&v) {
            return None;
        }
        placed.push((2 * n as u64 + 1, ops[w].call, &ops[w]));
    }
    for op in ops {
        if let Some(RegisterOut::Read(v)) = &op.output {
            placed.push((*place.get(v)?, op.call, op));
        }
    }
    placed.sort_by_key(|&(p, call, op)| (p, call, op.id));
    let mut latest: Option<(u64, u64)> = None;
    let mut i = 0;
    while i < placed.len() {
        let p = placed[i].0;
        let j = i + placed[i..].iter().take_while(|x| x.0 == p).count();
        for &(_, _, op) in &placed[i..j] {
            if let (Some((call, earlier)), Some(ret)) = (latest, op.ret)
                && ret < call
            {
                return Some(Decision::Violated { earlier, later: op.id });
            }
        }
        for &(_, call, op) in &placed[i..j] {
            if latest.is_none_or(|(c, _)| call > c) {
                latest = Some((call, op.id));
            }
        }
        i = j;
    }
    Some(Decision::Linearizable(placed.iter().map(|x| x.2.id).collect()))
}
