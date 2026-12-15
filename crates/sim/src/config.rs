use types::{FaultClass, Model, Survival};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    NoControl,
    SnapshotNoFcw,
    Snapshot,
    Serializable,
    StrictSerializable,
}
impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::NoControl,
        Kind::SnapshotNoFcw,
        Kind::Snapshot,
        Kind::Serializable,
        Kind::StrictSerializable,
    ];
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Kind::NoControl => "no-control",
            Kind::SnapshotNoFcw => "snapshot-no-fcw",
            Kind::Snapshot => "snapshot",
            Kind::Serializable => "serializable",
            Kind::StrictSerializable => "strict-serializable",
        }
    }
    #[must_use]
    pub fn intended(self) -> Model {
        match self {
            Kind::NoControl | Kind::Serializable => Model::Serializable,
            Kind::SnapshotNoFcw | Kind::Snapshot => Model::SnapshotIsolation,
            Kind::StrictSerializable => Model::StrictSerializable,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Shape {
    ListAppend,
    Register,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CrashMode {
    Clean,
    LoseSuffix,
    LoseMiddle,
    Tear,
    Resurrect,
    Refuse,
}
impl CrashMode {
    pub const ALL: [CrashMode; 6] = [
        CrashMode::Clean,
        CrashMode::LoseSuffix,
        CrashMode::LoseMiddle,
        CrashMode::Tear,
        CrashMode::Resurrect,
        CrashMode::Refuse,
    ];
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            CrashMode::Clean => "clean",
            CrashMode::LoseSuffix => "lose-suffix",
            CrashMode::LoseMiddle => "lose-middle",
            CrashMode::Tear => "tear",
            CrashMode::Resurrect => "resurrect",
            CrashMode::Refuse => "refuse",
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub kind: Kind,
    pub shape: Shape,
    pub workers: u32,
    pub txns: u32,
    pub keys: u32,
    pub max_steps: u32,
    pub read_rate: f64,
    pub read_only_rate: f64,
    pub abort_rate: f64,
    pub info_rate: f64,
    pub two_step: bool,
    pub stale_read_rate: f64,
    pub crashes: Vec<CrashMode>,
    pub fault: FaultClass,
    pub survival: Survival,
    pub may_refuse_open: bool,
}
impl Config {
    #[must_use]
    pub fn new(kind: Kind, shape: Shape) -> Config {
        Config {
            kind,
            shape,
            workers: 4,
            txns: 60,
            keys: 4,
            max_steps: 4,
            read_rate: 0.5,
            read_only_rate: 0.15,
            abort_rate: 0.03,
            info_rate: 0.05,
            two_step: false,
            stale_read_rate: if kind == Kind::Serializable { 0.3 } else { 0.0 },
            crashes: Vec::new(),
            fault: FaultClass::PowerLoss,
            survival: Survival::Synced,
            may_refuse_open: false,
        }
    }
    #[must_use]
    pub fn with_crashes(mut self, crashes: &[CrashMode]) -> Config {
        self.crashes = crashes.to_vec();
        self
    }
    #[must_use]
    pub fn with_contract(mut self, survival: Survival, may_refuse_open: bool) -> Config {
        self.survival = survival;
        self.may_refuse_open = may_refuse_open;
        self
    }
}
