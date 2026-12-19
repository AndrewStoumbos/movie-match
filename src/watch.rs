//! A film's trailer and where to watch it, picked from TMDB's videos and watch
//! providers. Pure. The provider data is JustWatch's, and TMDB's terms require
//! crediting JustWatch wherever it's shown.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::tmdb::models::{CountryProviders, Provider, Video, Videos, WatchProviders};
use crate::tmdb::Region;

/// What's shown when the user asks for one film's trailer and where to watch it.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct WatchInfo {
    pub trailer: Option<Trailer>,
    /// By country code, for every country, so changing country needs no new request.
    countries: BTreeMap<String, CountryProviders>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Trailer {
    pub name: String,
    /// The video's YouTube page.
    pub url: String,
}

impl WatchInfo {
    pub fn new(videos: Videos, providers: WatchProviders) -> Self {
        Self {
            trailer: best_trailer(&videos.results),
            countries: providers.results,
        }
    }

    /// Where the film can be watched in `region`, as (how, services), the cheapest
    /// way first and each service in TMDB's order. Empty when nothing is listed.
    pub fn services(&self, region: Region) -> Vec<(&'static str, Vec<&str>)> {
        let Some(country) = self.countries.get(region.as_str()) else {
            return Vec::new();
        };
        [
            ("Stream", &country.flatrate),
            ("Free", &country.free),
            ("Free with ads", &country.ads),
            ("Rent", &country.rent),
            ("Buy", &country.buy),
        ]
        .into_iter()
        .filter(|(_, providers)| !providers.is_empty())
        .map(|(how, providers)| (how, names(providers)))
        .collect()
    }
}

fn names(providers: &[Provider]) -> Vec<&str> {
    let mut providers: Vec<&Provider> = providers.iter().collect();
    providers.sort_by_key(|p| p.display_priority);
    providers.iter().map(|p| p.provider_name.as_str()).collect()
}

/// The video to offer as the trailer: a trailer before a teaser, an official one
/// before others, then the newest. Only YouTube videos, as their address is known.
fn best_trailer(videos: &[Video]) -> Option<Trailer> {
    videos
        .iter()
        .filter(|v| v.site == "YouTube" && is_youtube_key(&v.key))
        .filter(|v| v.kind == "Trailer" || v.kind == "Teaser")
        .max_by_key(|v| (v.kind == "Trailer", v.official, v.published_at.as_str()))
        .map(|v| Trailer {
            name: v.name.clone(),
            url: format!("https://www.youtube.com/watch?v={}", v.key),
        })
}

/// Whether `key` is only the characters YouTube ids use, so it can't change the rest
/// of the link it goes in.
fn is_youtube_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// A YouTube search for a film's trailer, for films TMDB has none for.
pub fn trailer_search_url(title: &str, release_date: &str) -> Option<String> {
    let year = release_date.get(..4).unwrap_or_default();
    let query = format!("{title} {year} trailer");
    let query = query.split_whitespace().collect::<Vec<_>>().join(" ");
    reqwest::Url::parse_with_params("https://www.youtube.com/results", [("search_query", query)])
        .ok()
        .map(String::from)
}

/// The film's TMDB page listing where to watch it in `region`, with links to each
/// service.
pub fn watch_page_url(movie: u64, region: Region) -> String {
    format!("https://www.themoviedb.org/movie/{movie}/watch?locale={region}")
}
