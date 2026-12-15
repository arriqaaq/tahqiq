use disk::policy::{Action, Errno, FsOp, OpCtx, Policy};
use random::Stream;
use serde::{Deserialize, Serialize};
use types::{FsOpKind, NodePhase};
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DiskFullConfig {
    pub chance: f64,
    pub hold: [u64; 2],
}
impl Default for DiskFullConfig {
    fn default() -> DiskFullConfig {
        DiskFullConfig { chance: 0.002, hold: [20, 200] }
    }
}
#[derive(Debug)]
pub struct DiskFull {
    cfg: DiskFullConfig,
    root: Stream,
    left: Option<u64>,
}
impl DiskFull {
    #[must_use]
    pub fn new(cfg: DiskFullConfig, root: Stream) -> DiskFull {
        DiskFull { cfg, root, left: None }
    }
    #[must_use]
    pub fn full(&self) -> bool {
        self.left.is_some()
    }
}
impl Policy for DiskFull {
    fn decide(&mut self, op: &FsOp, ctx: &OpCtx) -> Action {
        if let Some(left) = self.left {
            let frees = matches!(op.kind, FsOpKind::Truncate | FsOpKind::Unlink);
            if frees || left == 0 {
                self.left = None;
            } else {
                self.left = Some(left - 1);
            }
        } else if matches!(ctx.phase, NodePhase::Serving | NodePhase::Recovering) {
            let c = &mut crate::keyed::at_op(&self.root, ctx);
            if c.chance(self.cfg.chance) {
                let [lo, hi] = self.cfg.hold;
                self.left = Some(c.range(lo, hi));
            }
        }
        if self.left.is_some() && ctx.grows > 0 {
            Action::Errno(Errno::NoSpace)
        } else {
            Action::Pass
        }
    }
}
