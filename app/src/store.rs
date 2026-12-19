//! The app's settings, and where it keeps its files: settings, ratings (see
//! [`movie_match::store`]) and the TMDB download cache, all in the user's app-data
//! folder (`%APPDATA%\movie-match\data` on Windows).

use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use anyhow::{Context, Result};
use directories::ProjectDirs;
use movie_match::store::Store;
use movie_match::tmdb::Region;
use serde::{Deserialize, Serialize};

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

/// The store in the app-data folder, created if needed.
pub fn open_store() -> Result<Store> {
    let dirs = ProjectDirs::from("", "", "movie-match")
        .context("could not find a folder to keep app data in")?;
    let dir = dirs.data_dir();
    fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    Ok(Store::new(dir))
}

pub fn cache_dir(store: &Store) -> PathBuf {
    store.dir().join("cache")
}

/// Deletes every cached TMDB download. The next ranking downloads them again.
pub fn clear_cache(store: &Store) -> Result<()> {
    let cache = cache_dir(store);
    match fs::remove_dir_all(&cache) {
        Err(err) if err.kind() != ErrorKind::NotFound => {
            Err(err).with_context(|| format!("could not delete {}", cache.display()))
        }
        _ => Ok(()),
    }
}
