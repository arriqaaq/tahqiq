#![allow(unsafe_code)]
use clockpage::{Mapped, Which};
use libc::{c_int, c_void, clockid_t, time_t, timespec, timeval};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
static PAGE: OnceLock<Mapped> = OnceLock::new();
static REAL: AtomicUsize = AtomicUsize::new(0);
type ClockGettime = unsafe extern "C" fn(clockid_t, *mut timespec) -> c_int;
extern "C" fn init() {
    let f = unsafe { libc::dlsym(libc::RTLD_NEXT, c"clock_gettime".as_ptr()) };
    REAL.store(f as usize, Ordering::Release);
    if let Some(path) = std::env::var_os("TAHQIQ_CLOCK_PAGE")
        && let Ok(m) = Mapped::open(std::path::Path::new(&path))
    {
        let _ = PAGE.set(m);
    }
}
#[used]
#[unsafe(link_section = ".init_array")]
static INIT: extern "C" fn() = init;
fn real(clock: clockid_t, ts: &mut timespec) -> c_int {
    let f = REAL.load(Ordering::Acquire);
    if f == 0 {
        return unsafe { libc::syscall(libc::SYS_clock_gettime, clock, ts as *mut timespec) }
            as c_int;
    }
    unsafe { std::mem::transmute::<usize, ClockGettime>(f)(clock, ts) }
}
fn ns(ts: &timespec) -> i64 {
    ts.tv_sec.saturating_mul(1_000_000_000).saturating_add(ts.tv_nsec)
}
fn which(clock: clockid_t) -> Option<Which> {
    match clock {
        libc::CLOCK_REALTIME | libc::CLOCK_REALTIME_COARSE => Some(Which::Real),
        libc::CLOCK_MONOTONIC | libc::CLOCK_MONOTONIC_COARSE => Some(Which::Mono),
        libc::CLOCK_BOOTTIME => Some(Which::Boot),
        _ => None,
    }
}
fn fake(clock: clockid_t) -> Option<i64> {
    let w = which(clock)?;
    let page = PAGE.get()?;
    let p = page.page();
    if p.marked.load(Ordering::Relaxed) == 0 {
        p.marked.store(1, Ordering::Release);
    }
    let mut failed = false;
    let v = p.fake_now(w, || {
        let mut ts = timespec { tv_sec: 0, tv_nsec: 0 };
        if real(clock, &mut ts) != 0 {
            failed = true;
        }
        ns(&ts)
    });
    (!failed).then_some(v)
}
fn split(v: i64) -> (i64, i64) {
    (v.div_euclid(1_000_000_000), v.rem_euclid(1_000_000_000))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clock_gettime(clock: clockid_t, ts: *mut timespec) -> c_int {
    let Some(ts) = (unsafe { ts.as_mut() }) else { return real_ptr(clock, ts) };
    match fake(clock) {
        Some(v) => {
            let (s, n) = split(v);
            ts.tv_sec = s;
            ts.tv_nsec = n;
            0
        }
        None => real(clock, ts),
    }
}
fn real_ptr(clock: clockid_t, ts: *mut timespec) -> c_int {
    let f = REAL.load(Ordering::Acquire);
    if f == 0 {
        return unsafe { libc::syscall(libc::SYS_clock_gettime, clock, ts) } as c_int;
    }
    unsafe { std::mem::transmute::<usize, ClockGettime>(f)(clock, ts) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gettimeofday(tv: *mut timeval, tz: *mut c_void) -> c_int {
    let mut ts = timespec { tv_sec: 0, tv_nsec: 0 };
    let r = unsafe { clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
    if r != 0 {
        return r;
    }
    unsafe {
        if let Some(tv) = tv.as_mut() {
            tv.tv_sec = ts.tv_sec;
            tv.tv_usec = ts.tv_nsec / 1000;
        }
        if !tz.is_null() {
            std::ptr::write_bytes(tz.cast::<u8>(), 0, 2 * std::mem::size_of::<c_int>());
        }
    }
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn time(t: *mut time_t) -> time_t {
    let mut ts = timespec { tv_sec: 0, tv_nsec: 0 };
    if unsafe { clock_gettime(libc::CLOCK_REALTIME, &mut ts) } != 0 {
        return -1;
    }
    if let Some(t) = unsafe { t.as_mut() } {
        *t = ts.tv_sec;
    }
    ts.tv_sec
}
