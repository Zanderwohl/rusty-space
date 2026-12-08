//! A craft's compiled trajectory, with the craft it belongs to.

use std::ops::Deref;

use em_sim::flight::Path;

use crate::id::CraftId;

/// Derefs to its [`Path`]: the legs, keyframes and end.
#[derive(Clone)]
pub struct Track {
    pub craft: CraftId,
    pub name: String,
    pub path: Path,
}

impl Deref for Track {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}
