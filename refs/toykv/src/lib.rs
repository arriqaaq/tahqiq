pub mod defects;
mod files;
pub mod options;
mod record;
mod store;
use driver::wire::{Hello, Init, Role, Value};
use driver::{Backend, Context, OpenError};
pub use options::{Isolation, Options, Records, SyncMode};
pub use store::{Recovery, Toy, ToySession};
pub const VERSION: &str = if cfg!(feature = "next") {
    concat!(env!("CARGO_PKG_VERSION"), "+next")
} else {
    env!("CARGO_PKG_VERSION")
};
pub const CONFLICT: &str = "Conflict";
pub const WRITE_FAILED: &str = "WriteFailed";
pub const IN_DOUBT: &str = "InDoubt";
pub const CORRUPT: &str = "Corrupt";
pub const UNREADABLE: &str = "Unreadable";
pub const IO: &str = "Io";
#[derive(Debug, Default, Clone, Copy)]
pub struct ToyDriver;
impl Backend for ToyDriver {
    type Store = Toy;
    fn hello(&mut self, init: &Init) -> Result<Hello, String> {
        Ok(Options::from_engine(&init.engine)?.hello())
    }
    fn open(&mut self, init: &Init, ctx: &Context) -> Result<Toy, OpenError> {
        let opts = Options::from_engine(&init.engine).map_err(OpenError::Failed)?;
        if init.role != Role::Embedded {
            return Err(OpenError::Failed("toykv is embedded: role must be embedded".into()));
        }
        let dir = init.data_dir.as_ref().ok_or_else(|| OpenError::Failed("no data_dir".into()))?;
        let (toy, r) = Toy::open(dir, opts, ctx.buggify_shared())?;
        let n = |x: u64| Value::Integer(x.into());
        let mut detail = vec![
            (Value::Text("epoch".into()), n(r.epoch)),
            (Value::Text("version".into()), n(r.version)),
            (Value::Text("keys".into()), n(r.keys as u64)),
        ];
        if let Some((at, len)) = r.truncated {
            detail.push((Value::Text("truncated".into()), Value::Array(vec![n(at), n(len)])));
        }
        ctx.note("recovered", Value::Map(detail));
        Ok(toy)
    }
}
