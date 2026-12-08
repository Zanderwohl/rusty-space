//! Universe file I/O and spawning.
//!
//! The data model lives in `em_sim::universe`; this handles paths, formats, the SQLite
//! backend, and turning `SomeBody` entries into Bevy entities.

use std::path::PathBuf;
use std::ffi::OsStr;
use bevy::prelude::*;
use crate::body::universe::{save_missions, save_sqlite};

/// Data types re-exported so `crate::body::universe::save::…` paths keep resolving.
pub use em_sim::universe::{
    TagState, UniverseFileContents, UniverseFileTime, UniversePhysics, ViewSettings,
    SomeBody, FixedEntry, NewtonEntry, KeplerEntry, PatchedConicsEntry, CompoundMotiveEntry,
};

// Spawning moved to `crate::sim::world::sync_body_entities`, which builds entities from
// the arena rather than from the file, so a body added at runtime gets one too.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveFormat {
    /// TOML format (.toml)
    Toml,
    /// SQLite format (.em - Exotic Matters)
    Sqlite,
}

impl SaveFormat {
    /// Detect format from file extension
    pub fn from_path(path: &PathBuf) -> Option<Self> {
        match path.extension().and_then(OsStr::to_str) {
            Some("toml") => Some(SaveFormat::Toml),
            Some("em") => Some(SaveFormat::Sqlite),
            _ => None,
        }
    }

    /// Get the default extension for this format
    pub fn extension(&self) -> &'static str {
        match self {
            SaveFormat::Toml => "toml",
            SaveFormat::Sqlite => "em",
        }
    }
}

pub struct UniverseFile {
    pub(crate) file: Option<PathBuf>,
    pub contents: UniverseFileContents,
    /// Only the SQLite format stores it.
    pub missions: em_mission::MissionLog,
}

impl UniverseFile {
    /// Load from any supported format, chosen by extension.
    ///
    /// Returns why it failed. These used to be `Option`, so an unknown shape type, a
    /// missing table or a permissions error all arrived as `None` and the app carried on
    /// into the planetarium with whatever universe was already resident.
    pub fn load_from_path(path: &PathBuf) -> Result<Self, String> {
        match SaveFormat::from_path(path) {
            Some(SaveFormat::Toml) => Self::load_from_path_toml(path),
            Some(SaveFormat::Sqlite) => Self::load_from_path_sqlite(path),
            None => Err(format!("{path:?} has no recognized save extension")),
        }
    }

    pub fn load_from_path_toml(path: &PathBuf) -> Result<Self, String> {
        let string = std::fs::read_to_string(path)
            .map_err(|e| format!("could not read {path:?}: {e}"))?;
        let contents: UniverseFileContents = toml::from_str(&string)
            .map_err(|e| format!("could not parse {path:?}: {e}"))?;
        Ok(Self { file: Some(path.clone()), contents, missions: Default::default() })
    }

    pub fn load_from_path_sqlite(path: &PathBuf) -> Result<Self, String> {
        let contents = save_sqlite::load_from_em(path)
            .map_err(|e| format!("could not load {path:?}: {e:?}"))?;
        let missions = save_missions::load_from_em(path)
            .map_err(|e| format!("could not load the missions in {path:?}: {e:?}"))?;
        Ok(Self { file: Some(path.clone()), contents, missions })
    }
}

#[derive(Debug)]
pub enum UniverseWriteError {
    Toml(toml::ser::Error),
    Sqlite(save_sqlite::SqliteSaveError),
    IO(std::io::Error),
    UnknownFormat,
}

impl From<save_sqlite::SqliteSaveError> for UniverseWriteError {
    fn from(e: save_sqlite::SqliteSaveError) -> Self {
        UniverseWriteError::Sqlite(e)
    }
}

impl UniverseFile {
    pub fn has_file(&self) -> bool {
        self.file.is_some()
    }

    /// Save to the file (format auto-detected from extension)
    pub fn save(&self) -> Result<(), UniverseWriteError> {
        let path = self.file.as_ref()
            .ok_or_else(|| UniverseWriteError::IO(std::io::Error::other(
                "No file path set"
            )))?;
        
        let format = SaveFormat::from_path(path)
            .ok_or(UniverseWriteError::UnknownFormat)?;
        
        match format {
            SaveFormat::Toml => self.save_toml(),
            SaveFormat::Sqlite => self.save_sqlite(),
        }
    }

    /// Save to TOML format
    pub fn save_toml(&self) -> Result<(), UniverseWriteError> {
        let path = self.file.as_ref()
            .ok_or_else(|| UniverseWriteError::IO(std::io::Error::other(
                "No file path set"
            )))?;
        
        let contents = toml::to_string_pretty(&self.contents)
            .map_err(UniverseWriteError::Toml)?;
        
        std::fs::write(path, contents)
            .map_err(UniverseWriteError::IO)?;
        
        Ok(())
    }

    /// Save to SQLite (.em) format
    pub fn save_sqlite(&self) -> Result<(), UniverseWriteError> {
        let path = self.file.as_ref()
            .ok_or_else(|| UniverseWriteError::IO(std::io::Error::other(
                "No file path set"
            )))?;
        
        save_sqlite::save_to_em_with_missions(path, &self.contents, &self.missions)?;
        Ok(())
    }

    /// Save to a specific path with the given format
    pub fn save_as(&mut self, path: PathBuf, format: SaveFormat) -> Result<(), UniverseWriteError> {
        // Update the path with the correct extension if needed
        let path = if path.extension().and_then(OsStr::to_str) != Some(format.extension()) {
            path.with_extension(format.extension())
        } else {
            path
        };
        
        self.file = Some(path);
        self.save()
    }
}

/// A tag the show/hide panel fills with the selected body's primaries. Its members follow
/// the selection, so they are not saved and are not a body's own tags.
pub const PRIMARY_TAG: &str = "Primary";
