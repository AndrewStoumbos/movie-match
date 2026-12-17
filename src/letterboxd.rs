//! A Letterboxd member's recent ratings, from their public RSS feed
//! (`letterboxd.com/<username>/rss/`). No login: the feed is public, but it holds only
//! the latest activity (a few dozen entries at most), so the full history still comes
//! from the CSV export (see [`crate::import`]).

use std::collections::HashSet;

use anyhow::{bail, Context, Result};
use quick_xml::events::Event;
use quick_xml::Reader;

use crate::profile::RatedMovie;

const BASE_URL: &str = "https://letterboxd.com";

/// The Letterboxd username in `text`: a bare username, `@username`, or a profile link
/// such as `https://letterboxd.com/username/`. `None` for anything else.
pub fn parse_username(text: &str) -> Option<String> {
    let text = text.trim().trim_start_matches('@');
    // A link's first path segment; otherwise the whole text is the name.
    let name = match text.split_once("letterboxd.com/") {
        Some((_, path)) => path.split('/').next().unwrap_or_default(),
        None => text.trim_end_matches('/'),
    };
    let valid = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then(|| name.to_string())
}

/// The rated films in a Letterboxd RSS feed, newest first, each with its TMDB id,
/// title, year and rating (stars doubled onto the 1 to 10 scale). Entries without a
/// rating, and anything that isn't a film (such as a list), are skipped. A film
/// logged more than once keeps only its newest rating.
pub fn parse_feed(xml: &str) -> Result<Vec<RatedMovie>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut movies = Vec::new();
    let mut seen = HashSet::new();
    // The item being read, and the element whose text comes next.
    let mut item: Option<Fields> = None;
    let mut field: Option<Field> = None;
    loop {
        let event = reader.read_event().with_context(|| {
            format!(
                "could not read the Letterboxd feed near byte {}",
                reader.buffer_position()
            )
        })?;
        match event {
            Event::Start(e) => match e.local_name().as_ref() {
                b"item" => item = Some(Fields::default()),
                b"filmTitle" => field = Some(Field::Title),
                b"filmYear" => field = Some(Field::Year),
                b"memberRating" => field = Some(Field::Rating),
                b"movieId" => field = Some(Field::TmdbId),
                _ => field = None,
            },
            Event::Text(e) => {
                if let (Some(fields), Some(f)) = (&mut item, field) {
                    let text = e.unescape().context("could not read the Letterboxd feed")?;
                    fields.set(f, text.trim());
                }
            }
            Event::CData(e) => {
                if let (Some(fields), Some(f)) = (&mut item, field) {
                    fields.set(f, String::from_utf8_lossy(&e.into_inner()).trim());
                }
            }
            Event::End(e) => {
                field = None;
                if e.local_name().as_ref() == b"item" {
                    if let Some(movie) = item.take().and_then(Fields::into_movie) {
                        // Newest first: a film's earlier logs come later and are skipped.
                        let key = (movie.tmdb_id, movie.title.clone(), movie.year);
                        if seen.insert(key) {
                            movies.push(movie);
                        }
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(movies)
}

#[derive(Debug, Clone, Copy)]
enum Field {
    Title,
    Year,
    Rating,
    TmdbId,
}

#[derive(Debug, Default)]
struct Fields {
    title: Option<String>,
    year: Option<u16>,
    stars: Option<f32>,
    tmdb_id: Option<u64>,
}

impl Fields {
    fn set(&mut self, field: Field, text: &str) {
        match field {
            Field::Title => self.title = Some(text.to_string()).filter(|t| !t.is_empty()),
            Field::Year => self.year = text.parse().ok(),
            Field::Rating => self.stars = text.parse().ok(),
            Field::TmdbId => self.tmdb_id = text.parse().ok(),
        }
    }

    /// The rated film, if this item is one: it has a title and a rating in 0.5 to 5.
    fn into_movie(self) -> Option<RatedMovie> {
        let stars = self.stars.filter(|s| (0.5..=5.0).contains(s))?;
        Some(RatedMovie {
            tmdb_id: self.tmdb_id,
            title: Some(self.title?),
            year: self.year,
            rating: Some(stars * 2.0),
        })
    }
}

/// Reads members' public Letterboxd feeds.
pub struct LetterboxdClient {
    http: reqwest::Client,
    base_url: String,
}

impl Default for LetterboxdClient {
    fn default() -> Self {
        Self::with_base_url(reqwest::Client::new(), BASE_URL.to_string())
    }
}

impl LetterboxdClient {
    /// A client asking `base_url` instead of letterboxd.com, e.g. a stand-in server
    /// in tests (see [`crate::tmdb::TmdbClient::with_base_url`] for why tests pass `http`).
    pub fn with_base_url(http: reqwest::Client, base_url: String) -> Self {
        Self { http, base_url }
    }

    /// `username`'s most recent rated films, newest first (see [`parse_feed`]).
    pub async fn recent_ratings(&self, username: &str) -> Result<Vec<RatedMovie>> {
        let Some(username) = parse_username(username) else {
            bail!("\"{username}\" isn't a Letterboxd username");
        };
        let response = self
            .http
            .get(format!(
                "{}/{username}/rss/",
                self.base_url.trim_end_matches('/')
            ))
            .send()
            .await
            .with_context(|| format!("could not reach Letterboxd for {username}'s ratings"))?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            bail!("Letterboxd has no member called \"{username}\"");
        }
        let xml = response
            .error_for_status()
            .with_context(|| format!("Letterboxd didn't send {username}'s ratings"))?
            .text()
            .await
            .with_context(|| format!("could not read {username}'s Letterboxd feed"))?;
        parse_feed(&xml).with_context(|| format!("could not read {username}'s Letterboxd feed"))
    }
}
