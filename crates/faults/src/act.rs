use crate::members::{Members, Undrawable, covering, draw_from, draw_nodes};
use crate::packet::Profile;
use crate::partition::{self, Partition, Shape};
use history::{Event, FaultKind, FaultOp, FaultStep, Payload};
use net::Netem;
use random::Choices;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use types::{Contract, FaultClass, NodeId, Scope};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "fault", rename_all = "kebab-case")]
pub enum FaultCall {
    Partition { shape: Shape },
    HealPartition,
    Pause { scope: Scope },
    Resume,
    Packet { scope: Scope, profile: Option<Profile> },
    ClearPacket,
    Kill { scope: Scope },
    PowerLoss { scope: Scope },
    Replace { scope: Scope },
    Clock { scope: Scope, change: ClockChange },
    ClockReset,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClockChange {
    Offset(i64),
    Rate(i64),
}
impl FaultCall {
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            FaultCall::Partition { .. } => "partition",
            FaultCall::HealPartition => "heal-partition",
            FaultCall::Pause { .. } => "pause",
            FaultCall::Resume => "resume",
            FaultCall::Packet { .. } => "packet",
            FaultCall::ClearPacket => "clear-packet",
            FaultCall::Kill { .. } => "kill",
            FaultCall::PowerLoss { .. } => POWER_LOSS,
            FaultCall::Replace { .. } => MEMBERSHIP,
            FaultCall::Clock { .. } => "clock",
            FaultCall::ClockReset => "clock-reset",
        }
    }
    #[must_use]
    pub fn waits_for_a_change(&self) -> bool {
        matches!(
            self,
            FaultCall::Replace { .. }
                | FaultCall::Kill { .. }
                | FaultCall::PowerLoss { .. }
                | FaultCall::Partition { .. }
                | FaultCall::Packet { .. }
        )
    }
    #[must_use]
    pub fn is_heal(&self) -> bool {
        matches!(
            self,
            FaultCall::HealPartition
                | FaultCall::Resume
                | FaultCall::ClearPacket
                | FaultCall::ClockReset
        )
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "act", rename_all = "kebab-case")]
pub enum Act {
    Partition(Partition),
    HealPartition { nodes: Vec<NodeId> },
    Pause { nodes: Vec<NodeId> },
    Resume { nodes: Vec<NodeId> },
    Packet { nodes: Vec<NodeId>, profile: Profile, spec: Netem },
    ClearPacket { nodes: Vec<NodeId> },
    Kill { nodes: Vec<NodeId> },
    PowerLoss { nodes: Vec<NodeId> },
    Replace { nodes: Vec<NodeId> },
    Clock { nodes: Vec<NodeId>, change: ClockChange },
    ClockReset { nodes: Vec<NodeId> },
}
impl Act {
    #[must_use]
    pub fn kind(&self) -> &'static str {
        fault_kind(self)
    }
    #[must_use]
    pub fn nodes(&self) -> &[NodeId] {
        match self {
            Act::Partition(p) => &p.nodes,
            Act::HealPartition { nodes }
            | Act::Pause { nodes }
            | Act::Resume { nodes }
            | Act::Packet { nodes, .. }
            | Act::ClearPacket { nodes }
            | Act::Kill { nodes }
            | Act::PowerLoss { nodes }
            | Act::Replace { nodes }
            | Act::Clock { nodes, .. }
            | Act::ClockReset { nodes } => nodes,
        }
    }
    #[must_use]
    pub fn waits_for_a_change(&self) -> bool {
        matches!(
            self,
            Act::Replace { .. }
                | Act::Kill { .. }
                | Act::PowerLoss { .. }
                | Act::Partition(_)
                | Act::Packet { .. }
        )
    }
    #[must_use]
    pub fn class(&self) -> Option<FaultClass> {
        match self {
            Act::Partition(_) => Some(FaultClass::Partition),
            Act::Pause { .. } => Some(FaultClass::Pause),
            Act::Kill { .. } | Act::Replace { .. } => Some(FaultClass::Kill),
            Act::PowerLoss { .. } => Some(FaultClass::PowerLoss),
            Act::Clock { .. } => Some(FaultClass::ClockJump),
            Act::Packet { .. }
            | Act::HealPartition { .. }
            | Act::Resume { .. }
            | Act::ClearPacket { .. }
            | Act::ClockReset { .. } => None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "why", rename_all = "kebab-case")]
