use disk::policy::{Action, Errno, FsOp, OpCtx, Policy, Then};
use random::Stream;
use serde::{Deserialize, Serialize};
use types::FsOpKind;
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct IoErrorConfig {
    pub errno: f64,
    pub short_write: f64,
    pub writeback: f64,
    pub evict: f64,
    pub journal_failure: f64,
}
impl Default for IoErrorConfig {
    fn default() -> IoErrorConfig {
        IoErrorConfig {
            errno: 0.005,
            short_write: 0.005,
            writeback: 0.02,
            evict: 0.05,
            journal_failure: 0.0005,
        }
    }
}
#[derive(Debug)]
pub struct IoError {
    cfg: IoErrorConfig,
    root: Stream,
}
impl IoError {
    #[must_use]
    pub fn new(cfg: IoErrorConfig, root: Stream) -> IoError {
        IoError { cfg, root }
    }
}
fn changes(kind: FsOpKind) -> bool {
    kind.is_namespace()
        || matches!(kind, FsOpKind::Write | FsOpKind::Truncate | FsOpKind::Fallocate)
}
impl Policy for IoError {
    fn decide(&mut self, op: &FsOp, ctx: &OpCtx) -> Action {
        let c = &mut crate::keyed::at_op(&self.root, ctx);
        let cfg = self.cfg;
        if changes(op.kind) && c.chance(cfg.journal_failure) {
            return Action::JournalFailure(if c.chance(0.5) { Then::ReadOnly } else { Then::Dead });
        }
        match op.kind {
            FsOpKind::Write => {
                if c.chance(cfg.errno) {
                    Action::Errno(Errno::Io)
                } else if op.len > 1 && c.chance(cfg.short_write) {
                    Action::ShortWrite(1 + c.choose(op.len - 1))
                } else {
                    Action::Pass
                }
            }
            FsOpKind::Fsync | FsOpKind::Fdatasync if c.chance(cfg.writeback) => {
                Action::WritebackError(Errno::Io)
            }
            FsOpKind::Read if c.chance(cfg.evict) => Action::Evict,
            k if changes(k) && c.chance(cfg.errno) => Action::Errno(Errno::Io),
            _ => Action::Pass,
        }
    }
}
