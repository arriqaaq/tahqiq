use crate::config::{
    ClusterFaults, KillConfig, MaintainConfig, NodeCallConfig, PowerConfig, RotSettings, RunConfig,
    UpgradeConfig,
};
use faults::disk_full::DiskFullConfig;
use faults::io_error::IoErrorConfig;
use random::Choices;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
pub const STREAM: &str = "swarm";
pub const ALL: f64 = 0.2;
pub const ON: f64 = 0.5;
pub const COMPLEX: [&str; 3] = ["power", "rot", "membership"];
const COMPLEX_ON: f64 = 0.7;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Level {
    Low,
    Mid,
    High,
    Configured,
}
impl Level {
    pub const ALL: [Level; 3] = [Level::Low, Level::Mid, Level::High];
    #[must_use]
    pub fn chance(self) -> f64 {
        match self {
            Level::Low => 0.02,
            Level::Mid | Level::Configured => 0.3,
            Level::High => 0.95,
        }
    }
    #[must_use]
    pub fn factor(self) -> f64 {
        match self {
            Level::Low => 0.1,
            Level::Mid | Level::Configured => 1.0,
            Level::High => 10.0,
        }
    }
    fn scaled(self, p: f64) -> f64 {
        (p * self.factor()).min(1.0)
    }
    fn delay(self, d: generators::Nanos) -> generators::Nanos {
        let scaled = d as f64 / self.factor();
        (scaled.round() as generators::Nanos).max(1)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draw {
    pub all: bool,
    pub on: BTreeMap<String, Level>,
}
pub trait Rated: Sized {
    #[must_use]
    fn at(&self, level: Level) -> Self;
}
impl Rated for KillConfig {
    fn at(&self, level: Level) -> KillConfig {
        KillConfig {
            min: level.delay(self.min),
            max: level.delay(self.max).max(level.delay(self.min)),
            recovery: level.scaled(self.recovery),
            after_ack: level.scaled(self.after_ack),
        }
    }
}
impl Rated for PowerConfig {
    fn at(&self, level: Level) -> PowerConfig {
        PowerConfig { chance: level.chance(), ..*self }
    }
}
impl Rated for IoErrorConfig {
    fn at(&self, level: Level) -> IoErrorConfig {
        IoErrorConfig {
            errno: level.scaled(self.errno),
            short_write: level.scaled(self.short_write),
            writeback: level.scaled(self.writeback),
            evict: level.scaled(self.evict),
            journal_failure: level.scaled(self.journal_failure),
        }
    }
}
impl Rated for DiskFullConfig {
    fn at(&self, level: Level) -> DiskFullConfig {
        DiskFullConfig { chance: level.scaled(self.chance), hold: self.hold }
    }
}
impl Rated for RotSettings {
    fn at(&self, level: Level) -> RotSettings {
        let mut s = self.clone();
        let p = &mut s.package;
        p.down = level.scaled(p.down);
        p.live = level.scaled(p.live);
        p.read = level.scaled(p.read);
        p.write = level.scaled(p.write);
        s
    }
}
impl Rated for NodeCallConfig {
    fn at(&self, level: Level) -> NodeCallConfig {
        NodeCallConfig {
            min: level.delay(self.min),
            max: level.delay(self.max).max(level.delay(self.min)),
            kill: level.scaled(self.kill),
        }
    }
}
impl Rated for MaintainConfig {
    fn at(&self, level: Level) -> MaintainConfig {
        MaintainConfig { schedule: self.schedule.at(level), actions: self.actions.clone() }
    }
}
impl Rated for UpgradeConfig {
    fn at(&self, level: Level) -> UpgradeConfig {
        UpgradeConfig { driver: self.driver.clone(), chance: level.chance() }
    }
}
pub fn embedded_needs(package: &str) -> &'static [&'static str] {
    match package {
        "power" => &["kill"],
        _ => &[],
    }
}
#[must_use]
pub fn draw_among(
    configured: &[&str],
    needs: fn(&str) -> &'static [&'static str],
    rng: &mut Choices,
) -> Draw {
    if rng.chance(ALL) {
        let on = configured.iter().map(|p| ((*p).to_string(), Level::Mid)).collect();
        return Draw { all: true, on };
    }
    let mut on = BTreeMap::new();
    for p in configured {
        let chance = if COMPLEX.contains(p) { COMPLEX_ON } else { ON };
        let is_on = rng.chance(chance);
        let level = Level::ALL[rng.choose(Level::ALL.len() as u64) as usize];
        if is_on {
            on.insert((*p).to_string(), level);
        }
    }
    let unmet: Vec<String> =
        on.keys().filter(|p| needs(p).iter().any(|n| !on.contains_key(*n))).cloned().collect();
    for p in unmet {
        on.remove(&p);
    }
    Draw { all: false, on }
}
#[must_use]
pub fn draw(cfg: &RunConfig, rng: &mut Choices) -> (RunConfig, Draw) {
    let d = draw_among(&configured(cfg), embedded_needs, rng);
    (apply(cfg, &d), d)
}
#[must_use]
pub fn configured(cfg: &RunConfig) -> Vec<&'static str> {
    [
        ("kill", cfg.kill.is_some()),
        ("power", cfg.power.is_some()),
        ("io-error", cfg.io_error.is_some()),
        ("rot", cfg.rot.is_some()),
        ("disk-full", cfg.disk_full.is_some()),
        ("maintain", cfg.maintain.is_some()),
        ("shutdown", cfg.shutdown.is_some()),
        ("upgrade", cfg.upgrade.is_some()),
    ]
    .into_iter()
    .filter_map(|(p, c)| c.then_some(p))
    .collect()
}
#[must_use]
pub fn apply(cfg: &RunConfig, d: &Draw) -> RunConfig {
    if d.all {
        return cfg.clone();
    }
    let level = |p: &str| d.on.get(p).copied();
    fn at<C: Rated + Clone>(c: &C, l: Level) -> C {
        if l == Level::Configured { c.clone() } else { c.at(l) }
    }
    let mut out = cfg.clone();
    out.kill = cfg.kill.and_then(|c| level("kill").map(|l| at(&c, l)));
    out.power = cfg.power.and_then(|c| level("power").map(|l| at(&c, l)));
    out.io_error = cfg.io_error.and_then(|c| level("io-error").map(|l| at(&c, l)));
    out.rot = cfg.rot.as_ref().and_then(|c| level("rot").map(|l| at(c, l)));
    out.disk_full = cfg.disk_full.and_then(|c| level("disk-full").map(|l| at(&c, l)));
    out.maintain = cfg.maintain.as_ref().and_then(|c| level("maintain").map(|l| at(c, l)));
    out.shutdown = cfg.shutdown.and_then(|c| level("shutdown").map(|l| at(&c, l)));
    out.upgrade = cfg.upgrade.as_ref().and_then(|c| level("upgrade").map(|l| at(c, l)));
    if out.kill.is_none() {
        out.disk_kill = None;
    }
    out
}
#[must_use]
pub fn draw_cluster(f: &ClusterFaults, rng: &mut Choices) -> (ClusterFaults, Draw) {
    let mut d = draw_among(&configured_cluster(f), |_| &[], rng);
    for l in d.on.values_mut() {
        *l = Level::Mid;
    }
    (apply_cluster(f, &d), d)
}
#[must_use]
pub fn configured_cluster(f: &ClusterFaults) -> Vec<&'static str> {
    [
        ("partition", f.partition.is_some()),
        ("pause", f.pause.is_some()),
        ("packet", f.packet.is_some()),
        ("kill", f.kill.is_some()),
        ("power", f.power.is_some()),
        ("clock", f.clock.is_some()),
        ("rot", f.rot.is_some()),
        ("membership", f.membership.is_some()),
    ]
    .into_iter()
    .filter_map(|(p, c)| c.then_some(p))
    .collect()
}
#[must_use]
pub fn apply_cluster(f: &ClusterFaults, d: &Draw) -> ClusterFaults {
    if d.all {
        return f.clone();
    }
    let on = |p: &str| d.on.contains_key(p);
    let mut out = f.clone();
    if !on("partition") {
        out.partition = None;
    }
    if !on("pause") {
        out.pause = None;
    }
    if !on("packet") {
        out.packet = None;
    }
    if !on("kill") {
        out.kill = None;
    }
    if !on("power") {
        out.power = None;
    }
    if !on("clock") {
        out.clock = None;
    }
    if !on("rot") {
        out.rot = None;
    }
    if !on("membership") {
        out.membership = None;
    }
    out
}
#[must_use]
pub fn boosted(
    recorded: Option<&Draw>,
    configured: &[&str],
    raise: &std::collections::BTreeSet<String>,
    needs: fn(&str) -> &'static [&'static str],
    cluster: bool,
) -> Option<Draw> {
    let raised: Vec<&str> = configured.iter().copied().filter(|p| raise.contains(*p)).collect();
    if raised.is_empty() {
        return None;
    }
    let base: BTreeMap<String, Level> = match recorded {
        Some(d) if !d.all => d.on.clone(),
        _ => configured.iter().map(|p| ((*p).to_string(), Level::Configured)).collect(),
    };
    let mut on: BTreeMap<String, Level> = if cluster {
        raised.iter().map(|p| ((*p).to_string(), Level::Mid)).collect()
    } else {
        let mut on = base.clone();
        for p in &raised {
            on.insert((*p).to_string(), Level::High);
        }
        on
    };
    let needed: Vec<&str> = on.keys().flat_map(|p| needs(p).iter().copied()).collect();
    for n in needed {
        if configured.contains(&n) {
            on.entry(n.to_string()).or_insert(Level::Configured);
        }
    }
    let same = if cluster { on.keys().eq(base.keys()) } else { on == base };
    (!same).then_some(Draw { all: false, on })
}
