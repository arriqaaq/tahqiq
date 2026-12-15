use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
pub type Id = u32;
pub const APPEND_BATCH: usize = 256;
pub type ReqId = u64;
pub type Nanos = u64;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cmd {
    Noop,
    Put { key: String, value: String },
    Cas { key: String, expected: Option<String>, value: Option<String> },
    Delete { key: String },
    Config { members: BTreeMap<Id, String> },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    Add { id: Id, addr: String },
    Remove { id: Id },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub term: u64,
    pub cmd: Cmd,
    pub req: Option<(Id, ReqId)>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Msg {
    Vote {
        term: u64,
        last_index: u64,
        last_term: u64,
    },
    VoteReply {
        term: u64,
        granted: bool,
    },
    Append {
        term: u64,
        prev_index: u64,
        prev_term: u64,
        entries: Vec<Entry>,
        commit: u64,
        probe: u64,
    },
    AppendReply {
        term: u64,
        ok: bool,
        match_index: u64,
        probe: u64,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Get { key: String },
    Write(Cmd),
    Change(Change),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Value { value: Option<String> },
    Done,
    Mismatch { actual: Option<String> },
    NotPrimary { hint: Option<Id> },
    Unknown,
    Busy,
    Refused { why: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Hard {
    pub term: u64,
    pub voted_for: Option<Id>,
    pub log: Vec<Entry>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    PersistHard { term: u64, voted_for: Option<Id> },
    PersistLog { after: u64, entries: Vec<Entry> },
    Send { to: Id, msg: Msg },
    Reply { req: ReqId, response: Response },
    Members { members: BTreeMap<Id, String> },
    Primary { term: u64, primary: Option<Id> },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Defects {
    pub ack_before_replicate: bool,
    pub read_from_follower: bool,
    pub lease_ignores_clock: bool,
    pub accept_gap: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
enum Role {
    Follower { primary: Option<Id> },
    Candidate { votes: BTreeSet<Id> },
    Primary(Leading),
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct Leading {
    next: BTreeMap<Id, u64>,
    matched: BTreeMap<Id, u64>,
    writes: BTreeMap<u64, ReqId>,
    reads: BTreeMap<u64, (u64, Vec<(ReqId, String)>)>,
    acks: BTreeMap<u64, BTreeSet<Id>>,
    next_probe: u64,
    ready: BTreeMap<u64, Vec<(ReqId, String)>>,
    lease_from: Option<Nanos>,
    sent_at: BTreeMap<u64, Nanos>,
    noop: u64,
}
#[derive(Debug, Clone)]
pub struct Node {
    pub id: Id,
    launched: BTreeMap<Id, String>,
    members: BTreeMap<Id, String>,
    peers: Vec<Id>,
    hard: Hard,
    commit: u64,
    applied: u64,
    state: BTreeMap<String, String>,
    role: Role,
    heard: Nanos,
    timeout: Nanos,
    heartbeat: Nanos,
    last_beat: Nanos,
    defects: Defects,
    wall: Nanos,
}
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub heartbeat: Nanos,
    pub election: Nanos,
    pub stagger: Nanos,
}
fn last(log: &[Entry]) -> (u64, u64) {
    (log.len() as u64, log.last().map_or(0, |e| e.term))
}
impl Node {
    pub fn new(
        id: Id,
        members: &BTreeMap<Id, String>,
        hard: Hard,
        timing: Timing,
        now: Nanos,
        defects: Defects,
    ) -> Node {
        let mut node = Node {
            id,
            launched: members.clone(),
            members: BTreeMap::new(),
            peers: Vec::new(),
            hard,
            commit: 0,
            applied: 0,
            state: BTreeMap::new(),
            role: Role::Follower { primary: None },
            heard: now,
            timeout: timing.election + u64::from(id) * timing.stagger,
            heartbeat: timing.heartbeat,
            last_beat: now,
            defects,
            wall: 0,
        };
        node.reconfigure(&mut Vec::new());
        node
    }
    pub fn members(&self) -> &BTreeMap<Id, String> {
        &self.members
    }
    fn latest_config(&self) -> (u64, BTreeMap<Id, String>) {
        self.hard
            .log
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, e)| match &e.cmd {
                Cmd::Config { members } => Some((i as u64 + 1, members.clone())),
                _ => None,
            })
            .unwrap_or_else(|| (0, self.launched.clone()))
    }
    fn reconfigure(&mut self, out: &mut Vec<Action>) {
        let (_, members) = self.latest_config();
        if members == self.members {
            return;
        }
        self.peers = members.keys().copied().filter(|&m| m != self.id).collect();
        let last_index = self.hard.log.len() as u64;
        if let Role::Primary(l) = &mut self.role {
            l.next.retain(|p, _| members.contains_key(p));
            l.matched.retain(|p, _| members.contains_key(p));
            for &p in &self.peers {
                l.next.entry(p).or_insert(last_index + 1);
                l.matched.entry(p).or_insert(0);
            }
        }
        self.members = members.clone();
        out.push(Action::Members { members });
    }
    fn may_stand(&self) -> bool {
        self.member(self.id) || self.latest_config().0 > self.commit
    }
    fn member(&self, who: Id) -> bool {
        self.members.contains_key(&who)
    }
    pub fn set_wall(&mut self, wall: Nanos) {
        self.wall = wall;
    }
    pub fn hard(&self) -> &Hard {
        &self.hard
    }
    pub fn term(&self) -> u64 {
        self.hard.term
    }
    pub fn is_primary(&self) -> bool {
        matches!(self.role, Role::Primary(_))
    }
    pub fn primary(&self) -> Option<Id> {
        match &self.role {
            Role::Primary(_) => Some(self.id),
            Role::Follower { primary } => *primary,
            Role::Candidate { .. } => None,
        }
    }
    pub fn commit_index(&self) -> u64 {
        self.commit
    }
    pub fn applied_state(&self) -> &BTreeMap<String, String> {
        &self.state
    }
    fn majority(&self) -> usize {
        self.members.len() / 2 + 1
    }
    fn entry_term(&self, index: u64) -> u64 {
        if index == 0 { 0 } else { self.hard.log.get(index as usize - 1).map_or(0, |e| e.term) }
    }
    fn step_down(&mut self, term: u64, out: &mut Vec<Action>) {
        if term > self.hard.term {
            self.hard.term = term;
            self.hard.voted_for = None;
            out.push(Action::PersistHard { term, voted_for: None });
        }
        if let Role::Primary(l) =
            std::mem::replace(&mut self.role, Role::Follower { primary: None })
        {
            for (_, req) in l.writes {
                out.push(Action::Reply { req, response: Response::Unknown });
            }
            for (_, (_, reads)) in l.reads.into_iter() {
                for (req, _) in reads {
                    out.push(Action::Reply { req, response: Response::Unknown });
                }
            }
            for (_, reads) in l.ready {
                for (req, _) in reads {
                    out.push(Action::Reply { req, response: Response::Unknown });
                }
            }
            out.push(Action::Primary { term: self.hard.term, primary: None });
        } else if matches!(self.role, Role::Candidate { .. }) {
            self.role = Role::Follower { primary: None };
        }
    }
    pub fn tick(&mut self, now: Nanos, out: &mut Vec<Action>) {
        match &self.role {
            Role::Primary(_) => {
                if now.saturating_sub(self.last_beat) >= self.heartbeat {
                    self.last_beat = now;
                    self.broadcast(now, true, out);
                }
            }
            _ => {
                if now.saturating_sub(self.heard) >= self.timeout && self.may_stand() {
                    self.stand(now, out);
                }
            }
        }
    }
    fn stand(&mut self, now: Nanos, out: &mut Vec<Action>) {
        self.hard.term += 1;
        self.hard.voted_for = Some(self.id);
        self.heard = now;
        out.push(Action::PersistHard { term: self.hard.term, voted_for: Some(self.id) });
        let mut votes = BTreeSet::new();
        votes.insert(self.id);
        self.role = Role::Candidate { votes };
        let (last_index, last_term) = last(&self.hard.log);
        for &p in &self.peers {
            out.push(Action::Send {
                to: p,
                msg: Msg::Vote { term: self.hard.term, last_index, last_term },
            });
        }
        self.maybe_win(now, out);
    }
    fn maybe_win(&mut self, now: Nanos, out: &mut Vec<Action>) {
        let Role::Candidate { votes } = &self.role else { return };
        if votes.iter().filter(|v| self.members.contains_key(v)).count() < self.majority() {
            return;
        }
        let (last_index, _) = last(&self.hard.log);
        let next = self.peers.iter().map(|&p| (p, last_index + 1)).collect();
        let matched = self.peers.iter().map(|&p| (p, 0)).collect();
        self.role = Role::Primary(Leading {
            next,
            matched,
            writes: BTreeMap::new(),
            reads: BTreeMap::new(),
            acks: BTreeMap::new(),
            next_probe: 1,
            ready: BTreeMap::new(),
            lease_from: None,
            sent_at: BTreeMap::new(),
            noop: 0,
        });
        out.push(Action::Primary { term: self.hard.term, primary: Some(self.id) });
        let noop = self.append(Cmd::Noop, None, out);
        if let Role::Primary(l) = &mut self.role {
            l.noop = noop;
        }
        self.last_beat = now;
        self.broadcast(now, true, out);
    }
    fn append(&mut self, cmd: Cmd, req: Option<ReqId>, out: &mut Vec<Action>) -> u64 {
        let config = matches!(cmd, Cmd::Config { .. });
        let entry = Entry { term: self.hard.term, cmd, req: req.map(|r| (self.id, r)) };
        let after = self.hard.log.len() as u64;
        self.hard.log.push(entry.clone());
        out.push(Action::PersistLog { after, entries: vec![entry] });
        if config {
            self.reconfigure(out);
        }
        after + 1
    }
    fn ships(&self, tick: bool) -> bool {
        tick || !self.defects.ack_before_replicate
    }
    fn broadcast(&mut self, now: Nanos, tick: bool, out: &mut Vec<Action>) {
        let ship = self.ships(tick);
        let Role::Primary(l) = &mut self.role else { return };
        let probe = l.next_probe;
        l.next_probe += 1;
        l.sent_at.insert(probe, if self.defects.lease_ignores_clock { self.wall } else { now });
        l.acks.entry(probe).or_default().insert(self.id);
        let peers = self.peers.clone();
        for p in peers {
            self.send_append(p, probe, ship, out);
        }
        self.advance(now, out);
        self.confirm(now, out);
    }
    fn send_append(&self, to: Id, probe: u64, ship: bool, out: &mut Vec<Action>) {
        let Role::Primary(l) = &self.role else { return };
        let next = l.next.get(&to).copied().unwrap_or(1).max(1);
        let prev_index = next - 1;
        let prev_term = self.entry_term(prev_index);
        let entries = if ship {
            self.hard
                .log
                .get(prev_index as usize..)
                .map(|rest| rest[..rest.len().min(APPEND_BATCH)].to_vec())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        out.push(Action::Send {
            to,
            msg: Msg::Append {
                term: self.hard.term,
                prev_index,
                prev_term,
                entries,
                commit: self.commit,
                probe,
            },
        });
    }
    pub fn receive(&mut self, now: Nanos, from: Id, msg: Msg, out: &mut Vec<Action>) {
        let term = match &msg {
            Msg::Vote { term, .. }
            | Msg::VoteReply { term, .. }
            | Msg::Append { term, .. }
            | Msg::AppendReply { term, .. } => *term,
        };
        if let Msg::Vote { .. } = msg
            && self.primary().is_some()
            && now.saturating_sub(self.heard) < self.timeout
            && term > self.hard.term
        {
            return;
        }
        if term > self.hard.term {
            self.step_down(term, out);
        }
        match msg {
            Msg::Vote { term, last_index, last_term } => {
                let (my_index, my_term) = last(&self.hard.log);
                let up_to_date = (last_term, last_index) >= (my_term, my_index);
                let free = self.hard.voted_for.is_none_or(|v| v == from);
                let granted = term == self.hard.term && free && up_to_date;
                if granted {
                    self.hard.voted_for = Some(from);
                    self.heard = now;
                    out.push(Action::PersistHard { term, voted_for: Some(from) });
                }
                out.push(Action::Send {
                    to: from,
                    msg: Msg::VoteReply { term: self.hard.term, granted },
                });
            }
            Msg::VoteReply { term, granted } => {
                if term == self.hard.term
                    && granted
                    && let Role::Candidate { votes } = &mut self.role
                {
                    votes.insert(from);
                    self.maybe_win(now, out);
                }
            }
            Msg::Append { term, prev_index, prev_term, entries, commit, probe } => {
                if term < self.hard.term {
                    out.push(Action::Send {
                        to: from,
                        msg: Msg::AppendReply {
                            term: self.hard.term,
                            ok: false,
                            match_index: 0,
                            probe,
                        },
                    });
                    return;
                }
                if self.primary() != Some(from) {
                    if self.is_primary() {
                        self.step_down(term, out);
                    }
                    self.role = Role::Follower { primary: Some(from) };
                    out.push(Action::Primary { term, primary: Some(from) });
                }
                self.heard = now;
                if self.defects.accept_gap && prev_index > self.hard.log.len() as u64 {
                    let from = self.hard.log.len();
                    let noop = Entry { term: prev_term, cmd: Cmd::Noop, req: None };
                    self.hard.log.resize(prev_index as usize, noop);
                    let entries = self.hard.log[from..].to_vec();
                    out.push(Action::PersistLog { after: from as u64, entries });
                }
                if prev_index > self.hard.log.len() as u64
                    || self.entry_term(prev_index) != prev_term
                {
                    let hint = (self.hard.log.len() as u64).min(prev_index.saturating_sub(1));
                    out.push(Action::Send {
                        to: from,
                        msg: Msg::AppendReply { term, ok: false, match_index: hint, probe },
                    });
                    return;
                }
                let mut index = prev_index;
                let mut changed_from = None;
                for e in entries {
                    index += 1;
                    if self.entry_term(index) == e.term && index <= self.hard.log.len() as u64 {
                        continue;
                    }
                    self.hard.log.truncate(index as usize - 1);
                    changed_from.get_or_insert(index - 1);
                    self.hard.log.push(e);
                }
                if let Some(after) = changed_from {
                    let entries = self.hard.log[after as usize..].to_vec();
                    out.push(Action::PersistLog { after, entries });
                    self.reconfigure(out);
                }
                let match_index = index;
                if commit > self.commit {
                    self.commit = commit.min(match_index);
                    self.apply(out);
                }
                out.push(Action::Send {
                    to: from,
                    msg: Msg::AppendReply { term, ok: true, match_index, probe },
                });
            }
            Msg::AppendReply { term, ok, match_index, probe } => {
                if term != self.hard.term {
                    return;
                }
                if !self.member(from) {
                    return;
                }
                let Role::Primary(l) = &mut self.role else { return };
                l.acks.entry(probe).or_default().insert(from);
                if ok {
                    let m = l.matched.entry(from).or_insert(0);
                    *m = (*m).max(match_index);
                    l.next.insert(from, match_index + 1);
                    self.advance(now, out);
                } else {
                    let n = l.next.entry(from).or_insert(1);
                    *n = n.saturating_sub(1).min(match_index + 1).max(1);
                    let ship = self.ships(false);
                    self.send_append(from, probe, ship, out);
                }
                self.confirm(now, out);
            }
        }
    }
    fn advance(&mut self, now: Nanos, out: &mut Vec<Action>) {
        let Role::Primary(l) = &self.role else { return };
        let mut held: Vec<u64> = l.matched.values().copied().collect();
        if self.member(self.id) {
            held.push(self.hard.log.len() as u64);
        }
        if held.len() < self.majority() {
            return;
        }
        held.sort_unstable_by(|a, b| b.cmp(a));
        let candidate = held[self.majority() - 1];
        if candidate > self.commit && self.entry_term(candidate) == self.hard.term {
            self.commit = candidate;
            self.broadcast(now, false, out);
            self.apply(out);
        }
    }
    fn apply(&mut self, out: &mut Vec<Action>) {
        while self.applied < self.commit {
            self.applied += 1;
            let entry = self.hard.log[self.applied as usize - 1].clone();
            let response = self.exec(&entry.cmd);
            if let Role::Primary(l) = &mut self.role
                && let Some(req) = l.writes.remove(&self.applied)
                && !self.defects.ack_before_replicate
            {
                out.push(Action::Reply { req, response });
            }
            if self.is_primary() && !self.member(self.id) && self.applied >= self.latest_config().0
            {
                self.step_down(self.hard.term, out);
            }
        }
        if let Role::Primary(l) = &mut self.role {
            let done: Vec<u64> = l.ready.range(..=self.applied).map(|(&i, _)| i).collect();
            for i in done {
                for (req, key) in l.ready.remove(&i).unwrap_or_default() {
                    let value = self.state.get(&key).cloned();
                    out.push(Action::Reply { req, response: Response::Value { value } });
                }
            }
        }
    }
    fn answer_at(&self, cmd: &Cmd, index: u64) -> Response {
        let Cmd::Cas { key, expected, .. } = cmd else { return Response::Done };
        let mut actual = self.state.get(key).cloned();
        for e in &self.hard.log[self.applied as usize..index as usize - 1] {
            match &e.cmd {
                Cmd::Put { key: k, value } if k == key => actual = Some(value.clone()),
                Cmd::Cas { key: k, expected: x, value } if k == key && &actual == x => {
                    actual = value.clone();
                }
                Cmd::Delete { key: k } if k == key => actual = None,
                _ => {}
            }
        }
        if &actual == expected { Response::Done } else { Response::Mismatch { actual } }
    }
    fn exec(&mut self, cmd: &Cmd) -> Response {
        match cmd {
            Cmd::Noop => Response::Done,
            Cmd::Put { key, value } => {
                self.state.insert(key.clone(), value.clone());
                Response::Done
            }
            Cmd::Cas { key, expected, value } => {
                let actual = self.state.get(key).cloned();
                if &actual != expected {
                    return Response::Mismatch { actual };
                }
                match value {
                    Some(v) => self.state.insert(key.clone(), v.clone()),
                    None => self.state.remove(key),
                };
                Response::Done
            }
            Cmd::Delete { key } => {
                self.state.remove(key);
                Response::Done
            }
            Cmd::Config { .. } => Response::Done,
        }
    }
    fn confirm(&mut self, now: Nanos, out: &mut Vec<Action>) {
        let majority = self.majority();
        let members = self.members.clone();
        let Role::Primary(l) = &mut self.role else { return };
        let confirmed: Vec<u64> = l
            .acks
            .iter()
            .filter(|(_, a)| a.iter().filter(|m| members.contains_key(m)).count() >= majority)
            .map(|(&p, _)| p)
            .collect();
        for p in &confirmed {
            if let Some(sent) = l.sent_at.get(p) {
                l.lease_from = Some(l.lease_from.map_or(*sent, |f| f.max(*sent)));
            }
        }
        if !confirmed.is_empty() {
            self.heard = now;
        }
        if let Some(&highest) = confirmed.iter().max() {
            let ready: Vec<u64> = l.reads.range(..=highest).map(|(&p, _)| p).collect();
            for p in ready {
                if let Some((index, reads)) = l.reads.remove(&p) {
                    l.ready.entry(index).or_default().extend(reads);
                }
            }
            l.acks.retain(|&p, _| p > highest);
            l.sent_at.retain(|&p, _| p > highest);
        }
        self.apply(out);
    }
    pub fn request(&mut self, now: Nanos, req: ReqId, r: Request, out: &mut Vec<Action>) {
        match r {
            Request::Get { key } => {
                if self.defects.read_from_follower && !self.is_primary() {
                    let value = self.state.get(&key).cloned();
                    out.push(Action::Reply { req, response: Response::Value { value } });
                    return;
                }
                let election = self.timeout;
                let (commit, wall) = (self.commit, self.wall);
                let (ack_before_replicate, last) =
                    (self.defects.ack_before_replicate, self.hard.log.len() as u64);
                let Role::Primary(l) = &mut self.role else {
                    out.push(Action::Reply {
                        req,
                        response: Response::NotPrimary { hint: self.primary() },
                    });
                    return;
                };
                if self.defects.lease_ignores_clock
                    && l.lease_from.is_some_and(|from| wall.saturating_sub(from) < election)
                {
                    let value = self.state.get(&key).cloned();
                    out.push(Action::Reply { req, response: Response::Value { value } });
                    return;
                }
                let probe = l.next_probe;
                let index = if ack_before_replicate { last } else { commit }.max(l.noop);
                l.reads.entry(probe).or_insert((index, Vec::new())).1.push((req, key));
                if self.ships(false) {
                    self.last_beat = now;
                }
                self.broadcast(now, false, out);
            }
            Request::Change(change) => {
                if !self.is_primary() {
                    out.push(Action::Reply {
                        req,
                        response: Response::NotPrimary { hint: self.primary() },
                    });
                    return;
                }
                let noop = match &self.role {
                    Role::Primary(l) => l.noop,
                    _ => u64::MAX,
                };
                if self.latest_config().0 > self.commit || self.commit < noop {
                    out.push(Action::Reply { req, response: Response::Busy });
                    return;
                }
                let mut members = self.members.clone();
                let asked = format!("{change:?}");
                let changed = match change {
                    Change::Add { id, addr } => members.insert(id, addr.clone()) != Some(addr),
                    Change::Remove { id } => members.remove(&id).is_some(),
                };
                if members.is_empty() {
                    let why = format!("{asked} would leave no member");
                    out.push(Action::Reply { req, response: Response::Refused { why } });
                    return;
                }
                if !changed {
                    out.push(Action::Reply { req, response: Response::Done });
                    return;
                }
                let index = self.append(Cmd::Config { members }, Some(req), out);
                if let Role::Primary(l) = &mut self.role {
                    l.writes.insert(index, req);
                }
                self.last_beat = now;
                self.broadcast(now, true, out);
            }
            Request::Write(cmd) => {
                if !self.is_primary() {
                    out.push(Action::Reply {
                        req,
                        response: Response::NotPrimary { hint: self.primary() },
                    });
                    return;
                }
                let index = self.append(cmd.clone(), Some(req), out);
                if self.defects.ack_before_replicate {
                    let response = self.answer_at(&cmd, index);
                    out.push(Action::Reply { req, response });
                    return;
                }
                if let Role::Primary(l) = &mut self.role {
                    l.writes.insert(index, req);
                }
                self.last_beat = now;
                self.broadcast(now, true, out);
            }
        }
    }
}
