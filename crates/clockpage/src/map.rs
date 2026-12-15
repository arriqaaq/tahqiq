#![allow(unsafe_code)]
use crate::page::{MAGIC, Page, Params, SIZE};
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::Ordering;
#[derive(Debug)]
pub struct Mapped {
    ptr: NonNull<Page>,
}
unsafe impl Send for Mapped {}
unsafe impl Sync for Mapped {}
fn map(file: &File) -> io::Result<NonNull<Page>> {
    let p = unsafe {
        mmap(
            std::ptr::null_mut(),
            SIZE,
            ProtFlags::READ | ProtFlags::WRITE,
            MapFlags::SHARED,
            file,
            0,
        )
    }?;
    NonNull::new(p.cast::<Page>()).ok_or_else(|| io::Error::other("mmap returned null"))
}
impl Mapped {
    pub fn create(path: &Path, params: &Params) -> io::Result<Mapped> {
        let file =
            OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path)?;
        file.set_len(SIZE as u64)?;
        let m = Mapped { ptr: map(&file)? };
        m.page().write(params);
        m.page().magic.store(MAGIC, Ordering::Release);
        Ok(m)
    }
    pub fn open(path: &Path) -> io::Result<Mapped> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        if file.metadata()?.len() < SIZE as u64 {
            return Err(io::Error::other("the clock page file is shorter than a page"));
        }
        let m = Mapped { ptr: map(&file)? };
        if m.page().magic.load(Ordering::Acquire) != MAGIC {
            return Err(io::Error::other("the clock page file holds no clock page"));
        }
        Ok(m)
    }
    #[must_use]
    pub fn page(&self) -> &Page {
        unsafe { self.ptr.as_ref() }
    }
    #[must_use]
    pub fn marked(&self) -> bool {
        self.page().marked.load(Ordering::Acquire) != 0
    }
}
impl Drop for Mapped {
    fn drop(&mut self) {
        let _ = unsafe { munmap(self.ptr.as_ptr().cast(), SIZE) };
    }
}
#[must_use]
pub fn true_now() -> [i64; 3] {
    use rustix::time::{ClockId, clock_gettime};
    let ns = |id| {
        let t = clock_gettime(id);
        t.tv_sec.saturating_mul(1_000_000_000).saturating_add(t.tv_nsec)
    };
    #[cfg(target_os = "linux")]
    let boot = ns(ClockId::Boottime);
    #[cfg(not(target_os = "linux"))]
    let boot = ns(ClockId::Monotonic);
    [ns(ClockId::Realtime), ns(ClockId::Monotonic), boot]
}
