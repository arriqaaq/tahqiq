use crate::{ControlKind, Op, OpKind, Refusal};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Capabilities {
    pub ops: BTreeSet<OpKind>,
    pub autocommit: BTreeSet<OpKind>,
    pub modes: BTreeSet<String>,
    pub controls: BTreeSet<ControlKind>,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "lacks", rename_all = "kebab-case")]
pub enum Lack {
    Op { op: OpKind },
    Autocommit { op: OpKind },
    Mode { mode: String },
    Control { control: ControlKind },
}
impl Capabilities {
    #[must_use]
    pub fn serves_control(&self, control: ControlKind) -> bool {
        control.always_served() || self.controls.contains(&control)
    }
    pub fn admits(&self, op: &Op, in_txn: bool) -> Result<(), Refusal> {
        let kind = op.kind();
        if kind.is_data() {
            let (set, place) = if in_txn {
                (&self.ops, "inside a transaction")
            } else {
                (&self.autocommit, "outside a transaction")
            };
            return if set.contains(&kind) {
                Ok(())
            } else {
                Err(Refusal::not_supported(format!("{kind} {place}")))
            };
        }
        if !self.ops.contains(&kind) {
            return Err(Refusal::not_supported(kind.name()));
        }
        match op {
            Op::Begin { mode, .. } => {
                if !self.modes.contains(mode) {
                    Err(Refusal::not_supported(format!("mode {mode:?}")))
                } else if in_txn {
                    Err(Refusal::bad_call("begin inside a transaction"))
                } else {
                    Ok(())
                }
            }
            Op::Commit | Op::Publish | Op::Savepoint | Op::RollbackTo | Op::Release if !in_txn => {
                Err(Refusal::bad_call(format!("{kind} outside a transaction")))
            }
            _ => Ok(()),
        }
    }
    #[must_use]
    pub fn lacks(&self, needs: &Capabilities) -> Vec<Lack> {
        let mut out = Vec::new();
        out.extend(needs.ops.difference(&self.ops).map(|&op| Lack::Op { op }));
        out.extend(
            needs.autocommit.difference(&self.autocommit).map(|&op| Lack::Autocommit { op }),
        );
        out.extend(needs.modes.difference(&self.modes).map(|m| Lack::Mode { mode: m.clone() }));
        out.extend(
            needs
                .controls
                .iter()
                .filter(|c| !self.serves_control(**c))
                .map(|&control| Lack::Control { control }),
        );
        out
    }
}
