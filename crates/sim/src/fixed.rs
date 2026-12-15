use crate::config::{Config, CrashMode, Kind, Shape};
use crate::known::Sim;
use crate::run::{PStep, Run};
use random::{Choices, Stream};
use types::Survival;
const SEED: u64 = 0x7a68_7169;
fn scripted(kind: Kind, survival: Survival, may_refuse: bool) -> Config {
    let mut c = Config::new(kind, Shape::ListAppend).with_contract(survival, may_refuse);
    c.info_rate = 0.0;
    c.abort_rate = 0.0;
    c.stale_read_rate = 0.0;
    c
}
fn with_run(cfg: Config, script: impl FnOnce(&mut Run<'_>)) -> Sim {
    let mut ch = Choices::live(Stream::root(SEED).fork("sim"));
    let mut run = Run::new(cfg, &mut ch);
    script(&mut run);
    run.finish()
}
#[must_use]
pub fn write_skew() -> Sim {
    with_run(scripted(Kind::Snapshot, Survival::Synced, false), |r| {
        r.script_serial(0, &[PStep::Append(0), PStep::Append(1)]);
        let a = r.script_begin(0, &[PStep::Read(0), PStep::Append(1)]);
        let b = r.script_begin(1, &[PStep::Read(1), PStep::Append(0)]);
        r.script_step(a, 3);
        r.script_step(b, 3);
        r.script_step(a, 1);
        r.script_step(b, 1);
    })
}
#[must_use]
pub fn lost_update() -> Sim {
    with_run(scripted(Kind::SnapshotNoFcw, Survival::Synced, false), |r| {
        r.script_serial(0, &[PStep::Append(0)]);
        let a = r.script_begin(0, &[PStep::Append(0)]);
        let b = r.script_begin(1, &[PStep::Append(0)]);
        r.script_step(a, 2);
        r.script_step(b, 2);
        r.script_step(a, 1);
        r.script_serial(2, &[PStep::Read(0)]);
        r.script_step(b, 1);
    })
}
#[must_use]
pub fn dirty_write() -> Sim {
    with_run(scripted(Kind::NoControl, Survival::Synced, false), |r| {
        let a = r.script_begin(0, &[PStep::Append(0), PStep::Append(1)]);
        let b = r.script_begin(1, &[PStep::Append(1), PStep::Append(0)]);
        r.script_step(a, 2);
        r.script_step(b, 4);
        r.script_step(a, 3);
        r.script_step(b, 1);
    })
}
#[must_use]
pub fn stale_read() -> Sim {
    with_run(scripted(Kind::Serializable, Survival::Synced, false), |r| {
        r.script_serial(0, &[PStep::Append(0)]);
        r.script_serial(0, &[PStep::Append(0)]);
        let reader = r.script_begin(1, &[PStep::Read(0)]);
        r.script_lag(reader, 1);
        r.script_step(reader, 2);
    })
}
fn crash_scenario(mode: CrashMode, survival: Survival, may_refuse: bool) -> Sim {
    with_run(scripted(Kind::StrictSerializable, survival, may_refuse), |r| {
        r.script_serial(0, &[PStep::Append(0)]);
        r.script_serial(1, &[PStep::Append(1)]);
        r.script_serial(2, &[PStep::Append(2), PStep::Append(3)]);
        r.script_crash(mode);
    })
}
#[must_use]
pub fn lost_suffix(survival: Survival) -> Sim {
    crash_scenario(CrashMode::LoseSuffix, survival, false)
}
#[must_use]
pub fn lost_middle(survival: Survival) -> Sim {
    crash_scenario(CrashMode::LoseMiddle, survival, false)
}
#[must_use]
pub fn torn(survival: Survival) -> Sim {
    crash_scenario(CrashMode::Tear, survival, false)
}
#[must_use]
pub fn resurrected(survival: Survival) -> Sim {
    crash_scenario(CrashMode::Resurrect, survival, false)
}
#[must_use]
pub fn refused(may_refuse_open: bool) -> Sim {
    crash_scenario(CrashMode::Refuse, Survival::Synced, may_refuse_open)
}
#[must_use]
pub fn named() -> Vec<(&'static str, Sim)> {
    vec![
        ("write-skew", write_skew()),
        ("lost-update", lost_update()),
        ("dirty-write", dirty_write()),
        ("stale-read", stale_read()),
        ("lost-suffix", lost_suffix(Survival::Prefix)),
        ("lost-middle", lost_middle(Survival::Prefix)),
        ("torn", torn(Survival::Atomic)),
        ("resurrected", resurrected(Survival::Synced)),
        ("refused", refused(false)),
    ]
}