pub enum NotRun {
    #[error("{0}")]
    Undrawable(Undrawable),
    #[error("no survival clause covers {classes:?} on {touched} of {n} nodes")]
    NoClause { classes: Vec<FaultClass>, touched: usize, n: usize },
    #[error("nothing in force to heal")]
    NothingToHeal,
    #[error("{what} is in force already")]
    AlreadyInForce { what: String },
    #[error("deferred by the phase balance")]
    Deferred,
    #[error("a membership change is under way")]
    ChangeUnderWay,
    #[error("node {node} is not live")]
    NotLive { node: NodeId },
}
impl From<Undrawable> for NotRun {
    fn from(u: Undrawable) -> NotRun {
        NotRun::Undrawable(u)
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InForce {
    pub partition: Option<Partition>,
    pub paused: BTreeSet<NodeId>,
    pub packet: BTreeMap<NodeId, Netem>,
    pub down: BTreeMap<NodeId, FaultClass>,
    pub clock: BTreeMap<NodeId, ClockState>,
    installed: Vec<Healed>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockState {
    pub offset_ns: i64,
    pub rate_ppb: i64,
    pub drifted: bool,
}
impl Default for ClockState {
    fn default() -> ClockState {
        ClockState { offset_ns: 0, rate_ppb: clockpage::UNIT_RATE, drifted: false }
    }
}
impl ClockState {
    #[must_use]
    pub fn after(self, change: ClockChange) -> ClockState {
        match change {
            ClockChange::Offset(d) => {
                ClockState { offset_ns: self.offset_ns.saturating_add(d), ..self }
            }
            ClockChange::Rate(r) => ClockState {
                rate_ppb: r,
                drifted: self.drifted || r != clockpage::UNIT_RATE,
                ..self
            },
        }
    }
    #[must_use]
    pub fn is_true(self) -> bool {
        self == ClockState::default()
    }
    #[must_use]
    pub fn event(self, node: NodeId) -> Event {
        let rate_ppb = (self.rate_ppb != clockpage::UNIT_RATE).then_some(self.rate_ppb);
        Event::Clock { node, offset_ns: self.offset_ns, rate_ppb, drifted: self.drifted }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Healed {
    Partition,
    Pause,
    Packet,
    Clock,
}
impl Healed {
    fn call(self) -> FaultCall {
        match self {
            Healed::Partition => FaultCall::HealPartition,
            Healed::Pause => FaultCall::Resume,
            Healed::Packet => FaultCall::ClearPacket,
            Healed::Clock => FaultCall::ClockReset,
        }
    }
}
impl InForce {
    #[must_use]
    pub fn on_its_network(&self, node: NodeId) -> bool {
        self.packet.contains_key(&node)
            || self
                .partition
                .as_ref()
                .is_some_and(|p| p.grudge.endpoints().contains(&net::Endpoint::Node(node)))
    }
    #[must_use]
    pub fn live(&self, m: &Members) -> Vec<NodeId> {
        m.nodes
            .iter()
            .copied()
            .filter(|n| {
                !self.paused.contains(n) && !self.down.contains_key(n) && !m.unavailable.contains(n)
            })
            .collect()
    }
    #[must_use]
    pub fn heals(&self) -> Vec<FaultCall> {
        self.installed.iter().rev().map(|h| h.call()).collect()
    }
    fn installs(&mut self, h: Healed, installed: bool) {
        self.installed.retain(|x| *x != h);
        if installed {
            self.installed.push(h);
        }
    }
    pub fn applied(&mut self, act: &Act) {
        self.apply(act);
        self.reorder();
    }
    pub fn lost(&mut self, node: NodeId) {
        self.paused.remove(&node);
        self.reorder();
    }
    pub fn left(&mut self, node: NodeId) {
        self.paused.remove(&node);
        self.packet.remove(&node);
        self.clock.remove(&node);
        self.down.remove(&node);
        self.reorder();
    }
    fn reorder(&mut self) {
        let now = [
            (Healed::Partition, self.partition.is_some()),
            (Healed::Pause, !self.paused.is_empty()),
            (Healed::Packet, !self.packet.is_empty()),
            (Healed::Clock, !self.clock.is_empty()),
        ];
        for (h, on) in now {
            if on != self.installed.contains(&h) {
                self.installs(h, on);
            }
        }
    }
    fn apply(&mut self, act: &Act) {
        match act {
            Act::Partition(p) => self.partition = Some(p.clone()),
            Act::HealPartition { .. } => self.partition = None,
            Act::Pause { nodes } => self.paused.extend(nodes),
            Act::Resume { nodes } => {
                nodes.iter().for_each(|n| {
                    self.paused.remove(n);
                });
            }
            Act::Packet { nodes, spec, .. } => {
                for n in nodes {
                    self.packet.insert(*n, spec.clone());
                }
            }
            Act::ClearPacket { nodes } => {
                nodes.iter().for_each(|n| {
                    self.packet.remove(n);
                });
            }
            Act::Kill { nodes } | Act::Replace { nodes } => {
                nodes.iter().for_each(|n| {
                    self.down.insert(*n, FaultClass::Kill);
                });
            }
            Act::PowerLoss { nodes } => {
                nodes.iter().for_each(|n| {
                    self.down.insert(*n, FaultClass::PowerLoss);
                });
            }
            Act::Clock { nodes, change } => {
                for n in nodes {
                    let now = self.clock.get(n).copied().unwrap_or_default().after(*change);
                    if now.is_true() {
                        self.clock.remove(n);
                    } else {
                        self.clock.insert(*n, now);
                    }
                }
            }
            Act::ClockReset { nodes } => {
                nodes.iter().for_each(|n| {
                    self.clock.remove(n);
                });
            }
        }
    }
    pub fn ready(&mut self, node: NodeId) {
        self.down.remove(&node);
    }
    fn classes(&self) -> (BTreeSet<FaultClass>, BTreeSet<NodeId>) {
        let mut classes = BTreeSet::new();
        let mut nodes = BTreeSet::new();
        if let Some(p) = &self.partition {
            classes.insert(FaultClass::Partition);
            nodes.extend(&p.nodes);
        }
        if !self.clock.is_empty() {
            classes.insert(FaultClass::ClockJump);
            nodes.extend(self.clock.keys());
        }
        if !self.paused.is_empty() {
            classes.insert(FaultClass::Pause);
            nodes.extend(&self.paused);
        }
        for (n, c) in &self.down {
            classes.insert(*c);
            nodes.insert(*n);
        }
        (classes, nodes)
    }
    #[must_use]
    pub fn is_clear(&self) -> bool {
        self.partition.is_none()
            && self.paused.is_empty()
            && self.packet.is_empty()
            && self.clock.is_empty()
    }
}
pub fn resolve(
    call: &FaultCall,
    m: &Members,
    in_force: &InForce,
    contract: &Contract,
    rng: &mut Choices,
) -> Result<Resolved, NotRun> {
    let act = match call {
        FaultCall::Partition { shape } => {
            if in_force.partition.is_some() {
                return Err(NotRun::AlreadyInForce { what: "a partition".into() });
            }
            Act::Partition(partition::draw(*shape, m, rng)?)
        }
        FaultCall::HealPartition => match &in_force.partition {
            Some(p) => Act::HealPartition { nodes: p.nodes.clone() },
            None => return Err(NotRun::NothingToHeal),
        },
        FaultCall::Pause { scope } => {
            Act::Pause { nodes: draw_from(*scope, m, &in_force.live(m), rng)? }
        }
        FaultCall::Resume => {
            if in_force.paused.is_empty() {
                return Err(NotRun::NothingToHeal);
            }
            Act::Resume { nodes: in_force.paused.iter().copied().collect() }
        }
        FaultCall::Packet { scope, profile } => {
            let nodes = draw_nodes(*scope, m, rng)?;
            let (profile, spec) = match profile {
                Some(p) => (*p, p.spec(rng.range(0, u64::MAX))),
                None => Profile::draw(rng),
            };
            Act::Packet { nodes, profile, spec }
        }
        FaultCall::ClearPacket => {
            if in_force.packet.is_empty() {
                return Err(NotRun::NothingToHeal);
            }
            Act::ClearPacket { nodes: in_force.packet.keys().copied().collect() }
        }
        FaultCall::Kill { scope } => {
            Act::Kill { nodes: draw_from(*scope, m, &in_force.live(m), rng)? }
        }
        FaultCall::PowerLoss { scope } => {
            Act::PowerLoss { nodes: draw_from(*scope, m, &in_force.live(m), rng)? }
        }
        FaultCall::Replace { scope } => {
            let pool: Vec<NodeId> =
                in_force.live(m).into_iter().filter(|&n| !in_force.on_its_network(n)).collect();
            Act::Replace { nodes: draw_from(*scope, m, &pool, rng)? }
        }
        FaultCall::Clock { scope, change } => {
            let pool: Vec<NodeId> =
                in_force.live(m).into_iter().filter(|n| m.clocked.contains(n)).collect();
            if pool.is_empty() {
                return Err(NotRun::Undrawable(Undrawable::NoClock {
                    shape: format!("{scope:?}"),
                }));
            }
            Act::Clock { nodes: draw_from(*scope, m, &pool, rng)?, change: *change }
        }
        FaultCall::ClockReset => {
            if in_force.clock.is_empty() {
                return Err(NotRun::NothingToHeal);
            }
            Act::ClockReset { nodes: in_force.clock.keys().copied().collect() }
        }
    };
    let scope = match (call, &act) {
        (_, Act::Partition(p)) => p.scope,
        (
            FaultCall::Pause { scope }
            | FaultCall::Packet { scope, .. }
            | FaultCall::Kill { scope }
            | FaultCall::PowerLoss { scope }
            | FaultCall::Replace { scope }
            | FaultCall::Clock { scope, .. },
            _,
        ) => *scope,
        _ => covering(act.nodes().len(), m.nodes.len()),
    };
    checked(act, scope, m, in_force, contract)
}
pub fn admitted(act: &Act, m: &Members, in_force: &InForce) -> Result<(), NotRun> {
    let live = in_force.live(m);
    let all_live = |nodes: &[NodeId]| match nodes.iter().find(|n| !live.contains(n)) {
        Some(&node) => Err(NotRun::NotLive { node }),
        None => Ok(()),
    };
    match act {
        Act::Partition(_) if in_force.partition.is_some() => {
            Err(NotRun::AlreadyInForce { what: "a partition".into() })
        }
        Act::HealPartition { .. } if in_force.partition.is_none() => Err(NotRun::NothingToHeal),
        Act::Resume { .. } if in_force.paused.is_empty() => Err(NotRun::NothingToHeal),
        Act::ClearPacket { .. } if in_force.packet.is_empty() => Err(NotRun::NothingToHeal),
        Act::ClockReset { .. } if in_force.clock.is_empty() => Err(NotRun::NothingToHeal),
        Act::Pause { nodes } | Act::Kill { nodes } | Act::PowerLoss { nodes } => all_live(nodes),
        Act::Replace { nodes } => {
            all_live(nodes)?;
            match nodes.iter().find(|&&n| in_force.on_its_network(n)) {
                Some(&node) => Err(NotRun::NotLive { node }),
                None => Ok(()),
            }
        }
        Act::Clock { nodes, .. } => {
            all_live(nodes)?;
            if nodes.iter().any(|n| !m.clocked.contains(n)) {
                return Err(NotRun::Undrawable(Undrawable::NoClock {
                    shape: "a replayed act".into(),
                }));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}
pub fn checked(
    act: Act,
    scope: Scope,
    m: &Members,
    in_force: &InForce,
    contract: &Contract,
) -> Result<Resolved, NotRun> {
    if let Some(class) = act.class() {
        let (mut classes, mut touched) = in_force.classes();
        classes.insert(class);
        touched.extend(act.nodes());
        let n = m.nodes.len();
        let classes: Vec<FaultClass> = classes.into_iter().collect();
        if contract.combined(&classes, touched.len(), n).is_none() {
            return Err(NotRun::NoClause { classes, touched: touched.len(), n });
        }
    }
    Ok(Resolved { act, scope })
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolved {
    pub act: Act,
    pub scope: Scope,
}
pub trait Actuator {
    fn partition(&mut self, p: &Partition) -> Result<(), String>;
    fn heal_partition(&mut self) -> Result<(), String>;
    fn pause(&mut self, node: NodeId) -> Result<(), String>;
    fn resume(&mut self, node: NodeId) -> Result<(), String>;
    fn packet(&mut self, node: NodeId, spec: &Netem) -> Result<(), String>;
    fn retire(&mut self, node: NodeId) -> Result<(), String> {
        self.kill(node)
    }
    fn clear_packet(&mut self, node: NodeId) -> Result<(), String>;
    fn kill(&mut self, node: NodeId) -> Result<(), String>;
    fn power_loss(&mut self, node: NodeId) -> Result<(), String>;
    fn clock(&mut self, node: NodeId, from: ClockState, to: ClockState) -> Result<(), String>;
}
pub trait Recorder {
    fn record(&mut self, event: Event) -> u64;
}
fn payload<T: Serialize>(v: &T) -> Result<Payload, String> {
    Payload::encode(v).map_err(|e| e.to_string())
}
pub fn carry_out<A: Actuator, R: Recorder>(
    resolved: &Resolved,
    a: &mut A,
    r: &mut R,
    in_force: &mut InForce,
) -> Result<(), String> {
    let (act, scope) = (&resolved.act, resolved.scope);
    let kind = FaultKind(fault_kind(act).to_string());
    let invoke = r.record(Event::FaultOp {
        op: FaultOp {
            kind: kind.clone(),
            step: FaultStep::Invoke,
            nodes: act.nodes().to_vec(),
            detail: payload(act)?,
        },
        scope,
    });
    let result = apply(act, a, r, in_force);
    let detail = match &result {
        Ok(()) => Payload::null(),
        Err(e) => payload(&BTreeMap::from([("error", e.clone())]))?,
    };
    r.record(Event::FaultOp {
        op: FaultOp {
            kind,
            step: FaultStep::Complete { invoke },
            nodes: act.nodes().to_vec(),
            detail,
        },
        scope,
    });
    result
}
pub const POWER_LOSS: &str = "power-loss";
pub const MAINTAIN: &str = "maintain";
pub const SHUTDOWN: &str = "shutdown";
pub const UPGRADE: &str = "upgrade";
pub const MEMBERSHIP: &str = "membership";
fn fault_kind(act: &Act) -> &'static str {
    match act {
        Act::Partition(_) => "partition",
        Act::HealPartition { .. } => "heal-partition",
        Act::Pause { .. } => "pause",
        Act::Resume { .. } => "resume",
        Act::Packet { .. } => "packet",
        Act::ClearPacket { .. } => "clear-packet",
        Act::Kill { .. } => "kill",
        Act::PowerLoss { .. } => POWER_LOSS,
        Act::Replace { .. } => MEMBERSHIP,
        Act::Clock { .. } => "clock",
        Act::ClockReset { .. } => "clock-reset",
    }
}
fn apply<A: Actuator, R: Recorder>(
    act: &Act,
    a: &mut A,
    r: &mut R,
    in_force: &mut InForce,
) -> Result<(), String> {
    match act {
        Act::Partition(p) => {
            r.record(Event::Partition { grudge: payload(&(&p.grudge, p.cut))?, healed: false });
            in_force.applied(act);
            a.partition(p)
        }
        Act::HealPartition { .. } => {
            let grudge = match &in_force.partition {
                Some(p) => payload(&(&p.grudge, p.cut))?,
                None => Payload::null(),
            };
            a.heal_partition()?;
            in_force.applied(act);
            r.record(Event::Partition { grudge, healed: true });
            Ok(())
        }
        Act::Pause { nodes } => {
            for &node in nodes {
                r.record(Event::Pause { node, resumed: false });
                in_force.applied(&Act::Pause { nodes: vec![node] });
                a.pause(node)?;
            }
            Ok(())
        }
        Act::Resume { nodes } => {
            for &node in nodes {
                a.resume(node)?;
                in_force.applied(&Act::Resume { nodes: vec![node] });
                r.record(Event::Pause { node, resumed: true });
            }
            Ok(())
        }
        Act::Packet { nodes, spec, profile } => {
            for &node in nodes {
                r.record(Event::Netem { node, spec: Some(payload(spec)?) });
                in_force.applied(&Act::Packet {
                    nodes: vec![node],
                    profile: *profile,
                    spec: spec.clone(),
                });
                a.packet(node, spec)?;
            }
            Ok(())
        }
        Act::ClearPacket { nodes } => {
            for &node in nodes {
                a.clear_packet(node)?;
                in_force.applied(&Act::ClearPacket { nodes: vec![node] });
                r.record(Event::Netem { node, spec: None });
            }
            Ok(())
        }
        Act::Kill { nodes } => {
            for &node in nodes {
                in_force.applied(&Act::Kill { nodes: vec![node] });
                a.kill(node)?;
            }
            Ok(())
        }
        Act::PowerLoss { nodes } => {
            for &node in nodes {
                in_force.applied(&Act::PowerLoss { nodes: vec![node] });
                a.power_loss(node)?;
            }
            Ok(())
        }
        Act::Replace { nodes } => {
            for &node in nodes {
                in_force.applied(&Act::Replace { nodes: vec![node] });
                a.retire(node)?;
            }
            Ok(())
        }
        Act::Clock { nodes, change } => {
            for &node in nodes {
                let from = in_force.clock.get(&node).copied().unwrap_or_default();
                let to = from.after(*change);
                r.record(to.event(node));
                in_force.applied(&Act::Clock { nodes: vec![node], change: *change });
                a.clock(node, from, to)?;
            }
            Ok(())
        }
        Act::ClockReset { nodes } => {
            for &node in nodes {
                let from = in_force.clock.get(&node).copied().unwrap_or_default();
                a.clock(node, from, ClockState::default())?;
                in_force.applied(&Act::ClockReset { nodes: vec![node] });
                r.record(ClockState::default().event(node));
            }
            Ok(())
        }
    }
}
