//! Where a conversation's inline references (`/skill`) resolve: the
//! conversation's live working directory.

use std::path::{Path, PathBuf};

/// A live filesystem directory inline references resolve against.
pub struct ResolutionRoot(PathBuf);

impl ResolutionRoot {
    pub fn working_dir(dir: impl Into<PathBuf>) -> Self {
        Self(dir.into())
    }

    /// The directory skill discovery and invocation run against.
    pub fn dir(&self) -> &Path {
        &self.0
    }
}
