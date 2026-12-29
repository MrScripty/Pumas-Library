//! A small JSON file with something the owner chose or Pumas remembers, in the
//! launcher data's `metadata` directory.

use serde::{de::DeserializeOwned, Serialize};
use std::path::{Path, PathBuf};

/// What such a file holds.
pub(crate) trait Saved: Clone + Default + PartialEq + Serialize + DeserializeOwned {
    const FILE: &'static str;
    const VERSION: u32;
    /// What it is called in a reason, such as "the network access settings".
    const NAME: &'static str;

    fn version(&self) -> u32;

    /// Check what was read.
    fn validated(self) -> Result<Self, String> {
        Ok(self)
    }
}

/// The file and what it holds. One that cannot be read is kept as it is, and no
/// change is accepted then.
pub(crate) struct SavedFile<T> {
    path: PathBuf,
    current: Result<T, String>,
}

impl<T: Saved> SavedFile<T> {
    pub(crate) fn open(metadata_dir: &Path) -> Self {
        let path = metadata_dir.join(T::FILE);
        let current = pumas_library::metadata::atomic_read_json::<T>(&path)
            .map_err(|error| error.to_string())
            .and_then(|saved| {
                let saved = saved.unwrap_or_default();
                if saved.version() != T::VERSION {
                    return Err(format!("it is version {}", saved.version()));
                }
                saved.validated()
            })
            .map_err(|reason| {
                format!(
                    "{} at {} cannot be read: {reason}. Move the file away to start again",
                    T::NAME,
                    path.display()
                )
            });
        Self { path, current }
    }

    pub(crate) fn current(&self) -> Result<&T, String> {
        self.current.as_ref().map_err(Clone::clone)
    }

    /// Save a change, then use it. One that fails to save changes nothing.
    pub(crate) fn save(&mut self, changed: T) -> Result<(), String> {
        let current = self.current()?;
        if *current != changed {
            pumas_library::metadata::atomic_write_json(&self.path, &changed, false)
                .map_err(|error| format!("{} cannot be saved: {error}", T::NAME))?;
            self.current = Ok(changed);
        }
        Ok(())
    }
}
