use disk::policy::{Action, FsOp, OpCtx, Policy};
use random::Stream;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use types::{FaultKey, FileClass, FsOpKind, NodePhase};
const PAGE: u64 = 4096;
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskKillConfig {
    pub at: BTreeSet<FsOpKind>,
    pub chance: f64,
    pub recovery: f64,
}
#[derive(Debug)]
pub struct DiskKill {
    cfg: DiskKillConfig,
    root: Stream,
    incarnation: Option<u64>,
    written: BTreeMap<String, BTreeSet<u64>>,
    last_class: Option<Option<FileClass>>,
    kills: Vec<(FaultKey, u32)>,
}
impl DiskKill {
    #[must_use]
    pub fn new(cfg: DiskKillConfig, root: Stream) -> DiskKill {
        DiskKill {
            cfg,
            root,
            incarnation: None,
            written: BTreeMap::new(),
            last_class: None,
            kills: Vec::new(),
        }
    }
    #[must_use]
    pub fn score_of(&self, key: &FaultKey) -> Option<u32> {
        self.kills.iter().rev().find(|(k, _)| k == key).map(|(_, s)| *s)
    }
    fn follow(&mut self, op: &FsOp) {
        let below = |p: &str, dir: &str| {
            p == dir || p.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
        };
        match (op.kind, op.to.as_deref()) {
            (FsOpKind::Create | FsOpKind::Unlink, _) => {
                self.written.remove(&op.path);
            }
            (FsOpKind::Truncate, _) => {
                let keep = op.offset.div_ceil(PAGE);
                if let Some(pages) = self.written.get_mut(&op.path) {
                    pages.retain(|p| *p < keep);
                }
            }
            (FsOpKind::Rename, Some(to)) => {
                let moved: Vec<(String, BTreeSet<u64>)> = self
                    .written
                    .iter()
                    .filter(|(p, _)| below(p, &op.path))
                    .map(|(p, pages)| (format!("{to}{}", &p[op.path.len()..]), pages.clone()))
                    .collect();
                self.written.retain(|p, _| !below(p, &op.path) && !below(p, to));
                self.written.extend(moved);
            }
            (FsOpKind::Link, Some(to)) => {
                let pages = self.written.get(&op.path).cloned().unwrap_or_default();
                self.written.insert(to.to_string(), pages);
            }
            _ => {}
        }
    }
    fn score(&mut self, op: &FsOp, ctx: &OpCtx) -> u32 {
        self.follow(op);
        let mut s = 1;
        if op.kind.is_namespace() {
            s += 1;
        }
        if op.kind == FsOpKind::Write && op.len > 0 {
            let first = op.offset / PAGE;
            let last = (op.offset + op.len - 1) / PAGE;
            let pages = self.written.entry(op.path.clone()).or_default();
            if (first..=last).any(|p| pages.contains(&p)) {
                s += 1;
            }
            pages.extend(first..=last);
            if last > first {
                s += 1;
            }
            let class = ctx.key.class.clone();
            if self.last_class.as_ref().is_some_and(|c| *c != class) {
                s += 1;
            }
            self.last_class = Some(class);
        }
        s
    }
}
impl Policy for DiskKill {
    fn decide(&mut self, op: &FsOp, ctx: &OpCtx) -> Action {
        if self.incarnation != Some(ctx.incarnation) {
            self.incarnation = Some(ctx.incarnation);
            self.written.clear();
            self.last_class = None;
        }
        let score = self.score(op, ctx);
        if !self.cfg.at.contains(&op.kind) {
            return Action::Pass;
        }
        let base =
            if ctx.phase == NodePhase::Recovering { self.cfg.recovery } else { self.cfg.chance };
        let c = &mut crate::keyed::at_op(&self.root, ctx);
        if !c.chance((base * f64::from(score)).min(1.0)) {
            return Action::Pass;
        }
        self.kills.push((ctx.key.clone(), score));
        match op.kind {
            FsOpKind::Write if op.len > 1 => match c.choose(3) {
                0 => Action::KillBefore,
                1 => Action::KillAfter,
                _ => Action::TornWrite(1 + c.choose(op.len - 1)),
            },
            _ => {
                if c.chance(0.5) {
                    Action::KillBefore
                } else {
                    Action::KillAfter
                }
            }
        }
    }
}
