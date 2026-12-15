pub const ACK_BEFORE_SYNC: &str = "ack-before-sync";
pub const SKIP_FSYNC: &str = "skip-fsync";
pub const HALF_COMMIT: &str = "half-commit";
pub const STALE_READ: &str = "stale-read";
pub const RESURRECT: &str = "resurrect";
pub const LOST_UPDATE: &str = "lost-update";
pub const TORN_ACCEPT: &str = "torn-accept";
pub const MEMORY_ONLY: &str = "memory-only";
pub const STALL_WRITES: &str = "stall-writes";
pub const SPURIOUS_RESTART: &str = "spurious-restart";
pub const HANG_ON_OPEN: &str = "hang-on-open";
pub const PANIC_ON_COMMIT: &str = "panic-on-commit";
pub const SKIP_CRC_ON_OPEN: &str = "skip-crc-on-open";
pub const TRUST_THE_LOG: &str = "trust-the-log";
pub const ACK_ON_FULL_DISK: &str = "ack-on-full-disk";
pub const REFUSE_OPEN: &str = "refuse-open";
pub const CLOCK_REGRESS: &str = "clock-regress";
pub const SCAN_PAST_RANGE: &str = "scan-past-range";
pub const SCAN_REPEAT: &str = "scan-repeat";
pub const SCAN_MISORDER: &str = "scan-misorder";
pub const SCAN_OVER_LIMIT: &str = "scan-over-limit";
pub const RANGE_DELETE_KEEPS_LAST: &str = "range-delete-keeps-last";
pub const COUNT_OFF_BY_ONE: &str = "count-off-by-one";
pub const SCAN_IGNORES_OWN_WRITES: &str = "scan-ignores-own-writes";
pub const RYW_MISS: &str = "ryw-miss";
pub const ROLLBACK_IGNORED: &str = "rollback-ignored";
pub const ACK_IGNORES_DEPS: &str = "ack-ignores-deps";
pub const CHECKPOINT_DROPS_LAST: &str = "checkpoint-drops-last";
pub const UPGRADE_STARTS_EMPTY: &str = "upgrade-starts-empty";
pub const RENAME_BEFORE_FSYNC: &str = "rename-before-fsync";
pub const ALL: [&str; 30] = [
    ACK_BEFORE_SYNC,
    ACK_IGNORES_DEPS,
    ACK_ON_FULL_DISK,
    CHECKPOINT_DROPS_LAST,
    CLOCK_REGRESS,
    COUNT_OFF_BY_ONE,
    HALF_COMMIT,
    HANG_ON_OPEN,
    LOST_UPDATE,
    MEMORY_ONLY,
    PANIC_ON_COMMIT,
    RANGE_DELETE_KEEPS_LAST,
    REFUSE_OPEN,
    RENAME_BEFORE_FSYNC,
    RESURRECT,
    ROLLBACK_IGNORED,
    RYW_MISS,
    SCAN_IGNORES_OWN_WRITES,
    SCAN_MISORDER,
    SCAN_OVER_LIMIT,
    SCAN_PAST_RANGE,
    SCAN_REPEAT,
    SKIP_CRC_ON_OPEN,
    SKIP_FSYNC,
    SPURIOUS_RESTART,
    STALE_READ,
    STALL_WRITES,
    TORN_ACCEPT,
    TRUST_THE_LOG,
    UPGRADE_STARTS_EMPTY,
];
