use crate::config::PowerConfig;
use crate::fanout::{BRANCHES, Branch, IMAGE};
use disk::model::{
    CrashPlanner, CrashRecord, CrashShape, Drawn, Planned, Planning, Replayed, StableModel,
};
use random::{Choices, Stream};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use target::storage::{Crash, PowerLoss, Storage};
use types::{FsProfile, Incarnation};
pub(crate) trait PowerPackage: Send {
    fn after_kill(&mut self, incarnation: Incarnation) -> Option<Result<(u64, PowerLoss), String>>;
}
pub(crate) struct Power {
    chance: f64,
    shapes: disk::model::Shapes,
    stream: Stream,
    choices: Choices,
    storage: Arc<dyn Storage>,
    fanout: Option<FanOut>,
}
impl Power {
    pub(crate) fn new(cfg: PowerConfig, stream: Stream, storage: Arc<dyn Storage>) -> Power {
        let choices = Choices::live(stream.clone());
        Power { chance: cfg.chance, shapes: cfg.shapes, stream, choices, storage, fanout: None }
    }
    pub(crate) fn with_fanout(mut self, fanout: FanOut) -> Power {
        self.fanout = Some(fanout);
        self
    }
}
impl PowerPackage for Power {
    fn after_kill(&mut self, incarnation: Incarnation) -> Option<Result<(u64, PowerLoss), String>> {
        if !self.choices.chance(self.chance) {
            return None;
        }
        let seed = self.choices.choose(u64::MAX);
        let Some(crash) = self.storage.crash() else {
            return Some(Err("the node's storage cannot lose its power".into()));
        };
        if let Some(f) = self.fanout.as_mut()
            && let Err(e) = f.branch(crash, incarnation)
        {
            return Some(Err(format!("the fan-out: {e}")));
        }
        let mut rng = drawn_crash(&self.stream, types::NodeId(0), incarnation, None);
        Some(crash.power_loss(&mut Drawn::among(&mut rng, self.shapes)).map(|p| (seed, p)))
    }
}
pub(crate) const FANOUT: &str = "faults/fanout";
pub(crate) fn dealt(k: u32) -> CrashShape {
    const BASE: [CrashShape; 4] = [
        CrashShape::Prefix,
        CrashShape::PrefixWithHole,
        CrashShape::NearDurable,
        CrashShape::NearPresent,
    ];
    let k = k as usize;
    match k % 5 {
        4 => CrashShape::Independent { percent: [10, 50, 90][(k / 5) % 3] },
        i => BASE[i],
    }
}
struct Shaped<'a> {
    shape: CrashShape,
    rng: &'a mut Choices,
}
impl CrashPlanner for Shaped<'_> {
    fn plan(&mut self, model: &StableModel, fs: FsProfile, sector: u32) -> Planned {
        let choices = model.draw_crash_shaped(fs, sector, self.shape, self.rng);
        let plan = model.plan_with(fs, sector, &choices);
        Planned { plan, choices: Some(choices), planning: Planning::Drawn }
    }
}
pub(crate) struct FanOut {
    k: u32,
    dir: PathBuf,
    stream: Stream,
    choices: Choices,
}
impl FanOut {
    pub(crate) fn new(k: u32, dir: PathBuf, stream: Stream) -> FanOut {
        let choices = Choices::live(stream.clone());
        FanOut { k, dir, stream, choices }
    }
    fn branch(&mut self, crash: &dyn Crash, incarnation: Incarnation) -> Result<(), String> {
        self.branch_node(crash, None, incarnation, "").map(|_| ())
    }
    pub(crate) fn branch_node(
        &mut self,
        crash: &dyn Crash,
        node: Option<types::NodeId>,
        incarnation: Incarnation,
        role: &str,
    ) -> Result<PathBuf, String> {
        let seeds: Vec<u64> = (0..self.k).map(|_| self.choices.choose(u64::MAX)).collect();
        let n = node.unwrap_or(types::NodeId(0));
        let mut rngs: Vec<Choices> =
            (0..self.k).map(|k| drawn_crash(&self.stream, n, incarnation, Some(k))).collect();
        let mut planners: Vec<Shaped<'_>> = rngs
            .iter_mut()
            .enumerate()
            .map(|(k, rng)| Shaped { shape: dealt(u32::try_from(k).unwrap_or(0)), rng })
            .collect();
        let mut refs: Vec<&mut dyn CrashPlanner> =
            planners.iter_mut().map(|p| p as &mut dyn CrashPlanner).collect();
        let at = self.dir.join(BRANCHES).join(crate::fanout::crash_dir(node, incarnation));
        let child = |k: u32| at.join(k.to_string());
        let to: Vec<PathBuf> = (0..self.k).map(|k| child(k).join(IMAGE)).collect();
        for k in 0..self.k {
            std::fs::create_dir_all(child(k)).map_err(|e| e.to_string())?;
        }
        let made = crash.branch(&mut refs, &to)?;
        for (k, (p, seed)) in made.into_iter().zip(seeds).enumerate() {
            let b = Branch {
                child: k as u64,
                incarnation,
                seed,
                sector: p.sector,
                fs: p.fs,
                record: CrashRecord {
                    plan: p.plan,
                    choices: p.choices,
                    planning: Some(p.planning),
                    report: p.report,
                },
                node: node.unwrap_or_default(),
                cluster: node.is_some(),
                role: role.to_string(),
            };
            b.write(&child(u32::try_from(k).unwrap_or(u32::MAX)))?;
        }
        Ok(at)
    }
}
pub(crate) struct RecordedPower {
    crashes: BTreeMap<Incarnation, (u64, CrashRecord)>,
    storage: Arc<dyn Storage>,
}
impl RecordedPower {
    pub(crate) fn new(
        crashes: BTreeMap<Incarnation, (u64, CrashRecord)>,
        storage: Arc<dyn Storage>,
    ) -> RecordedPower {
        RecordedPower { crashes, storage }
    }
}
impl PowerPackage for RecordedPower {
    fn after_kill(&mut self, incarnation: Incarnation) -> Option<Result<(u64, PowerLoss), String>> {
        let (seed, record) = self.crashes.remove(&incarnation)?;
        let Some(crash) = self.storage.crash() else {
            return Some(Err("the node's storage cannot lose its power".into()));
        };
        let mut planner = Replayed::new(record, crash_choices(seed));
        Some(crash.power_loss(&mut planner).map(|p| (seed, p)))
    }
}
pub(crate) fn crash_choices(seed: u64) -> Choices {
    Choices::live(Stream::root(seed).fork("crash"))
}
pub(crate) fn drawn_crash(
    parent: &Stream,
    node: types::NodeId,
    inc: Incarnation,
    k: Option<u32>,
) -> Choices {
    let name = match k {
        None => format!("crash/{}/{}", node.0, inc.0),
        Some(k) => format!("crash/{}/{}/{k}", node.0, inc.0),
    };
    Choices::live(parent.fork(&name))
}
