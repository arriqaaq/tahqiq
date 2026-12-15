use random::{Choices, Stream};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};
pub use wire::BUGGIFY_FIRED as FIRED;
#[derive(Debug, Default)]
pub struct Buggify {
    rates: BTreeMap<String, f64>,
    streams: Mutex<BTreeMap<String, Choices>>,
    fired: Mutex<BTreeMap<String, u64>>,
}
impl Buggify {
    #[must_use]
    pub fn new(seed: u64, rates: &BTreeMap<String, f64>) -> Buggify {
        let root = Stream::root(seed).fork("driver/buggify");
        let streams = rates.keys().map(|n| (n.clone(), Choices::live(root.fork(n)))).collect();
        Buggify { rates: rates.clone(), streams: Mutex::new(streams), fired: Mutex::default() }
    }
    #[must_use]
    pub fn none() -> Buggify {
        Buggify::default()
    }
    pub fn fire(&self, name: &str) -> bool {
        let Some(&rate) = self.rates.get(name) else { return false };
        let fires = self
            .streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(name)
            .is_some_and(|c| c.chance(rate));
        if fires {
            let mut fired = self.fired.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let n = fired.entry(name.to_string()).or_default();
            *n += 1;
            if n.is_power_of_two() {
                eprintln!("{FIRED} {name} {n}");
            }
        }
        fires
    }
    #[must_use]
    pub fn fired(&self, name: &str) -> u64 {
        self.fired
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
            .copied()
            .unwrap_or(0)
    }
    #[must_use]
    pub fn enabled(&self, name: &str) -> bool {
        self.rates.get(name).is_some_and(|r| *r > 0.0)
    }
    pub fn rates(&self) -> impl Iterator<Item = (&str, f64)> {
        self.rates.iter().map(|(n, r)| (n.as_str(), *r))
    }
}
static GLOBAL: RwLock<Option<Arc<Buggify>>> = RwLock::new(None);
pub fn install(table: Arc<Buggify>) {
    *GLOBAL.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(table);
}
pub fn fire(name: &str) -> bool {
    GLOBAL
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(|t| t.fire(name))
}
#[macro_export]
macro_rules! buggify {
    ($name:expr) => {
        $crate::buggify::fire($name)
    };
}
