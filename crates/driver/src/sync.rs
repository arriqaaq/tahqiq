pub(crate) use std::sync::Arc;
pub(crate) use std::sync::{Mutex, MutexGuard, mpsc};
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
