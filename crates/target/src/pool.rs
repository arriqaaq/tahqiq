use crate::conversation::{Driver, KillError};
use crate::lifecycle::{Abandoned, CallError, End, Event, LaunchError};
use crate::node::LaunchPlan;
use crate::seat::Seat;
use crate::storage::Storage;
use proc::Launcher;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;
use types::{Endpoint, Incarnation, SessionId, WorkerId};
use wire::{Control, Op, Outcome};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Route {
    pub who: Endpoint,
    pub session: SessionId,
}
#[derive(Debug, Clone)]
pub struct ClientPool {
    inner: Arc<Inner>,
}
#[derive(Debug)]
struct Inner {
    launcher: Launcher,
    plan: LaunchPlan,
    slots: BTreeMap<Endpoint, Slot>,
    routes: Vec<Route>,
    events: mpsc::UnboundedSender<Event>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<Event>>>,
    readies: tokio::sync::watch::Sender<u64>,
    driver: Mutex<Option<std::path::PathBuf>>,
}
#[derive(Debug)]
struct Slot {
    seat: tokio::sync::Mutex<Box<dyn Seat>>,
    current: Mutex<Option<Driver>>,
    storage: Arc<dyn Storage>,
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
impl ClientPool {
    #[must_use]
    pub fn new<S: Seat + 'static>(
        launcher: Launcher,
        plan: LaunchPlan,
        seats: Vec<S>,
    ) -> ClientPool {
        ClientPool::with_seats(
            launcher,
            plan,
            seats.into_iter().map(|s| Box::new(s) as Box<dyn Seat>).collect(),
        )
    }
    #[must_use]
    pub fn with_seats(
        launcher: Launcher,
        plan: LaunchPlan,
        seats: Vec<Box<dyn Seat>>,
    ) -> ClientPool {
        let (events, receiver) = mpsc::unbounded_channel();
        let mut slots = BTreeMap::new();
        for seat in seats {
            let id = seat.who();
            let storage = seat.storage().clone();
            slots.insert(
                id,
                Slot { current: Mutex::new(None), storage, seat: tokio::sync::Mutex::new(seat) },
            );
        }
        let routes = slots
            .keys()
            .flat_map(|&who| (0..plan.sessions).map(move |s| Route { who, session: SessionId(s) }))
            .collect();
        ClientPool {
            inner: Arc::new(Inner {
                launcher,
                plan,
                slots,
                routes,
                events,
                receiver: Mutex::new(Some(receiver)),
                readies: tokio::sync::watch::channel(0).0,
                driver: Mutex::new(None),
            }),
        }
    }
    #[must_use]
    pub fn take_events(&self) -> Option<mpsc::UnboundedReceiver<Event>> {
        lock(&self.inner.receiver).take()
    }
    #[must_use]
    pub fn workers(&self) -> u32 {
        u32::try_from(self.inner.routes.len()).unwrap_or(u32::MAX)
    }
    #[must_use]
    pub fn route(&self, worker: WorkerId) -> Option<Route> {
        self.inner.routes.get(usize::try_from(worker.0).ok()?).copied()
    }
    #[must_use]
    pub fn seats(&self) -> Vec<Endpoint> {
        self.inner.slots.keys().copied().collect()
    }
    #[must_use]
    pub fn storage(&self, who: impl Into<Endpoint>) -> Option<Arc<dyn Storage>> {
        self.inner.slots.get(&who.into()).map(|s| s.storage.clone())
    }
    #[must_use]
    pub fn event_sender(&self) -> mpsc::UnboundedSender<Event> {
        self.inner.events.clone()
    }
    #[must_use]
    pub fn plan(&self) -> &LaunchPlan {
        &self.inner.plan
    }
    pub fn set_driver(&self, driver: Option<std::path::PathBuf>) {
        *lock(&self.inner.driver) = driver;
    }
    #[must_use]
    pub fn driver(&self, who: impl Into<Endpoint>) -> Option<Driver> {
        self.inner.slots.get(&who.into()).and_then(|s| lock(&s.current).clone())
    }
    pub async fn launch(&self, who: impl Into<Endpoint>) -> Result<Driver, LaunchError> {
        let slot = self.slot(who.into())?;
        let mut guard = slot.seat.lock().await;
        self.launch_locked(slot, &mut guard).await
    }
    pub async fn launch_after(
        &self,
        who: impl Into<Endpoint>,
        ended: Incarnation,
    ) -> Result<Driver, LaunchError> {
        let slot = self.slot(who.into())?;
        let mut guard = slot.seat.lock().await;
        let current = lock(&slot.current).clone();
        if let Some(d) = current
            && d.incarnation() == ended
        {
            d.wait().await;
        }
        self.launch_locked(slot, &mut guard).await
    }
    async fn launch_locked(
        &self,
        slot: &Slot,
        seat: &mut Box<dyn Seat>,
    ) -> Result<Driver, LaunchError> {
        if let Some(d) = lock(&slot.current).as_ref()
            && d.ended().is_none()
        {
            return Err(LaunchError::Running { who: seat.who(), pid: d.pid() });
        }
        let other = lock(&self.inner.driver).clone();
        let driver = match other {
            Some(d) => {
                let plan = LaunchPlan { driver: d, ..self.inner.plan.clone() };
                seat.launch(&self.inner.launcher, &plan, &self.inner.events)?
            }
            None => seat.launch(&self.inner.launcher, &self.inner.plan, &self.inner.events)?,
        };
        *lock(&slot.current) = Some(driver.clone());
        driver.ready().await?;
        self.inner.readies.send_modify(|n| *n += 1);
        Ok(driver)
    }
    pub async fn first_serving(&self, among: &[Endpoint], deadline: Duration) -> Option<Endpoint> {
        let mut readies = self.inner.readies.subscribe();
        let serving = |p: &ClientPool| {
            among.iter().copied().find(|&w| p.driver(w).is_some_and(|d| d.is_serving()))
        };
        let wait = async {
            loop {
                if let Some(w) = serving(self) {
                    return Some(w);
                }
                if readies.changed().await.is_err() {
                    return None;
                }
            }
        };
        tokio::time::timeout(deadline, wait).await.ok().flatten()
    }
    pub async fn call(
        &self,
        worker: WorkerId,
        op: Op,
        deadline: Duration,
    ) -> Result<Outcome, CallError> {
        let route = self.route(worker).ok_or(CallError::NoRoute { worker })?;
        let driver = self.driver(route.who).ok_or(CallError::NotServing)?;
        let r = driver.call(route.session, op, deadline).await;
        if let Err(CallError::Deadline { abandon: Abandoned::Killed }) = r {
            self.relaunch(route.who, driver.incarnation()).await;
        }
        r
    }
    pub async fn control(
        &self,
        who: impl Into<Endpoint>,
        action: Control,
        deadline: Duration,
    ) -> Result<Outcome, CallError> {
        let who = who.into();
        let driver = self.driver(who).ok_or(CallError::NotServing)?;
        let r = driver.control(action, deadline).await;
        if let Err(CallError::Deadline { .. }) = r {
            self.relaunch(who, driver.incarnation()).await;
        }
        r
    }
    pub async fn kill(&self, who: impl Into<Endpoint>) -> Result<Option<End>, KillError> {
        match self.driver(who) {
            Some(d) => d.kill().await.map(Some),
            None => Ok(None),
        }
    }
    pub async fn shutdown(
        &self,
        who: impl Into<Endpoint>,
        deadline: Duration,
    ) -> Result<End, CallError> {
        let driver = self.driver(who).ok_or(CallError::NotServing)?;
        driver.shutdown(deadline).await
    }
    pub async fn close(&self) -> Vec<(Endpoint, Result<Option<End>, KillError>)> {
        let mut out = Vec::new();
        for who in self.seats() {
            out.push((who, self.kill(who).await));
        }
        out
    }
    async fn relaunch(&self, who: Endpoint, killed: Incarnation) {
        let Ok(slot) = self.slot(who) else { return };
        let mut guard = slot.seat.lock().await;
        let current = lock(&slot.current).clone();
        let Some(current) = current else { return };
        if current.incarnation() != killed {
            return;
        }
        current.wait().await;
        let _ = self.launch_locked(slot, &mut guard).await;
    }
    fn slot(&self, who: Endpoint) -> Result<&Slot, LaunchError> {
        self.inner
            .slots
            .get(&who)
            .ok_or_else(|| LaunchError::Spawn(format!("no {who} in the pool")))
    }
}
