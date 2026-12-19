//! Where the app keeps its files: settings, imported ratings and the TMDB download
//! cache, all in the user's app-data folder (`%APPDATA%\movie-match\data` on Windows).

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use movie_match::profile::RatedMovie;
use movie_match::tmdb::Region;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

const SETTINGS_FILE: &str = "settings.json";
const RATINGS_FILE: &str = "ratings.json";
const NOT_INTERESTED_FILE: &str = "not_interested.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// TMDB API key. Kept only in the settings file on this computer.
    pub api_key: String,
    /// A Movie Match server's address (e.g. `http://127.0.0.1:8765`). When set, the
    /// app asks it instead of TMDB and needs no key. Empty to use the key.
    pub server_url: String,
    /// Pages of upcoming releases (today or later) to rate (20 movies per page).
    pub upcoming_pages: u32,
    /// Two-letter country code: Upcoming lists only movies with a cinema release
    /// there. Empty for every country.
    pub upcoming_region: String,
    /// Pages of recent releases to rate per 3 months of `recent_months` (20 movies
    /// per page).
    pub recent_pages: u32,
    /// How far back the Recent list reaches, in months.
    pub recent_months: u32,
    /// Pages of popular movies used to judge how rare each feature is.
    pub reference_pages: u32,
    /// Reuse downloaded TMDB data between runs.
    pub use_cache: bool,
    /// Letterboxd username (or profile link) whose public feed adds recent ratings.
    /// Empty to sync only by importing the CSV export.
    pub letterboxd_username: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            server_url: String::new(),
            upcoming_pages: 2,
            upcoming_region: system_region()
                .map(|region| region.to_string())
                .unwrap_or_default(),
            recent_pages: 1,
            recent_months: 12,
            reference_pages: 5,
            use_cache: true,
            letterboxd_username: String::new(),
        }
    }
}

/// The country of this computer's language settings.
pub fn system_region() -> Option<Region> {
    sys_locale::get_locale().and_then(|locale| Region::from_locale(&locale))
}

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
    pub fn open() -> Result<Self> {
        let dirs = ProjectDirs::from("", "", "movie-match")
            .context("could not find a folder to keep app data in")?;
        let dir = dirs.data_dir().to_path_buf();
        fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.dir.join("cache")
    }

    pub fn load_settings(&self) -> Result<Settings> {
        Ok(self.load(SETTINGS_FILE)?.unwrap_or_default())
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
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

    /// Deletes every cached TMDB download. The next ranking downloads them again.
    pub fn clear_cache(&self) -> Result<()> {
        let cache = self.cache_dir();
        match fs::remove_dir_all(&cache) {
            Err(err) if err.kind() != ErrorKind::NotFound => {
                Err(err).with_context(|| format!("could not delete {}", cache.display()))
            }
            _ => Ok(()),
        }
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
        let path = self.dir.join(name);
        let json = serde_json::to_string_pretty(value).context("could not encode app data")?;
        // Write to a temporary file and rename it, so a crash never leaves half a file.
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json).with_context(|| format!("could not write {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("could not write {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store in a fresh, empty folder for one test.
    fn store(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!(
            "movie-match-test-store-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create folder");
        Store { dir }
    }

    #[test]
    fn films_not_interested_in_survive_a_restart() {
        let store = store("not-interested");
        assert!(store.load_not_interested().expect("no file").is_empty());

        let films = BTreeSet::from([550, 841]);
        store.save_not_interested(&films).expect("save");
        let loaded = store.load_not_interested().expect("load");
        let _ = fs::remove_dir_all(store.dir());

        assert_eq!(loaded, films);
    }

    #[test]
    fn a_file_that_cant_be_read_is_kept_aside_not_overwritten() {
        let store = store("bad-file");
        let path = store.dir().join(NOT_INTERESTED_FILE);
        fs::write(&path, "[550, 841").expect("write");

        let err = store.load_not_interested().expect_err("broken JSON");
        assert!(format!("{err:#}").contains("not_interested.json.bad"));
        store
            .save_not_interested(&BTreeSet::from([7]))
            .expect("save");
        let kept = fs::read_to_string(store.dir().join("not_interested.json.bad"));
        let loaded = store.load_not_interested().expect("load");
        let _ = fs::remove_dir_all(store.dir());

        assert_eq!(kept.expect("kept"), "[550, 841");
        assert_eq!(loaded, BTreeSet::from([7]));
    }
}
