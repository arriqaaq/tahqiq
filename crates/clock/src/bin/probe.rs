#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux {
    use std::io::{BufRead, Write};
    fn ns(ts: &libc::timespec) -> i64 {
        ts.tv_sec * 1_000_000_000 + ts.tv_nsec
    }
    fn libc_clock(c: libc::clockid_t) -> i64 {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        assert_eq!(unsafe { libc::clock_gettime(c, &mut ts) }, 0);
        ns(&ts)
    }
    fn raw_clock(c: libc::clockid_t) -> i64 {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        let r =
            unsafe { libc::syscall(libc::SYS_clock_gettime, c, &mut ts as *mut libc::timespec) };
        assert_eq!(r, 0);
        ns(&ts)
    }
    pub(super) fn main() {
        let stdin = std::io::stdin();
        let mut out = std::io::stdout().lock();
        for line in stdin.lock().lines() {
            let line = line.expect("stdin");
            let mut words = line.split_whitespace();
            let answer = match words.next() {
                Some("real") => libc_clock(libc::CLOCK_REALTIME).to_string(),
                Some("real-coarse") => libc_clock(libc::CLOCK_REALTIME_COARSE).to_string(),
                Some("mono") => libc_clock(libc::CLOCK_MONOTONIC).to_string(),
                Some("boot") => libc_clock(libc::CLOCK_BOOTTIME).to_string(),
                Some("raw-mono") => raw_clock(libc::CLOCK_MONOTONIC).to_string(),
                Some("raw-real") => raw_clock(libc::CLOCK_REALTIME).to_string(),
                Some("pair-mono") => {
                    let raw = raw_clock(libc::CLOCK_MONOTONIC);
                    format!("{raw} {}", libc_clock(libc::CLOCK_MONOTONIC))
                }
                Some("gtod") => {
                    let mut tv = libc::timeval { tv_sec: 0, tv_usec: 0 };
                    assert_eq!(unsafe { libc::gettimeofday(&mut tv, std::ptr::null_mut()) }, 0);
                    (tv.tv_sec * 1_000_000 + tv.tv_usec).to_string()
                }
                Some("time") => unsafe { libc::time(std::ptr::null_mut()) }.to_string(),
                Some("spin") => {
                    let n: u64 = words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
                    let mut last = i64::MIN;
                    let mut back = 0u64;
                    for _ in 0..n {
                        let v = libc_clock(libc::CLOCK_MONOTONIC);
                        if v < last {
                            back += 1;
                        }
                        last = v;
                    }
                    back.to_string()
                }
                _ => "?".to_string(),
            };
            writeln!(out, "{answer}").expect("stdout");
            out.flush().expect("stdout");
        }
    }
}
fn main() {
    #[cfg(target_os = "linux")]
    linux::main();
    #[cfg(not(target_os = "linux"))]
    eprintln!("tahqiq-clock-probe: Linux only");
}
