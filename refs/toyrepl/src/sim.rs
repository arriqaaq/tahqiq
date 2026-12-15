use crate::core::{
    Action, Change, Cmd, Defects, Hard, Id, Msg, Node, ReqId, Request, Response, Timing,
};
use random::{Choices, Stream};
use std::collections::{BTreeMap, BTreeSet};
fn chance(rng: &mut Choices, per_thousand: u64) -> bool {
    rng.chance(f64::from(u32::try_from(per_thousand).unwrap_or(u32::MAX)) / 1000.0)
}
#[derive(Debug, Clone, Copy)]
pub struct Faults {
    pub loss: u64,
    pub duplicate: u64,
    pub crash: u64,
    pub partition: u64,
    pub wall_back: u64,
    pub change: u64,
}
#[derive(Debug, Clone)]
struct Op {
    key: String,
    write: Option<(String, Option<u64>)>,
    invoked: u64,
    completed: Option<(u64, Response)>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub acked: u64,
    pub reads: u64,
    pub compared: u64,
    pub elections: u64,
    pub crashes: u64,
    pub changes: u64,
}
impl std::ops::AddAssign for Stats {
    fn add_assign(&mut self, o: Stats) {
        self.acked += o.acked;
        self.reads += o.reads;
        self.compared += o.compared;
        self.elections += o.elections;
        self.crashes += o.crashes;
        self.changes += o.changes;
    }
}
pub struct Cluster {
    nodes: BTreeMap<Id, Option<Node>>,
    launched: BTreeMap<Id, BTreeMap<Id, String>>,
    changing: BTreeSet<ReqId>,
    hard: BTreeMap<Id, Hard>,
    clock: BTreeMap<Id, u64>,
    wall_offset: BTreeMap<Id, u64>,
    inflight: Vec<(Id, Id, Msg)>,
    cut: BTreeSet<(Id, Id)>,
    timing: Timing,
    defects: Defects,
    step: u64,
    ops: BTreeMap<ReqId, Op>,
    sent: BTreeMap<ReqId, Id>,
    next_req: ReqId,
    primaries: BTreeMap<u64, BTreeSet<Id>>,
    pub violations: Vec<String>,
    pub stats: Stats,
}
const KEYS: [&str; 2] = ["x", "y"];
const SETTLE: u64 = 4000;
impl Cluster {
    #[must_use]
    pub fn new(n: u32, defects: Defects) -> Cluster {
        let timing = Timing { heartbeat: 3, election: 10, stagger: 2 };
        let members: Vec<Id> = (0..n).collect();
        let config: BTreeMap<Id, String> = members.iter().map(|&i| (i, String::new())).collect();
        let mut nodes = BTreeMap::new();
        for &i in &members {
            nodes.insert(i, Some(Node::new(i, &config, Hard::default(), timing, 0, defects)));
        }
        Cluster {
            launched: members.iter().map(|&i| (i, config.clone())).collect(),
            changing: BTreeSet::new(),
            hard: members.iter().map(|&i| (i, Hard::default())).collect(),
            clock: members.iter().map(|&i| (i, 0)).collect(),
            wall_offset: members.iter().map(|&i| (i, 1_000_000)).collect(),
            nodes,
            inflight: Vec::new(),
            cut: BTreeSet::new(),
            timing,
            defects,
            step: 0,
            ops: BTreeMap::new(),
            sent: BTreeMap::new(),
            next_req: 1,
            primaries: BTreeMap::new(),
            violations: Vec::new(),
            stats: Stats::default(),
        }
    }
    fn members(&self) -> Vec<Id> {
        self.nodes.keys().copied().collect()
    }
    fn act(&mut self, at: Id, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::PersistHard { term, voted_for } => {
                    let h = self.hard.entry(at).or_default();
                    h.term = term;
                    h.voted_for = voted_for;
                }
                Action::PersistLog { after, entries } => {
                    let h = self.hard.entry(at).or_default();
                    h.log.truncate(usize::try_from(after).unwrap_or(usize::MAX));
                    h.log.extend(entries);
                }
                Action::Send { to, msg } => self.inflight.push((at, to, msg)),
                Action::Reply { req, response } if self.changing.contains(&req) => {
                    self.changing.remove(&req);
                    if response == Response::Done {
                        self.stats.changes += 1;
                    }
                }
                Action::Reply { req, response } => {
                    let step = self.step;
                    if let Some(op) = self.ops.get_mut(&req)
                        && op.completed.is_none()
                    {
                        op.completed = Some((step, response));
                    }
                }
                Action::Primary { term, primary: Some(p) } if p == at => {
                    let ps = self.primaries.entry(term).or_default();
                    ps.insert(at);
                    if ps.len() > 1 {
                        self.violations.push(format!("two primaries in term {term}: {ps:?}"));
                    }
                }
                Action::Primary { .. } | Action::Members { .. } => {}
            }
        }
    }
    fn wall(&self, i: Id) -> u64 {
        self.clock[&i] + self.wall_offset[&i]
    }
    pub fn step(&mut self, rng: &mut Choices, f: Faults) {
        self.step += 1;
        let members = self.members();
        let pick = |rng: &mut Choices| *rng.pick(&members);
        match rng.choose(10) {
            0..=4 if !self.inflight.is_empty() => {
                let k = usize::try_from(rng.choose(self.inflight.len() as u64)).unwrap_or(0);
                let (from, to, msg) = if chance(rng, f.duplicate) {
                    self.inflight[k].clone()
                } else {
                    self.inflight.swap_remove(k)
                };
                if chance(rng, f.loss) || self.cut.contains(&(from, to)) {
                    return;
                }
                let now = self.clock[&to];
                let wall = self.wall(to);
                if let Some(Some(node)) = self.nodes.get_mut(&to) {
                    let mut out = Vec::new();
                    node.set_wall(wall);
                    node.receive(now, from, msg, &mut out);
                    self.act(to, out);
                }
            }
            5 | 6 => {
                let i = pick(rng);
                if let Some(c) = self.clock.get_mut(&i) {
                    *c += 1 + rng.choose(3);
                }
                let (now, wall) = (self.clock[&i], self.wall(i));
                if let Some(Some(node)) = self.nodes.get_mut(&i) {
                    let mut out = Vec::new();
                    node.set_wall(wall);
                    node.tick(now, &mut out);
                    self.act(i, out);
                }
                if chance(rng, f.wall_back)
                    && let Some(o) = self.wall_offset.get_mut(&i)
                {
                    *o = o.saturating_sub(30);
                }
            }
            7 => {
                let i = pick(rng);
                let key = rng.pick(&KEYS).to_string();
                let req = self.next_req;
                self.next_req += 1;
                let (request, write) = if chance(rng, 500) {
                    let value = format!("v{req}");
                    if chance(rng, 300) {
                        let earlier = if req > 1 && chance(rng, 700) {
                            Some(rng.choose(req - 1) + 1)
                        } else {
                            None
                        };
                        let expected = earlier.map(|e| format!("v{e}"));
                        (
                            Request::Write(Cmd::Cas {
                                key: key.clone(),
                                expected,
                                value: Some(value.clone()),
                            }),
                            Some((value, earlier)),
                        )
                    } else {
                        (
                            Request::Write(Cmd::Put { key: key.clone(), value: value.clone() }),
                            Some((value, None)),
                        )
                    }
                } else {
                    (Request::Get { key: key.clone() }, None)
                };
                self.ops.insert(req, Op { key, write, invoked: self.step, completed: None });
                self.sent.insert(req, i);
                let (now, wall) = (self.clock[&i], self.wall(i));
                if let Some(Some(node)) = self.nodes.get_mut(&i) {
                    let mut out = Vec::new();
                    node.set_wall(wall);
                    node.request(now, req, request, &mut out);
                    self.act(i, out);
                }
            }
            8 if chance(rng, f.crash) => {
                let i = pick(rng);
                let hard = self.hard.get(&i).cloned().unwrap_or_default();
                let now = self.clock[&i];
                let launched = self.launched[&i].clone();
                self.nodes
                    .insert(i, Some(Node::new(i, &launched, hard, self.timing, now, self.defects)));
                self.stats.crashes += 1;
                self.inflight.retain(|(_, to, _)| *to != i);
            }
            9 if f.change > 0 && chance(rng, f.change) => self.change(rng),
            9 if chance(rng, f.partition) => {
                let (a, b) = (pick(rng), pick(rng));
                if a != b && !self.cut.remove(&(a, b)) {
                    self.cut.insert((a, b));
                    self.cut.insert((b, a));
                } else {
                    self.cut.remove(&(b, a));
                }
            }
            _ => {}
        }
    }
    fn change(&mut self, rng: &mut Choices) {
        let Some(p) = self.nodes.values().flatten().find(|n| n.is_primary()).map(|n| n.id) else {
            return;
        };
        let config = self.nodes[&p].as_ref().map(|n| n.members().clone()).unwrap_or_default();
        let (change, fresh) = if config.len() > 3 || (config.len() > 1 && chance(rng, 300)) {
            let ids: Vec<Id> = config.keys().copied().collect();
            (Change::Remove { id: *rng.pick(&ids) }, None)
        } else {
            let id = self.nodes.keys().max().map_or(0, |m| m + 1);
            let mut launched = config.clone();
            launched.insert(id, String::new());
            (Change::Add { id, addr: String::new() }, Some((id, launched)))
        };
        let req = self.next_req;
        self.next_req += 1;
        self.changing.insert(req);
        let (now, wall) = (self.clock[&p], self.wall(p));
        let Some(Some(node)) = self.nodes.get_mut(&p) else { return };
        let mut out = Vec::new();
        node.set_wall(wall);
        node.request(now, req, Request::Change(change), &mut out);
        let refused = out.iter().any(|a| {
            matches!(
                a, Action::Reply { req : r, response } if * r == req && * response !=
                Response::Done
            )
        });
        if let Some((id, launched)) = fresh
            && !refused
        {
            let node = Node::new(id, &launched, Hard::default(), self.timing, now, self.defects);
            self.nodes.insert(id, Some(node));
            self.launched.insert(id, launched);
            self.hard.insert(id, Hard::default());
            self.clock.insert(id, now);
            self.wall_offset.insert(id, 1_000_000);
        }
        self.act(p, out);
    }
    pub fn settle(&mut self, rng: &mut Choices) {
        self.cut.clear();
        let calm =
            Faults { loss: 0, duplicate: 0, crash: 0, partition: 0, wall_back: 0, change: 0 };
        for _ in 0..SETTLE {
            self.step(rng, calm);
        }
    }
    pub fn check(&mut self) {
        let live: Vec<&Node> = self.nodes.values().flatten().collect();
        for a in &live {
            for b in &live {
                let n = a.commit_index().min(b.commit_index()) as usize;
                if a.hard().log[..n] != b.hard().log[..n] {
                    self.violations
                        .push(format!("nodes {} and {} commit different logs", a.id, b.id));
                }
            }
        }
        self.stats.elections = self.primaries.len() as u64;
        let Some(best) = live.iter().max_by_key(|n| n.commit_index()) else { return };
        let committed = &best.hard().log[..best.commit_index() as usize];
        let mut index_of: BTreeMap<String, usize> = BTreeMap::new();
        for (i, e) in committed.iter().enumerate() {
            match &e.cmd {
                Cmd::Put { value, .. } | Cmd::Cas { value: Some(value), .. } => {
                    index_of.insert(value.clone(), i + 1);
                }
                _ => {}
            }
        }
        for (req, op) in &self.ops {
            let Some((done_at, response)) = &op.completed else { continue };
            if let (Some((value, _)), Response::Done) = (&op.write, response) {
                self.stats.acked += 1;
                if !index_of.contains_key(value) {
                    self.violations
                        .push(format!("request {req}: the acknowledged write of {value} is lost"));
                }
            }
            if let (None, Response::Value { value }) = (&op.write, response) {
                self.stats.reads += 1;
                let read_index = match value {
                    Some(v) => match index_of.get(v) {
                        Some(&i) => i,
                        None => {
                            self.violations.push(format!(
                                "request {req} read {v}, which no committed write gave"
                            ));
                            continue;
                        }
                    },
                    None => 0,
                };
                for other in self.ops.values() {
                    let Some((w, _)) = &other.write else { continue };
                    let Some((wdone, Response::Done)) = &other.completed else { continue };
                    if other.key != op.key || *wdone >= op.invoked {
                        continue;
                    }
                    let Some(&wi) = index_of.get(w) else { continue };
                    self.stats.compared += 1;
                    if wi > read_index {
                        self.violations
                            .push(
                                format!(
                                    "request {req} (read of {}, invoked at {}, answered at {done_at}) missed {w}, acknowledged at {wdone}",
                                    op.key, op.invoked
                                ),
                            );
                    }
                }
            }
        }
    }
}
pub fn explore(
    n: u32,
    defects: Defects,
    f: Faults,
    schedules: u64,
    steps: u64,
    seed: u64,
) -> Result<Stats, (u64, Vec<String>)> {
    let mut total = Stats::default();
    for s in 0..schedules {
        let seed = seed.wrapping_add(s);
        let mut rng = Choices::live(Stream::root(seed).fork("toyrepl/sim"));
        let mut c = Cluster::new(n, defects);
        for _ in 0..steps {
            c.step(&mut rng, f);
        }
        c.settle(&mut rng);
        c.check();
        if !c.violations.is_empty() {
            return Err((seed, c.violations));
        }
        total += c.stats;
    }
    Ok(total)
}
