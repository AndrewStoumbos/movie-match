//! The user's own files in one folder: their ratings, the films they're not interested
//! in and their settings. Used by the desktop app and the website, so the files can be
//! copied from one to the other.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::profile::RatedMovie;

const SETTINGS_FILE: &str = "settings.json";
const RATINGS_FILE: &str = "ratings.json";
const NOT_INTERESTED_FILE: &str = "not_interested.json";

/// Every file a [`Store`] keeps.
pub const FILES: [&str; 3] = [SETTINGS_FILE, RATINGS_FILE, NOT_INTERESTED_FILE];

/// The user's imported ratings. TMDB ids are filled in after the first match, so
/// later runs skip the title searches.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedRatings {
    /// Name of the file they were imported from.
    pub source: String,
    pub movies: Vec<RatedMovie>,
}

pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// The files in `dir`, which is created when something is first saved.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The saved settings, if any. The app and the website each have their own kind.
    pub fn load_settings<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        self.load(SETTINGS_FILE)
    }

    pub fn save_settings<T: Serialize>(&self, settings: &T) -> Result<()> {
        self.save(SETTINGS_FILE, settings)
    }

    pub fn load_ratings(&self) -> Result<Option<SavedRatings>> {
        self.load(RATINGS_FILE)
    }

    pub fn save_ratings(&self, ratings: &SavedRatings) -> Result<()> {
        self.save(RATINGS_FILE, ratings)
    }

    /// The TMDB ids of films marked not interested.
    pub fn load_not_interested(&self) -> Result<BTreeSet<u64>> {
        Ok(self.load(NOT_INTERESTED_FILE)?.unwrap_or_default())
    }

    pub fn save_not_interested(&self, films: &BTreeSet<u64>) -> Result<()> {
        self.save(NOT_INTERESTED_FILE, films)
    }

    /// `None` if the file doesn't exist. One that can't be understood is an error and is
    /// moved aside first, as the app then starts without it and the next save would
    /// otherwise overwrite everything in it.
    fn load<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let path = self.dir.join(name);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map(Some).or_else(|err| {
                let aside = self.dir.join(format!("{name}.bad"));
                fs::rename(&path, &aside).with_context(|| {
                    format!("could not read {} or move it aside", path.display())
                })?;
                Err(err).with_context(|| {
                    format!(
                        "could not read {}, so it was kept as {name}.bad and the app started \
                         without it",
                        path.display()
                    )
                })
            }),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err).with_context(|| format!("could not read {}", path.display())),
        }
    }

    fn save<T: Serialize>(&self, name: &str, value: &T) -> Result<()> {
        write_json(&self.dir.join(name), value)
    }
}

/// Writes `value` to `path`, creating its folder. The file is replaced whole, so a crash
/// never leaves half of one.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let json = serde_json::to_string_pretty(value).context("could not encode app data")?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).with_context(|| format!("could not write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("could not write {}", path.display()))
}
