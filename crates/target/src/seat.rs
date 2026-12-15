use crate::conversation::{Driver, Start};
use crate::lifecycle::{Event, LaunchError};
use crate::node::LaunchPlan;
use crate::storage::{NoFiles, Storage};
use proc::{Launcher, Spec};
use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::mpsc;
use types::{ClientId, Endpoint, Incarnation, NodeId};
use wire::{CURRENT, Init, Role};
pub trait Seat: Send + Debug {
    fn who(&self) -> Endpoint;
    fn storage(&self) -> &Arc<dyn Storage>;
    fn launch(
        &mut self,
        launcher: &Launcher,
        plan: &LaunchPlan,
        events: &mpsc::UnboundedSender<Event>,
    ) -> Result<Driver, LaunchError>;
}
#[derive(Debug, Clone, Default)]
pub struct Endpoints(Arc<Mutex<Vec<wire::Endpoint>>>);
impl Endpoints {
    #[must_use]
    pub fn new(endpoints: Vec<wire::Endpoint>) -> Endpoints {
        Endpoints(Arc::new(Mutex::new(endpoints)))
    }
    #[must_use]
    pub fn get(&self) -> Vec<wire::Endpoint> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
    pub fn set(&self, endpoints: Vec<wire::Endpoint>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = endpoints;
    }
}
#[derive(Debug)]
pub struct ClientSeat {
    id: ClientId,
    endpoints: Endpoints,
    #[cfg(target_os = "linux")]
    namespaces: Vec<proc::Namespace>,
    incarnations_dir: PathBuf,
    launches: u32,
    storage: Arc<dyn Storage>,
}
impl ClientSeat {
    #[must_use]
    pub fn new(
        id: ClientId,
        endpoints: Endpoints,
        incarnations_dir: impl Into<PathBuf>,
    ) -> ClientSeat {
        ClientSeat {
            id,
            endpoints,
            #[cfg(target_os = "linux")]
            namespaces: Vec::new(),
            incarnations_dir: incarnations_dir.into(),
            launches: 0,
            storage: Arc::new(NoFiles),
        }
    }
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn entering(mut self, ns: Vec<proc::Namespace>) -> ClientSeat {
        self.namespaces = ns;
        self
    }
    #[must_use]
    pub fn id(&self) -> ClientId {
        self.id
    }
    #[must_use]
    pub fn stderr_path(&self, incarnation: Incarnation) -> PathBuf {
        self.incarnations_dir.join(incarnation.0.to_string()).join("stderr")
    }
    #[must_use]
    pub fn properties_path(&self, incarnation: Incarnation) -> PathBuf {
        self.incarnations_dir.join(incarnation.0.to_string()).join(crate::node::PROPERTIES)
    }
}
impl Seat for ClientSeat {
    fn who(&self) -> Endpoint {
        Endpoint::Client(self.id)
    }
    fn storage(&self) -> &Arc<dyn Storage> {
        &self.storage
    }
    fn launch(
        &mut self,
        launcher: &Launcher,
        plan: &LaunchPlan,
        events: &mpsc::UnboundedSender<Event>,
    ) -> Result<Driver, LaunchError> {
        let spawn = |what: &str, e: &dyn std::fmt::Display| {
            LaunchError::Spawn(format!("client {}: {what}: {e}", self.id))
        };
        let incarnation = Incarnation(self.launches);
        let stderr = self.stderr_path(incarnation);
        if let Some(dir) = stderr.parent() {
            std::fs::create_dir_all(dir).map_err(|e| spawn("incarnation directory", &e))?;
        }
        #[allow(unused_mut)]
        let mut spec = Spec::new(format!("client-{}", self.id), &plan.driver)
            .stderr(&stderr)
            .env(assert::sink::ENV, self.properties_path(incarnation));
        #[cfg(target_os = "linux")]
        for ns in &self.namespaces {
            spec = spec.enter(ns.clone());
        }
        let child = launcher.launch(spec).map_err(|e| spawn("launch", &e))?;
        self.launches += 1;
        let init = Init {
            wire: CURRENT,
            role: Role::Client,
            node: None,
            data_dir: None,
            endpoints: self.endpoints.get(),
            sessions: plan.sessions,
            engine: plan.engine.clone(),
            buggify: plan.needs.buggify.clone(),
            seed: plan.client_seed(self.id, incarnation),
        };
        Driver::start(
            child,
            Start {
                who: Endpoint::Client(self.id),
                incarnation,
                init,
                needs: plan.needs.clone(),
                timeouts: plan.timeouts,
                events: events.clone(),
                storage: Arc::clone(&self.storage),
            },
        )
    }
}
#[must_use]
pub fn home(client: ClientId, per_node: u32) -> NodeId {
    NodeId(client.0 / per_node.max(1))
}
