use core::sync::atomic::{AtomicU64, Ordering, fence};
pub const MAGIC: u64 = u64::from_le_bytes(*b"tqclock1");
pub const SIZE: usize = 4096;
pub const UNIT_RATE: i64 = 1_000_000_000;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Which {
    Real,
    Mono,
    Boot,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Base {
    pub true_ns: i64,
    pub fake_ns: i64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Params {
    pub real: Base,
    pub mono: Base,
    pub boot: Base,
    pub rate: i64,
}
impl Params {
    #[must_use]
    pub fn identity(real: i64, mono: i64, boot: i64) -> Params {
        let b = |t| Base { true_ns: t, fake_ns: t };
        Params { real: b(real), mono: b(mono), boot: b(boot), rate: UNIT_RATE }
    }
    fn base(&self, which: Which) -> Base {
        match which {
            Which::Real => self.real,
            Which::Mono => self.mono,
            Which::Boot => self.boot,
        }
    }
    #[must_use]
    pub fn fake(&self, which: Which, t: i64) -> i64 {
        let b = self.base(which);
        let elapsed = i128::from(t) - i128::from(b.true_ns);
        let scaled = elapsed * i128::from(self.rate) / i128::from(UNIT_RATE);
        let v = i128::from(b.fake_ns) + scaled;
        i64::try_from(v).unwrap_or(if v < 0 { i64::MIN } else { i64::MAX })
    }
    #[must_use]
    pub fn changed(&self, now: [i64; 3], offset_jump_ns: i64, rate: i64) -> Params {
        let at = |which, t| Base { true_ns: t, fake_ns: self.fake(which, t) };
        let mut real = at(Which::Real, now[0]);
        real.fake_ns = real.fake_ns.saturating_add(offset_jump_ns);
        Params { real, mono: at(Which::Mono, now[1]), boot: at(Which::Boot, now[2]), rate }
    }
    #[must_use]
    pub fn real_offset(&self, t: i64) -> i64 {
        self.fake(Which::Real, t).saturating_sub(t)
    }
}
#[repr(C)]
pub struct Page {
    pub magic: AtomicU64,
    pub seq: AtomicU64,
    pub marked: AtomicU64,
    pub real_true: AtomicU64,
    pub real_fake: AtomicU64,
    pub mono_true: AtomicU64,
    pub mono_fake: AtomicU64,
    pub boot_true: AtomicU64,
    pub boot_fake: AtomicU64,
    pub rate: AtomicU64,
}
const _: () = assert!(core::mem::size_of::<Page>() <= SIZE);
#[allow(clippy::cast_sign_loss)]
fn put(a: &AtomicU64, v: i64) {
    a.store(v as u64, Ordering::Relaxed);
}
#[allow(clippy::cast_possible_wrap)]
fn get(a: &AtomicU64) -> i64 {
    a.load(Ordering::Relaxed) as i64
}
impl Page {
    pub fn write(&self, p: &Params) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        put(&self.real_true, p.real.true_ns);
        put(&self.real_fake, p.real.fake_ns);
        put(&self.mono_true, p.mono.true_ns);
        put(&self.mono_fake, p.mono.fake_ns);
        put(&self.boot_true, p.boot.true_ns);
        put(&self.boot_fake, p.boot.fake_ns);
        put(&self.rate, p.rate);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }
    pub fn change(&self, now: impl FnOnce() -> [i64; 3], offset_jump_ns: i64, rate: i64) -> Params {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        let old = self.read_unlocked();
        let new = old.changed(now(), offset_jump_ns, rate);
        put(&self.real_true, new.real.true_ns);
        put(&self.real_fake, new.real.fake_ns);
        put(&self.mono_true, new.mono.true_ns);
        put(&self.mono_fake, new.mono.fake_ns);
        put(&self.boot_true, new.boot.true_ns);
        put(&self.boot_fake, new.boot.fake_ns);
        put(&self.rate, new.rate);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
        new
    }
    fn read_unlocked(&self) -> Params {
        let b = |t: &AtomicU64, f: &AtomicU64| Base { true_ns: get(t), fake_ns: get(f) };
        Params {
            real: b(&self.real_true, &self.real_fake),
            mono: b(&self.mono_true, &self.mono_fake),
            boot: b(&self.boot_true, &self.boot_fake),
            rate: get(&self.rate),
        }
    }
    pub fn read(&self) -> Params {
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1.is_multiple_of(2) {
                let p = self.read_unlocked();
                fence(Ordering::Acquire);
                if self.seq.load(Ordering::Relaxed) == s1 {
                    return p;
                }
            }
            core::hint::spin_loop();
        }
    }
    pub fn fake_now(&self, which: Which, mut now: impl FnMut() -> i64) -> i64 {
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1.is_multiple_of(2) {
                let p = self.read_unlocked();
                let t = now();
                fence(Ordering::Acquire);
                if self.seq.load(Ordering::Relaxed) == s1 {
                    return p.fake(which, t);
                }
            }
            core::hint::spin_loop();
        }
    }
}
