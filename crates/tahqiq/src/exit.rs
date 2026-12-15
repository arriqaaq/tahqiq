use std::process::ExitCode;
pub(crate) const PASS: u8 = 0;
pub(crate) const FAILURE: u8 = 1;
pub(crate) const USAGE: u8 = 2;
pub(crate) const HARNESS: u8 = 3;
pub(crate) const STOPPED: u8 = 4;
pub(crate) fn pass() -> ExitCode {
    ExitCode::from(PASS)
}
pub(crate) fn failure() -> ExitCode {
    ExitCode::from(FAILURE)
}
pub(crate) fn harness() -> ExitCode {
    ExitCode::from(HARNESS)
}
pub(crate) fn stopped() -> ExitCode {
    ExitCode::from(STOPPED)
}
