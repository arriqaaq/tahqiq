use crate::record::{Hit, Record, Writer};
use crate::site::{Site, catalog};
use std::fs::{File, OpenOptions};
use std::sync::{Mutex, OnceLock, PoisonError};
pub const ENV: &str = "TAHQIQ_PROPERTIES";
static SINK: OnceLock<Mutex<Option<Writer<File>>>> = OnceLock::new();
pub fn start() {
    sink();
}
fn sink() -> &'static Mutex<Option<Writer<File>>> {
    SINK.get_or_init(|| Mutex::new(open()))
}
fn open() -> Option<Writer<File>> {
    let path = std::env::var_os(ENV)?;
    let file = match OpenOptions::new().create(true).append(true).open(&path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("properties: cannot open {}: {e}", path.to_string_lossy());
            return None;
        }
    };
    let mut w = Writer::new(file);
    let c = catalog();
    let sites: Vec<_> = c.sites.iter().map(|s| s.record()).collect();
    if let Err(e) = w.catalog(&sites, &c.errors) {
        eprintln!("properties: cannot write the catalog: {e}");
        return None;
    }
    Some(w)
}
fn write(r: &Record) {
    let mut g = sink().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(w) = g.as_mut()
        && let Err(e) = w.write(r)
    {
        eprintln!("properties: cannot write: {e}");
    }
}
pub fn hit(site: &'static Site, holds: bool, details: impl FnOnce() -> serde_json::Value) {
    start();
    if site.seen.count(holds) {
        let h = Hit {
            message: site.message.to_string(),
            file: site.file.to_string(),
            line: site.line,
            column: site.column,
            details: details(),
        };
        write(&if holds { Record::Pass(h) } else { Record::Fail(h) });
    }
}
pub fn finish() {
    start();
    for s in catalog().sites {
        let (passes, fails) = s.seen.counts();
        write(&Record::Totals {
            message: s.message.to_string(),
            file: s.file.to_string(),
            line: s.line,
            column: s.column,
            passes,
            fails,
        });
    }
    write(&Record::End);
}
