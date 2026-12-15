use crate::conversation::{Driver, Start, Timeouts};
use proc::{Launcher, Spec};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;
use types::{ClientId, Endpoint, Incarnation, NodeId};
use wire::{CURRENT, Capabilities, Init, Role, Value};
pub const PROPERTIES: &str = "properties.jsonl";
use crate::handshake::Needs;
use crate::lifecycle::{Event, LaunchError};
use crate::spec::TargetSpec;
use crate::storage::{Directory, Storage};
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchPlan {
    pub driver: PathBuf,
    pub sessions: u32,
    pub engine: Value,
    pub seed: u64,
    pub needs: Needs,
    pub timeouts: Timeouts,
}
impl LaunchPlan {
    #[must_use]
    pub fn new(
        spec: &TargetSpec,
        engine: Value,
        capabilities: Capabilities,
        buggify: BTreeMap<String, f64>,
        seed: u64,
    ) -> LaunchPlan {
        LaunchPlan {
            driver: spec.client.driver.clone(),
            sessions: spec.client.sessions_per_driver,
            engine,
            seed,
            needs: Needs { capabilities, buggify, contract: spec.contract.clone() },
            timeouts: Timeouts { ready: spec.client.ready_timeout, ..Timeouts::default() },
        }
    }
    #[must_use]
    pub fn incarnation_seed(&self, node: NodeId, incarnation: Incarnation) -> u64 {
        random::Stream::root(self.seed).fork(&format!("driver/{node}/{incarnation}")).next_u64()
    }
    #[must_use]
    pub fn server_seed(&self, node: NodeId, incarnation: Incarnation) -> u64 {
        random::Stream::root(self.seed).fork(&format!("server/{node}/{incarnation}")).next_u64()
    }
    #[must_use]
    pub fn client_seed(&self, client: ClientId, incarnation: Incarnation) -> u64 {
        random::Stream::root(self.seed).fork(&format!("client/{client}/{incarnation}")).next_u64()
    }
}
#[derive(Debug)]
pub struct Node {
    id: NodeId,
    storage: Arc<dyn Storage>,
    incarnations_dir: PathBuf,
    launches: u32,
}
impl Node {
    #[must_use]
    pub fn starting_at(mut self, next: Incarnation) -> Node {
        self.launches = next.0;
        self
    }
    #[must_use]
    pub fn new(
        id: NodeId,
        data_dir: impl Into<PathBuf>,
        incarnations_dir: impl Into<PathBuf>,
    ) -> Node {
        Node::with_storage(id, Arc::new(Directory::new(data_dir)), incarnations_dir)
    }
    #[must_use]
    pub fn with_storage(
        id: NodeId,
        storage: Arc<dyn Storage>,
        incarnations_dir: impl Into<PathBuf>,
    ) -> Node {
        Node { id, storage, incarnations_dir: incarnations_dir.into(), launches: 0 }
    }
    #[must_use]
    pub fn id(&self) -> NodeId {
        self.id
    }
    #[must_use]
    pub fn storage(&self) -> &Arc<dyn Storage> {
        &self.storage
    }
    #[must_use]
    pub fn image_path(&self, incarnation: Incarnation) -> PathBuf {
        self.incarnation_dir(incarnation).join("image")
    }
    #[must_use]
    pub fn incarnation_dir(&self, incarnation: Incarnation) -> PathBuf {
        self.incarnations_dir.join(incarnation.0.to_string())
    }
    #[must_use]
    pub fn properties_path(&self, incarnation: Incarnation) -> PathBuf {
        self.incarnation_dir(incarnation).join(PROPERTIES)
    }
    #[must_use]
    pub fn stderr_path(&self, incarnation: Incarnation) -> PathBuf {
        self.incarnation_dir(incarnation).join("stderr")
    }
    #[must_use]
    pub fn launches(&self) -> u32 {
        self.launches
    }
    #[must_use]
    pub fn current(&self) -> Option<Incarnation> {
        self.launches.checked_sub(1).map(Incarnation)
    }
    pub fn launch(
        &mut self,
        launcher: &Launcher,
        plan: &LaunchPlan,
        events: &mpsc::UnboundedSender<Event>,
    ) -> Result<Driver, LaunchError> {
        let spawn = |what: &str, e: &dyn std::fmt::Display| {
            LaunchError::Spawn(format!("node {}: {what}: {e}", self.id))
        };
        self.storage.ended();
        let data_dir = self.storage.data_dir().map_err(|e| spawn("data directory", &e))?;
        let incarnation = Incarnation(self.launches);
        let dir = self.incarnation_dir(incarnation);
        std::fs::create_dir_all(&dir).map_err(|e| spawn("incarnation directory", &e))?;
        self.storage
            .snapshot(&self.image_path(incarnation))
            .map_err(|e| spawn("image of the files", &e))?;
        let spec = self.storage.prepare(
            Spec::new(format!("node-{}", self.id), &plan.driver)
                .stderr(self.stderr_path(incarnation))
                .env(assert::sink::ENV, self.properties_path(incarnation)),
        );
        self.storage.launching();
        let child = match launcher.launch(spec) {
            Ok(c) => c,
            Err(e) => {
                self.storage.ended();
                return Err(spawn("launch", &e));
            }
        };
        self.storage.launched(child.kill_switch());
        self.launches += 1;
        let init = Init {
            wire: CURRENT,
            role: Role::Embedded,
            node: Some(self.id),
            data_dir: Some(data_dir),
            endpoints: Vec::new(),
            sessions: plan.sessions,
            engine: plan.engine.clone(),
            buggify: plan.needs.buggify.clone(),
            seed: plan.incarnation_seed(self.id, incarnation),
        };
        Driver::start(
            child,
            Start {
                who: Endpoint::Node(self.id),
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
impl crate::seat::Seat for Node {
    fn who(&self) -> Endpoint {
        Endpoint::Node(self.id)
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
        Node::launch(self, launcher, plan, events)
    }
}
