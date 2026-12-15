#[path = "../tests/common/mod.rs"]
mod common;
use history::{Incarnations, PairIndexFold, Stats, Tail, Writer, file, fold};
use std::process::ExitCode;
use std::time::{Duration, Instant};
const ENTRIES: u64 = 1_000_000;
const BUDGET: Duration = Duration::from_secs(1);
fn main() -> ExitCode {
    if cfg!(debug_assertions) {
        eprintln!("bench-history: timings need a release build (--release)");
        return ExitCode::FAILURE;
    }
    let h = common::history(42, ENTRIES, 64, 3);
    let folds = || (PairIndexFold::default(), Stats::default(), Incarnations::default());
    let start = Instant::now();
    let (pairs, stats, _) = fold::run(folds(), &h);
    let in_memory = start.elapsed();
    assert_eq!(stats.entries(), ENTRIES);
    let pairs = pairs.expect("a well-formed history pairs");
    let mut w = Writer::new(Vec::with_capacity(256 << 20)).expect("a writer");
    for e in &h {
        w.append(e).expect("an append");
    }
    let bytes = w.into_inner();
    drop(h);
    let start = Instant::now();
    let ((read, _, _), tail) = file::fold_reader(&bytes[..], folds()).expect("the file reads");
    let decoded = start.elapsed();
    assert_eq!(tail, Tail::Clean);
    assert_eq!(read.expect("the file pairs"), pairs);
    let start = Instant::now();
    let ((one, _, _), _) = file::fold_reader_with(&bytes[..], folds(), 1).expect("the file reads");
    let decoded_on_one = start.elapsed();
    assert_eq!(one.expect("the file pairs"), pairs);
    println!(
        "1M entries, {} MB: three fused folds in memory {in_memory:?}; decoded from the file and \
         folded {decoded:?} ({} threads), {decoded_on_one:?} (one thread); budget {BUDGET:?}",
        bytes.len() >> 20,
        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
    );
    if in_memory < BUDGET && decoded < BUDGET {
        ExitCode::SUCCESS
    } else {
        eprintln!("bench-history: over budget");
        ExitCode::FAILURE
    }
}
