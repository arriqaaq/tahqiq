pub(crate) mod causes;
pub(crate) mod check;
pub(crate) mod enumerate;
pub(crate) mod export;
pub(crate) mod handoff;
pub(crate) mod inspect;
pub(crate) mod matrix;
pub(crate) mod regress;
pub(crate) mod report;
pub(crate) mod reproduce;
pub(crate) mod run;
pub(crate) mod selftest;
pub(crate) mod shrink;
pub(crate) fn seed(text: &str) -> Result<u64, String> {
    ::run::manifest::parse_seed(text)
}
pub(crate) fn duration(text: &str) -> Result<std::time::Duration, String> {
    target::parse_duration(text).map_err(|e| e.to_string())
}
