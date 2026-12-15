use crate::config::RunConfig;
use crate::runner::{VerifyDetail, verify};
use proc::Launcher;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use target::{ClientPool, LaunchPlan, Node, TargetSpec};
use types::NodeId;
use wire::Capabilities;
const NODE: NodeId = NodeId(0);
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inspection {
    Opened(VerifyDetail),
    NotOpened(String),
    NotLaunched(String),
}
pub fn inspect(
    image: &Path,
    cfg: &RunConfig,
    engine: Option<&toml::Table>,
) -> Result<Inspection, String> {
    let spec = match engine {
        None => cfg.spec.clone(),
        Some(e) => {
            let mut target = cfg.doc.get("target").cloned().ok_or("no [target]")?;
            if let Some(t) = target.as_table_mut() {
                t.insert("engine".into(), toml::Value::Table(e.clone()));
            }
            TargetSpec::from_value(target).map_err(|e| e.to_string())?
        }
    };
    let engine = spec
        .engine
        .draw(|name, _| {
            Err(target::SpecError::Invalid {
                field: format!("engine.{name}"),
                why: "a range: give the options the image was made with (--engine)".into(),
            })
        })
        .map_err(|e| e.to_string())?;
    let work = scratch()?;
    let result = (|| {
        let data = work.join("data");
        disk::serve::copy_tree(image, &data).map_err(|e| format!("copying the image: {e}"))?;
        let plan = LaunchPlan::new(&spec, engine, Capabilities::default(), BTreeMap::new(), 0);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(async {
            let node = Node::new(NODE, &data, work.join("incarnations"));
            let pool = ClientPool::new(Launcher::new(), plan, vec![node]);
            drop(pool.take_events());
            let r = match pool.launch(NODE).await {
                Ok(_) => Inspection::Opened(verify(&pool, NODE).await),
                Err(
                    e @ (target::LaunchError::Spawn(_)
                    | target::LaunchError::Running { .. }
                    | target::LaunchError::Rejected(_)),
                ) => Inspection::NotLaunched(e.to_string()),
                Err(e) => Inspection::NotOpened(e.to_string()),
            };
            pool.close().await;
            Ok(r)
        })
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}
fn scratch() -> Result<PathBuf, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("tahqiq-inspect-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}
