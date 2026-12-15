use super::plan::{CrashChoices, CrashPlan, CrashRecord, Shapes};
use super::state::StableModel;
use random::Choices;
use serde::{Deserialize, Serialize};
use types::FsProfile;
pub trait CrashPlanner {
    fn plan(&mut self, model: &StableModel, fs: FsProfile, sector: u32) -> Planned;
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub plan: CrashPlan,
    pub choices: Option<CrashChoices>,
    pub planning: Planning,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Planning {
    Drawn,
    Exact,
    Choices,
    Shape,
}
impl Planning {
    #[must_use]
    pub fn replanned(self) -> bool {
        matches!(self, Planning::Choices | Planning::Shape)
    }
}
#[derive(Debug)]
pub struct Drawn<'a> {
    rng: &'a mut Choices,
    shapes: Shapes,
}
impl<'a> Drawn<'a> {
    pub fn new(rng: &'a mut Choices) -> Drawn<'a> {
        Drawn { rng, shapes: Shapes::ALL }
    }
    pub fn among(rng: &'a mut Choices, shapes: Shapes) -> Drawn<'a> {
        Drawn { rng, shapes }
    }
}
impl CrashPlanner for Drawn<'_> {
    fn plan(&mut self, model: &StableModel, fs: FsProfile, sector: u32) -> Planned {
        let choices = model.draw_crash_among(fs, sector, self.shapes, self.rng);
        let plan = model.plan_with(fs, sector, &choices);
        Planned { plan, choices: Some(choices), planning: Planning::Drawn }
    }
}
#[derive(Debug)]
pub struct Replayed {
    record: CrashRecord,
    rng: Choices,
}
impl Replayed {
    #[must_use]
    pub fn new(record: CrashRecord, rng: Choices) -> Replayed {
        Replayed { record, rng }
    }
}
impl CrashPlanner for Replayed {
    fn plan(&mut self, model: &StableModel, fs: FsProfile, sector: u32) -> Planned {
        let recorded = &self.record.plan;
        if recorded.profile == fs && recorded.sector == sector && model.fits(recorded) {
            return Planned {
                plan: recorded.clone(),
                choices: self.record.choices.clone(),
                planning: Planning::Exact,
            };
        }
        if let Some(c) = &self.record.choices
            && c.shape == recorded.shape
            && model.drawable(fs, sector, c)
        {
            return Planned {
                plan: model.plan_with(fs, sector, c),
                choices: Some(c.clone()),
                planning: Planning::Choices,
            };
        }
        let drawn = model.draw_crash_shaped(fs, sector, recorded.shape, &mut self.rng);
        let choices = kept_where_admissible(drawn, self.record.choices.as_ref());
        let plan = model.plan_with(fs, sector, &choices);
        Planned { plan, choices: Some(choices), planning: Planning::Shape }
    }
}
fn kept_where_admissible(mut drawn: CrashChoices, recorded: Option<&CrashChoices>) -> CrashChoices {
    if recorded.is_some_and(|r| r.tears.is_empty()) {
        drawn.tears.clear();
    }
    if recorded.is_some_and(|r| r.older.is_empty()) {
        drawn.older.clear();
    }
    drawn
}
