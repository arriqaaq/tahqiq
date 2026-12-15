use crate::classes::FileClasses;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;
use types::{FaultKey, FsOpKind, NodePhase};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Errno {
    Io,
    NoSpace,
    ReadOnly,
    Quota,
    Again,
    Interrupted,
    Permission,
}
impl Errno {
    #[must_use]
    pub fn raw(self) -> i32 {
        match self {
            Errno::Permission => 1,
            Errno::Interrupted => 4,
            Errno::Io => 5,
            Errno::Again => 11,
            Errno::NoSpace => 28,
            Errno::ReadOnly => 30,
            Errno::Quota => 122,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Then {
    ReadOnly,
    Dead,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "action", content = "arg")]
pub enum Action {
    Pass,
    Errno(Errno),
    WritebackError(Errno),
    Delay(Duration),
    KillBefore,
    KillAfter,
    ShortWrite(u64),
    TornWrite(u64),
    JournalFailure(Then),
    Evict,
    DamageAfter,
    Corrupt(types::ReadDamage),
    Misdirect,
    Lose,
}
impl Action {
    #[must_use]
    pub fn kills(self) -> bool {
        matches!(self, Action::KillBefore | Action::KillAfter | Action::TornWrite(_))
    }
    #[must_use]
    pub fn fails(self) -> bool {
        matches!(self, Action::Errno(_) | Action::WritebackError(_) | Action::JournalFailure(_))
    }
    #[must_use]
    pub fn class(self) -> Option<types::FaultClass> {
        use types::FaultClass;
        match self {
            Action::Errno(Errno::NoSpace | Errno::Quota)
            | Action::WritebackError(Errno::NoSpace | Errno::Quota) => Some(FaultClass::DiskFull),
            Action::Errno(_)
            | Action::WritebackError(_)
            | Action::JournalFailure(_)
            | Action::ShortWrite(_)
            | Action::Evict => Some(FaultClass::IoError),
            Action::KillBefore | Action::KillAfter | Action::TornWrite(_) => Some(FaultClass::Kill),
            Action::Pass
            | Action::Delay(_)
            | Action::DamageAfter
            | Action::Corrupt(_)
            | Action::Misdirect
            | Action::Lose => None,
        }
    }
    #[must_use]
    pub fn fits(self, kind: FsOpKind) -> bool {
        match self {
            Action::WritebackError(_) => {
                matches!(kind, FsOpKind::Fsync | FsOpKind::Fdatasync)
            }
            Action::ShortWrite(_) | Action::TornWrite(_) => kind == FsOpKind::Write,
            Action::Corrupt(_) => kind == FsOpKind::Read,
            Action::Misdirect | Action::Lose => kind == FsOpKind::Write,
            _ => true,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsOp {
    pub kind: FsOpKind,
    pub path: String,
    pub to: Option<String>,
    pub offset: u64,
    pub len: u64,
}
impl FsOp {
    pub fn new(kind: FsOpKind, path: impl Into<String>) -> FsOp {
        FsOp { kind, path: path.into(), to: None, offset: 0, len: 0 }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpCtx {
    pub key: FaultKey,
    pub phase: NodePhase,
    pub incarnation: u64,
    pub damaged: bool,
    pub grows: u64,
}
pub trait Policy: Send {
    fn decide(&mut self, op: &FsOp, ctx: &OpCtx) -> Action;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FaultRecord {
    pub action: Action,
    pub score: Option<u32>,
}
#[derive(Debug)]
pub struct Shared<P>(pub std::sync::Arc<std::sync::Mutex<P>>);
impl<P: Policy> Policy for Shared<P> {
    fn decide(&mut self, op: &FsOp, ctx: &OpCtx) -> Action {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).decide(op, ctx)
    }
}
#[derive(Debug, Clone, Copy, Default)]
pub struct Honest;
impl Policy for Honest {
    fn decide(&mut self, _: &FsOp, _: &OpCtx) -> Action {
        Action::Pass
    }
}
#[derive(Default)]
pub struct Stack {
    policies: Vec<Box<dyn Policy>>,
}
impl Stack {
    #[must_use]
    pub fn new() -> Stack {
        Stack::default()
    }
    #[must_use]
    pub fn with(mut self, p: impl Policy + 'static) -> Stack {
        self.policies.push(Box::new(p));
        self
    }
}
impl std::fmt::Debug for Stack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Stack({} policies)", self.policies.len())
    }
}
impl Policy for Stack {
    fn decide(&mut self, op: &FsOp, ctx: &OpCtx) -> Action {
        let mut chosen = Action::Pass;
        for p in &mut self.policies {
            let a = p.decide(op, ctx);
            if chosen == Action::Pass && a != Action::Pass {
                chosen = a;
            }
        }
        chosen
    }
}
type Exact = (FsOpKind, String, u64);
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Matches {
    pub exact: u64,
    pub by_class: u64,
    pub unmatched: u64,
}
impl std::ops::Add for Matches {
    type Output = Matches;
    fn add(self, o: Matches) -> Matches {
        Matches {
            exact: self.exact + o.exact,
            by_class: self.by_class + o.by_class,
            unmatched: self.unmatched + o.unmatched,
        }
    }
}
#[derive(Debug, Clone, Default)]
pub struct ByKey {
    exact: BTreeMap<Exact, Action>,
    by_class: BTreeMap<(FsOpKind, String, u64), std::collections::BTreeSet<Exact>>,
    matched: (u64, u64),
}
impl ByKey {
    #[must_use]
    pub fn new() -> ByKey {
        ByKey::default()
    }
    #[must_use]
    pub fn at(mut self, key: &FaultKey, action: Action) -> ByKey {
        let exact = (key.op, key.path.clone(), key.nth);
        self.exact.insert(exact.clone(), action);
        if let Some(c) = &key.class {
            self.by_class.entry((key.op, c.0.clone(), key.nth)).or_default().insert(exact);
        }
        self
    }
    #[must_use]
    pub fn matches(&self) -> Matches {
        Matches {
            exact: self.matched.0,
            by_class: self.matched.1,
            unmatched: self.exact.len() as u64,
        }
    }
    fn take(&mut self, exact: &Exact, class: Option<&str>) -> Option<Action> {
        let a = self.exact.remove(exact)?;
        if let Some(c) = class {
            let k = (exact.0, c.to_string(), exact.2);
            if let Some(set) = self.by_class.get_mut(&k) {
                set.remove(exact);
                if set.is_empty() {
                    self.by_class.remove(&k);
                }
            }
        }
        Some(a)
    }
}
impl Policy for ByKey {
    fn decide(&mut self, _: &FsOp, ctx: &OpCtx) -> Action {
        let k = &ctx.key;
        let class = k.class.as_ref().map(|c| c.0.as_str());
        if let Some(a) = self.take(&(k.op, k.path.clone(), k.nth), class) {
            self.matched.0 += 1;
            return a;
        }
        let Some(c) = class else { return Action::Pass };
        let first =
            self.by_class.get(&(k.op, c.to_string(), k.nth)).and_then(|set| set.first().cloned());
        match first.and_then(|e| self.take(&e, Some(c))) {
            Some(a) => {
                self.matched.1 += 1;
                a
            }
            None => Action::Pass,
        }
    }
}
#[derive(Debug, Clone, Default)]
pub struct ByIncarnation {
    scripts: BTreeMap<u64, ByKey>,
}
impl ByIncarnation {
    #[must_use]
    pub fn new() -> ByIncarnation {
        ByIncarnation::default()
    }
    #[must_use]
    pub fn at(mut self, incarnation: u64, key: &FaultKey, action: Action) -> ByIncarnation {
        let script = self.scripts.remove(&incarnation).unwrap_or_default();
        self.scripts.insert(incarnation, script.at(key, action));
        self
    }
    #[must_use]
    pub fn matches(&self) -> Matches {
        self.scripts.values().map(ByKey::matches).fold(Matches::default(), |a, b| a + b)
    }
}
impl Policy for ByIncarnation {
    fn decide(&mut self, op: &FsOp, ctx: &OpCtx) -> Action {
        match self.scripts.get_mut(&ctx.incarnation) {
            Some(script) => script.decide(op, ctx),
            None => Action::Pass,
        }
    }
}
#[derive(Debug, Clone, Default)]
pub struct Keys {
    classes: FileClasses,
    seen: BTreeMap<(FsOpKind, String), u64>,
}
impl Keys {
    #[must_use]
    pub fn new(classes: FileClasses) -> Keys {
        Keys { classes, seen: BTreeMap::new() }
    }
    pub fn next(&mut self, kind: FsOpKind, path: &str) -> FaultKey {
        let n = self.seen.entry((kind, path.to_string())).or_default();
        let nth = *n;
        *n += 1;
        FaultKey { op: kind, path: path.to_string(), class: self.classes.class_of(path), nth }
    }
    #[must_use]
    pub fn classes(&self) -> &FileClasses {
        &self.classes
    }
    pub fn set_classes(&mut self, classes: FileClasses) {
        self.classes = classes;
    }
    pub fn launch(&mut self) {
        self.seen.clear();
    }
}
