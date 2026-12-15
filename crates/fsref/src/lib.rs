macro_rules! planted {
    ($p:ident) => {
        false
    };
}
mod image;
mod model;
mod op;
mod run;
pub mod sequences;
pub use image::Image;
pub use model::{DEFAULT_LIMIT, Model};
pub use op::{Dentry, File, Ino, Op};
use serde::{Deserialize, Serialize};
pub use types::FsProfile;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Geometry {
    page: u64,
    sector: u64,
}
impl Geometry {
    pub fn new(page: u64, sector: u64) -> Result<Geometry, Error> {
        if sector == 0 || !page.is_multiple_of(sector) {
            return Err(Error::Geometry { page, sector });
        }
        Ok(Geometry { page, sector })
    }
    #[must_use]
    pub fn page(self) -> u64 {
        self.page
    }
    #[must_use]
    pub fn sector(self) -> u64 {
        self.sector
    }
}
impl Default for Geometry {
    fn default() -> Geometry {
        Geometry { page: 4096, sector: 512 }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("operation {index} ({op:?}) cannot run: {reason}")]
    InvalidOp { index: usize, op: Op, reason: String },
    #[error("a {sector}-byte sector does not divide a {page}-byte page")]
    Geometry { page: u64, sector: u64 },
    #[error("more than {limit} images or choices: allowed_images is for small scopes")]
    TooMany { limit: usize },
}
pub fn allowed_images(
    ops: &[Op],
    profile: FsProfile,
    geometry: Geometry,
) -> Result<std::collections::BTreeSet<Image>, Error> {
    Model::new(ops, geometry)?.allowed_images(profile, DEFAULT_LIMIT)
}
pub fn is_allowed(
    ops: &[Op],
    image: &Image,
    profile: FsProfile,
    geometry: Geometry,
) -> Result<bool, Error> {
    Ok(Model::new(ops, geometry)?.is_allowed(profile, image))
}
