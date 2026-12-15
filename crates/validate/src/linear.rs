use std::collections::{BTreeMap, BTreeSet, VecDeque};
pub type Value = u64;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegOp {
    Read { saw: Option<Value> },
    Write(Value),
    Delete,
    Cas { expected: Option<Value>, new: Option<Value>, applied: bool },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Returned(u64),
    Unknown { deadline: Option<u64> },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinOp {
    pub id: u64,
    pub call: u64,
    pub end: End,
    pub op: RegOp,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Linearizable(Vec<u64>),
    NotLinearizable,
    Unknown,
}
pub fn order_valid(ops: &[LinOp], order: &[u64]) -> Result<(), String> {
    let by_id: BTreeMap<u64, usize> = ops.iter().enumerate().map(|(i, o)| (o.id, i)).collect();
    let mut placed = BTreeSet::new();
    let mut latest_call: Option<(u64, u64)> = None;
    let mut v: Option<Value> = None;
    for &id in order {
        let Some(&i) = by_id.get(&id) else { return Err(format!("{id} is no operation's id")) };
        if !placed.insert(id) {
            return Err(format!("operation {id} is placed twice"));
        }
        let o = &ops[i];
        let ended = match o.end {
            End::Returned(t) => Some(t),
            End::Unknown { deadline } => deadline,
        };
        if let (Some(end), Some((call, by))) = (ended, latest_call)
            && end < call
        {
            return Err(format!(
                "operation {id} ended at {end}, before operation {by}, placed before it, was \
                 invoked at {call}"
            ));
        }
        if latest_call.is_none_or(|(c, _)| o.call > c) {
            latest_call = Some((o.call, id));
        }
        v = apply(v, o).ok_or_else(|| {
            format!("operation {id} ({:?}) is not what the register allows after {v:?}", o.op)
        })?;
    }
    if let Some(o) =
        ops.iter().find(|o| matches!(o.end, End::Returned(_)) && !placed.contains(&o.id))
    {
        return Err(format!("operation {} returned but is not placed", o.id));
    }
    Ok(())
}
fn apply(v: Option<Value>, o: &LinOp) -> Option<Option<Value>> {
    let known = matches!(o.end, End::Returned(_));
    match &o.op {
        RegOp::Read { saw } => (*saw == v).then_some(v),
        RegOp::Write(x) => Some(Some(*x)),
        RegOp::Delete => Some(None),
        RegOp::Cas { expected, new, applied } => {
            let holds = *expected == v;
            if !known {
                return Some(if holds { *new } else { v });
            }
            match (holds, applied) {
                (true, true) => Some(*new),
                (false, false) => Some(v),
                _ => None,
            }
        }
    }
}
type Config = (Option<Value>, BTreeSet<usize>);
type Group = Vec<(BTreeSet<usize>, Config, Vec<u64>)>;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Ev {
    Call,
    Force,
}
fn subsume(configs: BTreeMap<Config, Vec<u64>>, ops: &[LinOp]) -> BTreeMap<Config, Vec<u64>> {
    let optional = |i: &usize| matches!(ops[*i].end, End::Unknown { .. });
    let mut groups: BTreeMap<Config, Group> = BTreeMap::new();
    for (c, order) in configs {
        let must: BTreeSet<usize> = c.1.iter().copied().filter(|i| !optional(i)).collect();
        let may: BTreeSet<usize> = c.1.iter().copied().filter(optional).collect();
        groups.entry((c.0, must)).or_default().push((may, c, order));
    }
    let mut out = BTreeMap::new();
    for (_, members) in groups {
        for (k, (may, c, order)) in members.iter().enumerate() {
            let dominated = members.iter().enumerate().any(|(j, (other, _, _))| {
                j != k && may.is_subset(other) && (may != other || j < k)
            });
            if !dominated {
                out.insert(c.clone(), order.clone());
            }
        }
    }
    out
}
#[must_use]
pub fn register_linearizable(ops: &[LinOp], budget: u64) -> Answer {
    let mut events: Vec<(u64, Ev, usize)> = Vec::new();
    for (i, o) in ops.iter().enumerate() {
        events.push((o.call, Ev::Call, i));
        match o.end {
            End::Returned(t) | End::Unknown { deadline: Some(t) } => {
                events.push((t, Ev::Force, i));
            }
            End::Unknown { deadline: None } => {}
        }
    }
    events.sort_unstable();
    let mut configs: BTreeMap<Config, Vec<u64>> = BTreeMap::new();
    configs.insert((None, BTreeSet::new()), Vec::new());
    let mut steps = 0u64;
    for (_, ev, i) in events {
        match ev {
            Ev::Call => {
                configs = configs
                    .into_iter()
                    .map(|((v, mut p), order)| {
                        p.insert(i);
                        ((v, p), order)
                    })
                    .collect();
            }
            Ev::Force => {
                let optional = matches!(ops[i].end, End::Unknown { .. });
                let mut next: BTreeMap<Config, Vec<u64>> = BTreeMap::new();
                for (c, order) in configs {
                    let mut seen: BTreeSet<Config> = BTreeSet::new();
                    let mut queue: VecDeque<(Config, Vec<u64>)> = VecDeque::new();
                    seen.insert(c.clone());
                    queue.push_back((c, order));
                    while let Some(((v, p), order)) = queue.pop_front() {
                        steps += 1;
                        if steps > budget {
                            return Answer::Unknown;
                        }
                        if !p.contains(&i) {
                            next.entry((v, p.clone())).or_insert_with(|| order.clone());
                            continue;
                        }
                        if optional {
                            let mut q = p.clone();
                            q.remove(&i);
                            next.entry((v, q)).or_insert_with(|| order.clone());
                        }
                        for &j in &p {
                            let Some(w) = apply(v, &ops[j]) else { continue };
                            let mut q = p.clone();
                            q.remove(&j);
                            let c2 = (w, q);
                            if seen.insert(c2.clone()) {
                                let mut o2 = order.clone();
                                o2.push(ops[j].id);
                                queue.push_back((c2, o2));
                            }
                        }
                    }
                }
                configs = subsume(next, ops);
                if configs.is_empty() {
                    return Answer::NotLinearizable;
                }
            }
        }
    }
    match configs.into_values().next() {
        Some(order) => Answer::Linearizable(order),
        None => Answer::NotLinearizable,
    }
}
