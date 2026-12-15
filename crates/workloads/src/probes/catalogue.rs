use history::certificate::{CycleBase, CycleClass, DirectKind, OrderKind};
use serde::{Deserialize, Serialize};
pub const SLOTS: u8 = 4;
const X: u8 = 0;
const Y: u8 = 1;
const BYSTANDER: u8 = 2;
const T1: u8 = 0;
const T2: u8 = 1;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Begin,
    Read(u8),
    Write(u8),
    Scan,
    Commit,
    Abort,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Shown {
    Cycle(CycleClass),
    Direct(DirectKind),
}
impl Shown {
    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Shown::Cycle(c) => c.name(),
            Shown::Direct(DirectKind::G1a) => "G1a".into(),
            Shown::Direct(DirectKind::G1b) => "G1b".into(),
            Shown::Direct(DirectKind::LostUpdate) => "lost-update".into(),
            Shown::Direct(d) => format!("{d:?}"),
        }
    }
}
const fn cycle(base: CycleBase, item: bool) -> Shown {
    Shown::Cycle(CycleClass { base, item, order: OrderKind::None })
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    G0,
    G1a,
    G1b,
    G1c,
    LostUpdate,
    ReadSkew,
    WriteSkew,
    PhantomSkew,
    Pmp,
}
impl Kind {
    pub const ALL: [Kind; 9] = [
        Kind::G0,
        Kind::G1a,
        Kind::G1b,
        Kind::G1c,
        Kind::LostUpdate,
        Kind::ReadSkew,
        Kind::WriteSkew,
        Kind::PhantomSkew,
        Kind::Pmp,
    ];
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Kind::G0 => "g0",
            Kind::G1a => "g1a",
            Kind::G1b => "g1b",
            Kind::G1c => "g1c",
            Kind::LostUpdate => "lost-update",
            Kind::ReadSkew => "read-skew",
            Kind::WriteSkew => "write-skew",
            Kind::PhantomSkew => "phantom-skew",
            Kind::Pmp => "pmp",
        }
    }
    #[must_use]
    pub fn anomaly(self) -> Shown {
        match self {
            Kind::G0 => cycle(CycleBase::G0, false),
            Kind::G1a => Shown::Direct(DirectKind::G1a),
            Kind::G1b => Shown::Direct(DirectKind::G1b),
            Kind::G1c => cycle(CycleBase::G1c, false),
            Kind::LostUpdate => Shown::Direct(DirectKind::LostUpdate),
            Kind::ReadSkew => cycle(CycleBase::GSingle, true),
            Kind::WriteSkew => cycle(CycleBase::G2, true),
            Kind::PhantomSkew => cycle(CycleBase::G2, false),
            Kind::Pmp => cycle(CycleBase::GSingle, false),
        }
    }
    #[must_use]
    pub fn script(self) -> &'static [(u8, Step)] {
        use Step::{Abort, Begin, Commit, Read, Scan, Write};
        match self {
            Kind::G0 => &[
                (T1, Begin),
                (T2, Begin),
                (T1, Write(X)),
                (T2, Write(X)),
                (T2, Write(Y)),
                (T1, Write(Y)),
                (T1, Commit),
                (T2, Commit),
            ],
            Kind::G1a => &[
                (T1, Begin),
                (T2, Begin),
                (T1, Write(X)),
                (T2, Read(X)),
                (T1, Abort),
                (T2, Read(X)),
                (T2, Commit),
            ],
            Kind::G1b => &[
                (T1, Begin),
                (T2, Begin),
                (T1, Write(X)),
                (T2, Read(X)),
                (T1, Write(X)),
                (T1, Commit),
                (T2, Read(X)),
                (T2, Commit),
            ],
            Kind::G1c => &[
                (T1, Begin),
                (T2, Begin),
                (T1, Write(X)),
                (T2, Write(Y)),
                (T1, Read(Y)),
                (T2, Read(X)),
                (T1, Commit),
                (T2, Commit),
            ],
            Kind::LostUpdate => &[
                (T1, Begin),
                (T2, Begin),
                (T1, Read(X)),
                (T2, Read(X)),
                (T1, Write(X)),
                (T2, Write(X)),
                (T1, Commit),
                (T2, Commit),
            ],
            Kind::ReadSkew => &[
                (T1, Begin),
                (T2, Begin),
                (T1, Read(X)),
                (T2, Read(X)),
                (T2, Write(X)),
                (T2, Read(Y)),
                (T2, Write(Y)),
                (T2, Commit),
                (T1, Read(Y)),
                (T1, Commit),
            ],
            Kind::WriteSkew => &[
                (T1, Begin),
                (T2, Begin),
                (T1, Read(X)),
                (T1, Read(Y)),
                (T2, Read(X)),
                (T2, Read(Y)),
                (T1, Write(X)),
                (T2, Write(Y)),
                (T1, Commit),
                (T2, Commit),
            ],
            Kind::PhantomSkew => &[
                (T1, Begin),
                (T2, Begin),
                (T1, Scan),
                (T2, Scan),
                (T1, Write(X)),
                (T2, Write(Y)),
                (T1, Commit),
                (T2, Commit),
            ],
            Kind::Pmp => &[
                (T1, Begin),
                (T2, Begin),
                (T1, Scan),
                (T2, Write(X)),
                (T2, Commit),
                (T1, Scan),
                (T1, Commit),
            ],
        }
    }
    pub(crate) fn cursor(self) -> crate::script::Script {
        crate::script::Script::new(self.script().iter().map(|(r, _)| *r).collect())
    }
    #[must_use]
    pub fn roles(self) -> u8 {
        self.script().iter().map(|(r, _)| r + 1).max().unwrap_or(0)
    }
    pub fn steps_of(self, role: u8) -> impl Iterator<Item = (usize, Step)> {
        self.script()
            .iter()
            .enumerate()
            .filter(move |(_, (r, _))| *r == role)
            .map(|(i, (_, s))| (i, *s))
    }
    #[must_use]
    pub fn writes(self, role: u8) -> bool {
        self.steps_of(role).any(|(_, s)| matches!(s, Step::Write(_)))
    }
    #[must_use]
    pub fn setup(self) -> &'static [u8] {
        if self.scans() { &[BYSTANDER] } else { &[X, Y] }
    }
    #[must_use]
    pub fn scans(self) -> bool {
        self.script().iter().any(|(_, s)| matches!(s, Step::Scan))
    }
}
