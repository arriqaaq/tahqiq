use crate::fault::Scope;
use serde::{Deserialize, Serialize};
use std::time::Duration;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[allow(missing_docs)]
pub enum Model {
    ReadUncommitted,
    ReadCommitted,
    MonotonicAtomicView,
    CursorStability,
    RepeatableRead,
    SnapshotIsolation,
    StrongSnapshotIsolation,
    Serializable,
    StrongSessionSerializable,
    StrictSerializable,
    Linearizable,
    Sequential,
    Causal,
    Pram,
    ReadYourWrites,
    MonotonicReads,
    MonotonicWrites,
    WritesFollowReads,
    ConsistentView,
    ReadAtomic,
    PrefixConsistency,
    StrongSessionSnapshotIsolation,
}
impl Model {
    pub const ALL: [Model; 22] = [
        Model::ReadUncommitted,
        Model::ReadCommitted,
        Model::MonotonicAtomicView,
        Model::CursorStability,
        Model::RepeatableRead,
        Model::SnapshotIsolation,
        Model::StrongSnapshotIsolation,
        Model::Serializable,
        Model::StrongSessionSerializable,
        Model::StrictSerializable,
        Model::Linearizable,
        Model::Sequential,
        Model::Causal,
        Model::Pram,
        Model::ReadYourWrites,
        Model::MonotonicReads,
        Model::MonotonicWrites,
        Model::WritesFollowReads,
        Model::ConsistentView,
        Model::ReadAtomic,
        Model::PrefixConsistency,
        Model::StrongSessionSnapshotIsolation,
    ];
    fn implies_directly(self) -> &'static [Model] {
        use Model::*;
        match self {
            StrictSerializable => &[StrongSessionSerializable, Linearizable],
            StrongSessionSerializable => &[Serializable],
            Serializable => &[RepeatableRead, ConsistentView],
            RepeatableRead => &[CursorStability],
            CursorStability => &[ReadCommitted],
            StrongSnapshotIsolation => &[StrongSessionSnapshotIsolation],
            StrongSessionSnapshotIsolation => &[SnapshotIsolation],
            SnapshotIsolation => &[MonotonicAtomicView, ConsistentView, PrefixConsistency],
            PrefixConsistency => &[ReadAtomic],
            ReadAtomic => &[MonotonicAtomicView],
            ConsistentView => &[ReadCommitted],
            MonotonicAtomicView => &[ReadCommitted],
            ReadCommitted => &[ReadUncommitted],
            Linearizable => &[Sequential],
            Sequential => &[Causal],
            Causal => &[Pram, WritesFollowReads],
            Pram => &[ReadYourWrites, MonotonicReads, MonotonicWrites],
            ReadUncommitted | ReadYourWrites | MonotonicReads | MonotonicWrites
            | WritesFollowReads => &[],
        }
    }
    #[must_use]
    pub fn implies(self, other: Model) -> bool {
        let mut stack = vec![self];
        let mut seen = 0u32;
        while let Some(m) = stack.pop() {
            if m == other {
                return true;
            }
            let bit = 1u32 << (m as u32);
            if seen & bit == 0 {
                seen |= bit;
                stack.extend_from_slice(m.implies_directly());
            }
        }
        false
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FaultClass {
    Kill,
    PowerLoss,
    Pause,
    Partition,
    ClockJump,
    DiskFull,
    IoError,
}
impl FaultClass {
    pub const ALL: [FaultClass; 7] = [
        FaultClass::Kill,
        FaultClass::PowerLoss,
        FaultClass::Pause,
        FaultClass::Partition,
        FaultClass::ClockJump,
        FaultClass::DiskFull,
        FaultClass::IoError,
    ];
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            FaultClass::Kill => "kill",
            FaultClass::PowerLoss => "power-loss",
            FaultClass::Pause => "pause",
            FaultClass::Partition => "partition",
            FaultClass::ClockJump => "clock-jump",
            FaultClass::DiskFull => "disk-full",
            FaultClass::IoError => "io-error",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Survival {
    Nothing,
    Atomic,
    Prefix,
    Synced,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SurvivalClause {
    pub fault: FaultClass,
    pub scope: Scope,
    pub level: Survival,
    #[serde(default)]
    pub may_refuse_open: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Damage {
    BitFlip,
    Torn,
    Misdirected,
    Stale,
    Unreadable,
    Metadata,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Response {
    Undefined,
    Detect,
    Repair,
}
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum TimestampOrder {
    #[default]
    None,
    PerSession,
    Strict,
}
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Contract {
    #[serde(default)]
    pub consistency: Vec<(String, Model)>,
    #[serde(default)]
    pub survival: Vec<SurvivalClause>,
    #[serde(default)]
    pub damage: Vec<(Damage, Response)>,
    #[serde(default)]
    pub timestamps: TimestampOrder,
    #[serde(default, with = "millis")]
    pub progress: Option<Duration>,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "clause")]
pub enum Weakness {
    Consistency { mode: String, pinned: Model, declared: Option<Model> },
    Survival { pinned: SurvivalClause, declared: Option<SurvivalClause> },
    Damage { damage: Damage, pinned: Response, declared: Response },
    Timestamps { pinned: TimestampOrder, declared: TimestampOrder },
    Progress { pinned_ms: u64, declared_ms: Option<u64> },
}
impl Contract {
    #[must_use]
    pub fn model(&self, mode: &str) -> Option<Model> {
        self.consistency.iter().find(|(m, _)| m == mode).map(|(_, model)| *model)
    }
    #[must_use]
    pub fn survival(&self, fault: FaultClass, scope: Scope) -> Option<SurvivalClause> {
        self.survival.iter().copied().find(|c| c.fault == fault && c.scope == scope)
    }
    #[must_use]
    pub fn combined(
        &self,
        classes: &[FaultClass],
        touched: usize,
        n: usize,
    ) -> Option<SurvivalClause> {
        let covering = |class: FaultClass| {
            self.survival
                .iter()
                .copied()
                .filter(|c| c.fault == class)
                .filter_map(|c| c.scope.size(n).filter(|&k| k >= touched).map(|k| (k, c.scope, c)))
                .min_by_key(|&(k, scope, _)| (k, scope))
                .map(|(_, _, clause)| clause)
        };
        let weaker = |a: &SurvivalClause, b: &SurvivalClause| {
            (a.level, !a.may_refuse_open) < (b.level, !b.may_refuse_open)
        };
        let mut best: Option<SurvivalClause> = None;
        for class in FaultClass::ALL.into_iter().filter(|c| classes.contains(c)) {
            let clause = covering(class)?;
            if best.is_none_or(|b| weaker(&clause, &b)) {
                best = Some(clause);
            }
        }
        best
    }
    #[must_use]
    pub fn response(&self, damage: Damage) -> Response {
        self.damage.iter().find(|(d, _)| *d == damage).map_or(Response::Undefined, |(_, r)| *r)
    }
    #[must_use]
    pub fn detects(&self, damage: Damage) -> bool {
        self.response(damage) >= Response::Detect
    }
    #[must_use]
    pub fn weaknesses_against(&self, pinned: &Contract) -> Vec<Weakness> {
        let mut out = Vec::new();
        for (mode, want) in &pinned.consistency {
            let got = self.model(mode);
            if !got.is_some_and(|g| g.implies(*want)) {
                out.push(Weakness::Consistency {
                    mode: mode.clone(),
                    pinned: *want,
                    declared: got,
                });
            }
        }
        for want in &pinned.survival {
            let got = self.survival(want.fault, want.scope);
            let ok = got.is_some_and(|g| {
                g.level >= want.level && (!g.may_refuse_open || want.may_refuse_open)
            });
            if !ok {
                out.push(Weakness::Survival { pinned: *want, declared: got });
            }
        }
        for (damage, want) in &pinned.damage {
            let got = self.response(*damage);
            if got < *want {
                out.push(Weakness::Damage { damage: *damage, pinned: *want, declared: got });
            }
        }
        if self.timestamps < pinned.timestamps {
            out.push(Weakness::Timestamps { pinned: pinned.timestamps, declared: self.timestamps });
        }
        if let Some(want) = pinned.progress
            && !self.progress.is_some_and(|got| got <= want)
        {
            out.push(Weakness::Progress {
                pinned_ms: millis::of(want),
                declared_ms: self.progress.map(millis::of),
            });
        }
        out.sort();
        out
    }
}
mod millis {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;
    pub(super) fn of(d: Duration) -> u64 {
        u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
    }
    pub(super) fn serialize<S: Serializer>(d: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            Some(d) => s.serialize_some(&of(*d)),
            None => s.serialize_none(),
        }
    }
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Duration>, D::Error> {
        Ok(Option::<u64>::deserialize(d)?.map(Duration::from_millis))
    }
}
