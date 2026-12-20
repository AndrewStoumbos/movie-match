//! One person's part of the website: the desktop app's screens in a browser. It keeps
//! their ratings, settings and films they're not interested in on the server, ranks in
//! the background, and answers the pages in `server/web/` as JSON under `/api`.
//!
//! [`crate::site`] decides whose a request is, and hands over their [`Web`].

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::extract::{DefaultBodyLimit, Path, Query, Request};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use movie_match::cache::DiskCache;
use movie_match::catalog::{today, CatalogOptions};
use movie_match::dates::Date;
use movie_match::fetch::Fetcher;
use movie_match::filter::{self, ListFilter, ListSort, RatingGroup, RatingSort};
use movie_match::import;
use movie_match::letterboxd::{parse_username, LetterboxdClient};
use movie_match::profile::{RatedMovie, DISLIKED_UP_TO, LIKED_FROM};
use movie_match::recommend::{self, Options, Ranking, Stage};
use movie_match::resync::{self, Moved, RatingChange, Resync};
use movie_match::scoring::{Basis, Breakdown, Explanation, Ranked};
use movie_match::store::{SavedRatings, Store};
use movie_match::tmdb::{parse_movie_id, Discover, MovieDetails, Region, TmdbClient};
use movie_match::watch::{trailer_search_url, watch_page_url, Trailer};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::task::AbortHandle;

use crate::accounts::Member;
use crate::failure::Failure;
use crate::limit::Limiter;

/// The largest ratings file accepted. Letterboxd exports are well under 1 MB.
const MAX_UPLOAD: usize = 5 * 1024 * 1024;

/// The most ratings one person may have. Each is looked up on TMDB.
const MAX_RATINGS: usize = 10_000;

/// Rankings running at once, for everyone; the rest wait their turn.
const RANKINGS_AT_ONCE: usize = 2;

/// Requests per minute from one person that change something or ask TMDB.
const WORK_PER_MINUTE: u32 = 60;

/// How often one person may have everything downloaded again.
const REFRESH_EVERY: Duration = Duration::from_secs(10 * 60);

/// How far back and ahead the films on the homepage go, in days.
const IN_CINEMAS_DAYS: (i64, i64) = (28, 90);

/// The fewest votes for a film that's out to be shown to visitors. TMDB's popularity counts
/// page views, so one nobody has seen can rank high by having nearly a big film's title.
const OUT_NOW_MIN_VOTES: u32 = 10;

/// How many scored films the homepage shows, about as many as a visitor sees without scores.
const SCORED_IN_CINEMAS: usize = 20;

/// Of those, how many are the lowest scores among films lots of people have seen, so the
/// scores show what someone probably won't like as well as what they will.
const LOWS_IN_CINEMAS: usize = 2;

/// Votes on TMDB for a film to count as seen by lots of people for [`LOWS_IN_CINEMAS`].
const WIDELY_SEEN_VOTES: u32 = 100;

/// How long a visitor's films are kept, so any number of visitors costs TMDB a few requests a day.
const IN_CINEMAS_MAX_AGE: Duration = Duration::from_secs(6 * 60 * 60);

/// How long to wait before asking again after TMDB couldn't say.
const IN_CINEMAS_RETRY: Duration = Duration::from_secs(5 * 60);

/// The longest a visitor waits for them.
const IN_CINEMAS_TIMEOUT: Duration = Duration::from_secs(10);

/// The fewest films worth showing from a visitor's own country. With fewer, they're shown
/// America's, where TMDB knows the most.
const IN_CINEMAS_FEWEST: usize = 6;

/// The fewest rated films in a visitor's Letterboxd feed worth scoring films from.
const PREVIEW_MIN_RATINGS: usize = 3;

/// How long a visitor's scores are kept, so asking again or sharing the page costs nothing.
const PREVIEW_MAX_AGE: Duration = Duration::from_secs(60 * 60);

/// Visitors' scores kept at most.
const PREVIEWS_KEPT: usize = 1_000;

/// Visitors' rankings in all, so strangers can't keep the server busy. Only rankings count,
/// not names that turn out to have too few ratings or none.
const PREVIEWS: (u32, Duration) = (300, Duration::from_secs(24 * 60 * 60));

/// The longest a visitor waits for their scores, within the proxy's own limit of 100 seconds.
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(90);

/// The website's settings, the same as the desktop app's where both have them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    upcoming_pages: u32,
    upcoming_region: String,
    recent_pages: u32,
    recent_months: u32,
    reference_pages: u32,
    letterboxd_username: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            upcoming_pages: 2,
            upcoming_region: String::new(),
            recent_pages: 1,
            recent_months: 12,
            reference_pages: 5,
            letterboxd_username: String::new(),
        }
    }
}

impl Settings {
    fn options(&self) -> Options {
        Options {
            catalog: CatalogOptions {
                upcoming_pages: self.upcoming_pages,
                upcoming_region: Region::parse(&self.upcoming_region),
                recent_pages: self.recent_pages,
                recent_months: self.recent_months,
                reference_pages: self.reference_pages,
                ..CatalogOptions::default()
            },
            ..Options::default()
        }
    }

    /// What's wrong with these settings, if anything, in words for the user.
    fn problem(&self) -> Option<&'static str> {
        let region = self.upcoming_region.trim();
        let username = self.letterboxd_username.trim();
        if !(1..=10).contains(&self.upcoming_pages) {
            Some("Use 1 to 10 pages of upcoming releases.")
        } else if self.recent_pages > 10 {
            Some("Use 0 to 10 pages of recent releases.")
        } else if !(1..=24).contains(&self.recent_months) {
            Some("Recent can reach back 1 to 24 months.")
        } else if self.reference_pages > 20 {
            Some("Use 0 to 20 pages of popular movies.")
        } else if !region.is_empty() && Region::parse(region).is_none() {
            Some("Use a two-letter country code such as US or GB, or leave it blank.")
        } else if !username.is_empty() && parse_username(username).is_none() {
            Some("Use your Letterboxd username (letters, numbers and _) or your profile link.")
        } else {
            None
        }
    }
}

/// A ranking in progress.
struct RankingJob {
    /// Tells this job from one it replaced, whose result must be dropped.
    id: u64,
    stage: Option<Stage>,
    task: AbortHandle,
}

#[derive(Default)]
struct Data {
    /// `None` once the account is deleted. In here so that saving needs the lock, and
    /// the files always match the rest.
    store: Option<Arc<Store>>,
    settings: Settings,
    /// Whether `settings` were ever saved, rather than being the defaults.
    has_settings: bool,
    ratings: Option<SavedRatings>,
    not_interested: BTreeSet<u64>,
    ranking: Option<Ranking>,
    job: Option<RankingJob>,
    last_job: u64,
    /// The day the last ranking started (see [`today`]), unless it failed.
    ranked_on: Option<i64>,
    /// When everything was last downloaded again.
    refreshed: Option<Instant>,
    resync: Option<Resync>,
    syncing: bool,
    /// Why the last background ranking or sync failed, until one works.
    error: Option<String>,
    /// Goes up whenever what the pages show changes, so they know to load it again.
    version: u64,
}

impl Data {
    fn store(&self) -> Result<Arc<Store>, Failure> {
        let gone = || Failure(StatusCode::GONE, "This account was deleted.".into());
        self.store.clone().ok_or_else(gone)
    }
}

/// What everyone's [`Web`] shares.
pub struct Services {
    client: TmdbClient,
    letterboxd: LetterboxdClient,
    /// Downloads for the website alone, so clearing them can't touch anything else.
    cache_dir: Option<PathBuf>,
    rankings: Semaphore,
    /// Visitors' rankings running at once, so members always have a turn of their own.
    previews: Semaphore,
    /// Visitors' rankings, for [`PREVIEWS`].
    previews_today: Limiter<()>,
    /// Visitors' scores, by lowercase Letterboxd username and country.
    previewed: Mutex<HashMap<(String, Region), (Instant, Preview)>>,
    /// Films for visitors, by country. At most one list per two letters, however many
    /// countries visitors claim to be in.
    in_cinemas: Mutex<HashMap<Region, Arc<tokio::sync::Mutex<InCinemas>>>>,
}

/// A visitor's scores for the homepage's films, from their recent Letterboxd ratings.
#[derive(Clone, Serialize)]
pub(crate) struct Preview {
    username: String,
    /// The rated films the scores come from.
    ratings: usize,
    films: Vec<CinemaFilm>,
}

/// The films in [`Services::in_cinemas`], and when to look for newer ones.
#[derive(Default)]
struct InCinemas {
    films: Vec<CinemaFilm>,
    next_look: Option<Instant>,
}

#[derive(Clone, Serialize)]
pub(crate) struct CinemaFilm {
    id: u64,
    title: String,
    release_date: String,
    poster: String,
    /// For whoever is signed in. Visitors have none.
    score: Option<u8>,
}

/// The first and last release dates of [`IN_CINEMAS_DAYS`].
fn in_cinemas_dates() -> (String, String) {
    let day = |days| Date::from_unix_days(today() + days).to_string();
    (day(-IN_CINEMAS_DAYS.0), day(IN_CINEMAS_DAYS.1))
}

impl Services {
    /// Looks films up with `client`, caching them under `cache_dir`.
    pub fn new(
        client: TmdbClient,
        letterboxd: LetterboxdClient,
        cache_dir: Option<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            letterboxd,
            cache_dir,
            rankings: Semaphore::new(RANKINGS_AT_ONCE),
            previews: Semaphore::new(1),
            previews_today: Limiter::new(PREVIEWS.0, PREVIEWS.1),
            previewed: Mutex::default(),
            in_cinemas: Mutex::default(),
        })
    }

    fn fetcher(&self, refresh: bool) -> Fetcher {
        let cache = self.cache_dir.as_ref().map(|dir| {
            let cache = DiskCache::new(dir);
            if refresh {
                cache.refreshing()
            } else {
                cache
            }
        });
        Fetcher::new(self.client.clone(), cache)
    }

    fn previewed(&self) -> MutexGuard<'_, HashMap<(String, Region), (Instant, Preview)>> {
        self.previewed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Scores already found lately for `username` (see [`parse_username`]) in `country`
    /// (see [`Services::country_for`]).
    pub(crate) fn cached_preview(&self, username: &str, country: Region) -> Option<Preview> {
        let previewed = self.previewed();
        let (at, preview) = previewed.get(&(username.to_lowercase(), country))?;
        (at.elapsed() < PREVIEW_MAX_AGE).then(|| preview.clone())
    }

    /// Scores the homepage's films for `country` from `username`'s recent Letterboxd
    /// ratings, for someone without an account. Nothing is saved but the scores, for a while.
    pub(crate) async fn preview(
        &self,
        username: &str,
        country: Region,
    ) -> Result<Preview, Failure> {
        let busy = || {
            let why = "Lots of people are trying Movie Match right now. Try again in a minute.";
            Failure(StatusCode::SERVICE_UNAVAILABLE, why.into())
        };
        let found = self.find_preview(username, country);
        let preview = tokio::time::timeout(PREVIEW_TIMEOUT, found)
            .await
            .map_err(|_| busy())??;
        let mut previewed = self.previewed();
        if previewed.len() >= PREVIEWS_KEPT {
            previewed.retain(|_, (at, _)| at.elapsed() < PREVIEW_MAX_AGE);
        }
        if previewed.len() < PREVIEWS_KEPT {
            let key = (username.to_lowercase(), country);
            previewed.insert(key, (Instant::now(), preview.clone()));
        }
        Ok(preview)
    }

    async fn find_preview(&self, username: &str, country: Region) -> Result<Preview, Failure> {
        let Ok(_turn) = self.previews.acquire().await else {
            return Err(anyhow::anyhow!("the server is shutting down").into());
        };
        let movies = self
            .letterboxd
            .recent_ratings(username)
            .await
            .map_err(|err| Failure(StatusCode::BAD_GATEWAY, format!("{err:#}.")))?;
        if movies.len() < PREVIEW_MIN_RATINGS {
            return Err(Failure::bad(format!(
                "Scores need at least {PREVIEW_MIN_RATINGS} rated films in your recent \
                 Letterboxd activity, and {username} has {}. Create an account to import your \
                 whole history instead.",
                movies.len()
            )));
        }
        if !self.previews_today.allow(()) {
            let why = "Lots of people have tried Movie Match today. Try again tomorrow, or \
                       create an account.";
            return Err(Failure(StatusCode::TOO_MANY_REQUESTS, why.into()));
        }
        let Ok(_ranking) = self.rankings.acquire().await else {
            return Err(anyhow::anyhow!("the server is shutting down").into());
        };
        let settings = Settings {
            upcoming_region: country.to_string(),
            ..Settings::default()
        };
        let options = settings.options();
        let ranking = recommend::rank_upcoming(&self.fetcher(false), &movies, &options).await;
        // The details, such as folder names, go to the log rather than to a stranger.
        let ranking = ranking.map_err(|err| {
            eprintln!("warning: scoring films for a visitor failed: {err:#}");
            let why = "Movie Match couldn't score films right now. Try again later.";
            Failure(StatusCode::SERVICE_UNAVAILABLE, why.into())
        })?;
        Ok(Preview {
            username: username.to_string(),
            ratings: ranking.resolved.rated.len(),
            films: best_in_cinemas(&ranking, &BTreeSet::new()),
        })
    }

    /// The country whose films to show someone in `country`: theirs, unless TMDB knows too
    /// few films there or they didn't say, then America.
    pub(crate) async fn country_for(&self, country: Option<Region>) -> Region {
        match country {
            Some(country) if self.in_cinemas_of(country).await.len() >= IN_CINEMAS_FEWEST => {
                country
            }
            _ => Region::US,
        }
    }

    /// Popular films just out in cinemas or about to be in `country` (see
    /// [`Services::country_for`]), oldest first.
    pub(crate) async fn in_cinemas(&self, country: Option<Region>) -> Vec<CinemaFilm> {
        let country = self.country_for(country).await;
        self.in_cinemas_of(country).await
    }

    /// [`Services::in_cinemas`] for `country`. The last ones found if TMDB can't say, so
    /// maybe none. Visitors who ask at once share one request.
    async fn in_cinemas_of(&self, country: Region) -> Vec<CinemaFilm> {
        let known = {
            let mut lists = self
                .in_cinemas
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Arc::clone(lists.entry(country).or_default())
        };
        let mut known = known.lock().await;
        if known.next_look.is_none_or(|at| at <= Instant::now()) {
            let found = self.find_in_cinemas(country);
            let found = tokio::time::timeout(IN_CINEMAS_TIMEOUT, found).await;
            let wait = match found.context("TMDB took too long").flatten() {
                Ok(films) => {
                    known.films = films;
                    IN_CINEMAS_MAX_AGE
                }
                Err(err) => {
                    eprintln!("warning: can't list films for the homepage in {country}: {err:#}");
                    IN_CINEMAS_RETRY
                }
            };
            known.next_look = Some(Instant::now() + wait);
        }
        known.films.clone()
    }

    async fn find_in_cinemas(&self, country: Region) -> anyhow::Result<Vec<CinemaFilm>> {
        let (from, to) = in_cinemas_dates();
        // Without a country, the list fills up with films that never reach cinemas. With
        // one, each film's date is the one there.
        let query = Discover {
            from: Some(&from),
            to: Some(&to),
            theatrical_in: Some(country),
            ..Discover::default()
        };
        let found = self.client.discover(query, 1).await?.results.into_iter();
        let today = Date::from_unix_days(today()).to_string();
        let mut films: Vec<_> = found
            .filter(|film| {
                film.release_date > today || film.vote_count.unwrap_or(0) >= OUT_NOW_MIN_VOTES
            })
            .filter_map(|film| {
                Some(CinemaFilm {
                    id: film.id,
                    poster: film.poster_url("w342")?,
                    title: film.title,
                    release_date: film.release_date,
                    score: None,
                })
            })
            .collect();
        films.sort_by(|a, b| a.release_date.cmp(&b.release_date));
        Ok(films)
    }
}

/// One person's library.
pub struct Web {
    services: Arc<Services>,
    work: Limiter<()>,
    data: Mutex<Data>,
}

pub(crate) type Answer<T> = Result<Json<T>, Failure>;

/// What a change did, in words for the user.
#[derive(Serialize)]
pub(crate) struct Done {
    message: String,
}

pub(crate) fn done(message: impl Into<String>) -> Answer<Done> {
    Ok(Json(Done {
        message: message.into(),
    }))
}

impl Web {
    /// The library in `store`. Files that can't be read are reported on the pages.
    pub fn new(services: Arc<Services>, store: Store) -> Arc<Self> {
        let mut data = Data::default();
        let mut report = |err: anyhow::Error| {
            eprintln!("warning: {err:#}");
            let why = "Some of your saved data couldn't be read, so it was set aside on the \
                       server. Its log says why.";
            data.error = Some(why.into());
        };
        let settings = store.load_settings().unwrap_or_else(|err| {
            report(err);
            None
        });
        let ratings = store.load_ratings().unwrap_or_else(|err| {
            report(err);
            None
        });
        let not_interested = store.load_not_interested().unwrap_or_else(|err| {
            report(err);
            BTreeSet::new()
        });
        data.has_settings = settings.is_some();
        data.settings = settings.unwrap_or_default();
        data.ratings = ratings;
        data.not_interested = not_interested;
        data.store = Some(Arc::new(store));
        Arc::new(Self {
            services,
            work: Limiter::new(WORK_PER_MINUTE, Duration::from_secs(60)),
            data: Mutex::new(data),
        })
    }

    /// Forgets everything and deletes the files. Whatever is still running for this
    /// library finds nowhere to save.
    pub fn delete(&self) -> anyhow::Result<()> {
        let mut data = self.data();
        let old = std::mem::take(&mut *data);
        if let Some(job) = old.job {
            job.task.abort();
        }
        match old.store.map(|store| std::fs::remove_dir_all(store.dir())) {
            Some(Err(err)) if err.kind() != std::io::ErrorKind::NotFound => Err(err.into()),
            _ => Ok(()),
        }
    }

    /// Starts a ranking, then a Letterboxd sync, unless one was started today.
    pub fn rank_if_stale(self: &Arc<Self>) {
        let mut data = self.data();
        if data.job.is_none() && data.ranked_on != Some(today()) {
            self.start_ranking(&mut data, false, true);
        }
    }

    fn data(&self) -> MutexGuard<'_, Data> {
        // Nothing leaves the data half-changed, so it's still good after a panic.
        self.data.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fetcher(&self, refresh: bool) -> Fetcher {
        self.services.fetcher(refresh)
    }

    /// Ranks in the background, replacing any ranking in progress. With `then_sync`,
    /// picks up new Letterboxd ratings once it's done. Does nothing without ratings.
    fn start_ranking(self: &Arc<Self>, data: &mut Data, refresh: bool, then_sync: bool) {
        let Some(movies) = data.ratings.as_ref().map(|r| r.movies.clone()) else {
            return;
        };
        if let Some(job) = data.job.take() {
            job.task.abort();
        }
        data.last_job += 1;
        let id = data.last_job;
        data.ranked_on = Some(today());
        let options = data.settings.options();
        let web = Arc::clone(self);
        let task = tokio::spawn(async move {
            let Ok(turn) = web.services.rankings.acquire().await else {
                return;
            };
            let reporter = Arc::clone(&web);
            let report = move |stage: Stage| {
                if let Some(job) = reporter.data().job.as_mut().filter(|job| job.id == id) {
                    job.stage = Some(stage);
                }
            };
            let fetcher = web.fetcher(refresh);
            let result =
                recommend::rank_upcoming_reporting(&fetcher, &movies, &options, report).await;
            drop(turn);
            if !web.finish_ranking(id, result) {
                return;
            }
            if then_sync && web.username().is_some() {
                if let Err(Failure(_, err)) = web.sync().await {
                    web.data().error = Some(err);
                }
            }
        });
        data.job = Some(RankingJob {
            id,
            stage: None,
            task: task.abort_handle(),
        });
    }

    /// Keeps job `id`'s ranking and saves the TMDB ids it found, so the next run skips
    /// the title searches. Returns whether it finished well; `false` too for a job
    /// replaced by a newer one, whose result no longer fits the ratings.
    fn finish_ranking(&self, id: u64, result: anyhow::Result<Ranking>) -> bool {
        let mut guard = self.data();
        let data = &mut *guard;
        if data.job.as_ref().is_none_or(|job| job.id != id) {
            return false;
        }
        data.job = None;
        data.version += 1;
        let ranking = match result {
            Ok(ranking) => ranking,
            Err(err) => {
                eprintln!("warning: ranking failed: {err:#}");
                // So the next check tries again rather than waiting for tomorrow.
                data.ranked_on = None;
                data.error = Some(format!("{err:#}"));
                return false;
            }
        };
        data.error = None;
        if let (Some(ratings), Some(store)) = (&mut data.ratings, &data.store) {
            if ranking.resolved.save_ids(&mut ratings.movies) {
                if let Err(err) = store.save_ratings(ratings) {
                    data.error = Some(Failure::unsaved(err).1);
                }
            }
        }
        if let Some(resync) = &mut data.resync {
            resync.finish(&ranking, &data.not_interested);
        }
        data.ranking = Some(ranking);
        true
    }

    /// Saves `movies` as the ratings and ranks them. `changes` is what a re-sync
    /// changed, `None` for a first import. Returns what happened, for the user.
    fn apply_ratings(
        self: &Arc<Self>,
        data: &mut Data,
        movies: Vec<RatedMovie>,
        changes: Option<Vec<RatingChange>>,
        source: String,
    ) -> Result<String, Failure> {
        if movies.len() > MAX_RATINGS {
            return Err(Failure::bad(format!(
                "That's {} ratings. The most you can have here is {MAX_RATINGS}.",
                movies.len()
            )));
        }
        let saved = SavedRatings { source, movies };
        let store = data.store()?;
        store.save_ratings(&saved).map_err(Failure::unsaved)?;
        let before = data.ratings.take().map(|r| r.movies).unwrap_or_default();
        let message = match changes {
            Some(changes) => {
                let resync = Resync::new(
                    changes,
                    before,
                    &saved.movies,
                    data.ranking.take(),
                    data.resync.take(),
                );
                let message = format!("Re-synced: {}.", resync::summary(&resync.ratings));
                data.resync = Some(resync);
                message
            }
            None => {
                data.resync = None;
                format!(
                    "Imported {} ratings from {}.",
                    saved.movies.len(),
                    saved.source
                )
            }
        };
        data.ratings = Some(saved);
        data.ranking = None;
        data.version += 1;
        self.start_ranking(data, false, false);
        Ok(message)
    }

    fn username(&self) -> Option<String> {
        parse_username(&self.data().settings.letterboxd_username)
    }

    /// Adds and updates ratings from the user's public Letterboxd feed. Nothing is
    /// removed, since the feed holds only their latest entries.
    async fn sync(self: &Arc<Self>) -> Result<String, Failure> {
        let Some(username) = self.username() else {
            return Err(Failure::bad(
                "Add your Letterboxd username under Settings first.",
            ));
        };
        self.data().syncing = true;
        let recent = self.services.letterboxd.recent_ratings(&username).await;
        let mut guard = self.data();
        let data = &mut *guard;
        data.syncing = false;
        let recent = recent.map_err(|err| {
            Failure(
                StatusCode::BAD_GATEWAY,
                format!("Letterboxd sync failed: {err:#}"),
            )
        })?;
        let Some(old) = &data.ratings else {
            if recent.is_empty() {
                return Err(Failure::bad(format!(
                    "No rated films in {username}'s recent Letterboxd activity. Import \
                     ratings.csv from your Letterboxd export for your full history."
                )));
            }
            let source = format!("Letterboxd ({username}, recent ratings only)");
            return self.apply_ratings(data, recent, None, source);
        };
        let (movies, changes) = resync::update(&old.movies, recent);
        if !changes.is_empty() {
            let source = old.source.clone();
            return self.apply_ratings(data, movies, Some(changes), source);
        }
        if movies != old.movies {
            // Only TMDB ids the feed filled in: worth keeping, nothing to show.
            let saved = SavedRatings {
                source: old.source.clone(),
                movies,
            };
            let store = data.store()?;
            store.save_ratings(&saved).map_err(Failure::unsaved)?;
            data.ratings = Some(saved);
            self.start_ranking(data, false, false);
        }
        Ok("Already up to date: no new ratings on Letterboxd.".into())
    }
}

/// A signed-in person's API. Every handler needs their [`Web`] as an extension, which
/// only [`crate::site`] adds, so one that skipped signing in would fail.
pub fn router<S: Clone + Send + Sync + 'static>() -> Router<S> {
    let work = Router::new()
        .route("/api/search", get(search))
        .route("/api/explain/{id}", get(explain))
        .route("/api/watch/{id}", get(watch))
        .route("/api/rank", post(rank))
        .route("/api/import", post(import_ratings))
        .route("/api/sync", post(sync))
        .route("/api/interest", post(set_interest))
        .route("/api/match", post(set_match))
        .route("/api/settings", post(save_settings))
        .route("/api/resync/dismiss", post(dismiss_resync))
        .route("/api/clear", post(clear_downloads))
        .route_layer(middleware::from_fn(not_too_fast));
    Router::new()
        .route("/api/state", get(state))
        .route("/api/lists/{list}", get(list))
        .route("/api/in-cinemas/scored", get(scored_in_cinemas))
        .route("/api/ratings", get(ratings))
        .merge(work)
        .layer(DefaultBodyLimit::max(MAX_UPLOAD))
}

/// Holds one person to [`WORK_PER_MINUTE`], so nobody can use up the server or its TMDB
/// allowance for everyone else.
async fn not_too_fast(
    Extension(web): Extension<Arc<Web>>,
    request: Request,
    next: Next,
) -> Response {
    if web.work.allow(()) {
        return next.run(request).await;
    }
    Failure(
        StatusCode::TOO_MANY_REQUESTS,
        "That's a lot at once. Try again in a minute.".into(),
    )
    .into_response()
}

#[derive(Serialize)]
struct Overview<'a> {
    version: u64,
    ratings: Option<RatingsOverview<'a>>,
    /// `None` until a ranking finishes.
    ranking: Option<RankingOverview>,
    /// The ranking in progress.
    job: Option<JobOverview>,
    syncing: bool,
    error: Option<&'a str>,
    resync: Option<ResyncOverview<'a>>,
    settings: &'a Settings,
    /// The country streaming services are shown for.
    watch_region: String,
}

#[derive(Serialize)]
struct RatingsOverview<'a> {
    source: &'a str,
    total: usize,
    liked: usize,
    between: usize,
    disliked: usize,
    liked_from: f32,
    disliked_up_to: f32,
}

#[derive(Serialize)]
struct RankingOverview {
    upcoming: usize,
    recent: usize,
    unmatched: usize,
}

#[derive(Serialize)]
struct JobOverview {
    stage: Option<Stage>,
}

#[derive(Serialize)]
struct ResyncOverview<'a> {
    summary: String,
    changes: &'a [RatingChange],
    /// `None` until the lists are compared, or if they can't be.
    upcoming: Option<Vec<Moved>>,
    recent: Option<Vec<Moved>>,
    waiting: bool,
}

fn watch_region(settings: &Settings) -> Region {
    Region::parse(&settings.upcoming_region).unwrap_or(Region::US)
}

async fn state(Extension(web): Extension<Arc<Web>>) -> Response {
    let data = web.data();
    let ratings = data.ratings.as_ref().map(|r| {
        let count = |keep: fn(f32) -> bool| r.movies.iter().filter(|m| keep(m.rating())).count();
        let liked = count(|rating| rating >= LIKED_FROM);
        let disliked = count(|rating| rating <= DISLIKED_UP_TO);
        RatingsOverview {
            source: &r.source,
            total: r.movies.len(),
            liked,
            between: r.movies.len() - liked - disliked,
            disliked,
            liked_from: LIKED_FROM,
            disliked_up_to: DISLIKED_UP_TO,
        }
    });
    let resync = data.resync.as_ref().map(|resync| {
        let (upcoming, recent) = resync
            .moves(&data.not_interested)
            .map(|moved| (moved.upcoming, moved.recent))
            .unzip();
        ResyncOverview {
            summary: resync::summary(&resync.ratings),
            changes: &resync.ratings,
            upcoming,
            recent,
            waiting: resync.is_waiting(),
        }
    });
    Json(Overview {
        version: data.version,
        ratings,
        ranking: data.ranking.as_ref().map(|r| RankingOverview {
            upcoming: r.ranked.len(),
            recent: r.recent.len(),
            unmatched: r.resolved.unmatched.len(),
        }),
        job: data
            .job
            .as_ref()
            .map(|job| JobOverview { stage: job.stage }),
        syncing: data.syncing,
        error: data.error.as_deref(),
        resync,
        settings: &data.settings,
        watch_region: watch_region(&data.settings).to_string(),
    })
    .into_response()
}

/// What the pages show about any film.
#[derive(Serialize)]
struct Film<'a> {
    id: u64,
    title: &'a str,
    release_date: &'a str,
    poster: Option<String>,
    overview: Option<&'a str>,
}

impl<'a> Film<'a> {
    fn new(movie: &'a MovieDetails) -> Self {
        Self {
            id: movie.id,
            title: &movie.title,
            release_date: &movie.release_date,
            poster: movie.poster_url("w185"),
            overview: movie.overview.as_deref().filter(|text| !text.is_empty()),
        }
    }
}

#[derive(Serialize)]
struct Card<'a> {
    place: usize,
    film: Film<'a>,
    score: u8,
    basis: Basis,
    unusual: bool,
    breakdown: &'a Breakdown,
    closest_liked: Option<&'a (String, f32)>,
    closest_disliked: Option<&'a (String, f32)>,
    reasons: &'a [String],
}

impl<'a> Card<'a> {
    fn new(place: usize, ranked: &'a Ranked) -> Self {
        Self {
            place,
            film: Film::new(&ranked.movie),
            score: ranked.score,
            basis: ranked.breakdown.basis(),
            unusual: ranked.breakdown.is_unusual(),
            breakdown: &ranked.breakdown,
            closest_liked: ranked.closest_liked.as_ref(),
            closest_disliked: ranked.closest_disliked.as_ref(),
            reasons: &ranked.reasons,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ListQuery {
    title: String,
    genre: Option<u32>,
    month: Option<String>,
    min_score: u8,
    hide_unusual: bool,
    not_interested: bool,
    sort: ListSort,
    /// Every film without one.
    limit: Option<usize>,
}

#[derive(Serialize)]
struct ListAnswer<'a> {
    total: usize,
    /// How many are marked not interested.
    hidden: usize,
    genres: Vec<(u32, String)>,
    months: Vec<String>,
    films: Vec<Card<'a>>,
}

/// Upcoming or Recent, filtered. `null` until there's a ranking.
async fn list(
    Extension(web): Extension<Arc<Web>>,
    Path(which): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Response, Failure> {
    let data = web.data();
    let list = match (which.as_str(), &data.ranking) {
        ("upcoming", Some(ranking)) => &ranking.ranked,
        ("recent", Some(ranking)) => &ranking.recent,
        ("upcoming" | "recent", None) => return Ok(Json(()).into_response()),
        _ => return Err(Failure(StatusCode::NOT_FOUND, "no such list".into())),
    };
    let filter = ListFilter {
        title: query.title,
        genre: query.genre,
        month: query.month,
        min_score: query.min_score,
        hide_unusual: query.hide_unusual,
        not_interested: query.not_interested,
    };
    let limit = query.limit.unwrap_or(usize::MAX);
    let films = filter::filter_list(list, &data.not_interested, &filter, query.sort, limit);
    Ok(Json(ListAnswer {
        total: list.len(),
        hidden: list
            .iter()
            .filter(|r| data.not_interested.contains(&r.movie.id))
            .count(),
        genres: filter::genres(list),
        months: filter::months(list),
        films: films
            .into_iter()
            .map(|(place, ranked)| Card::new(place, ranked))
            .collect(),
    })
    .into_response())
}

/// The best matches among films just out or about to be, oldest first. None until there's
/// a ranking.
async fn scored_in_cinemas(Extension(web): Extension<Arc<Web>>) -> Json<Vec<CinemaFilm>> {
    let data = web.data();
    let films = data.ranking.as_ref().map_or_else(Vec::new, |ranking| {
        best_in_cinemas(ranking, &data.not_interested)
    });
    Json(films)
}

/// `ranking`'s best matches among films just out or about to be, and a few of its worst
/// (see [`pick_in_cinemas`]), leaving out the films `not_interested`.
fn best_in_cinemas(ranking: &Ranking, not_interested: &BTreeSet<u64>) -> Vec<CinemaFilm> {
    let (from, to) = in_cinemas_dates();
    let films = ranking
        .recent
        .iter()
        .chain(&ranking.ranked)
        .filter(|ranked| !not_interested.contains(&ranked.movie.id))
        .filter(|ranked| {
            (from.as_str()..=to.as_str()).contains(&ranked.movie.release_date.as_str())
        })
        .filter_map(|ranked| {
            let film = CinemaFilm {
                id: ranked.movie.id,
                poster: ranked.movie.poster_url("w342")?,
                title: ranked.movie.title.clone(),
                release_date: ranked.movie.release_date.clone(),
                score: Some(ranked.score),
            };
            Some((film, ranked.movie.vote_count.unwrap_or(0)))
        })
        .collect();
    pick_in_cinemas(films)
}

/// [`SCORED_IN_CINEMAS`] of `films` (each with its votes), oldest first: the best scores,
/// and in place of the last few, the [`LOWS_IN_CINEMAS`] lowest among widely seen films.
fn pick_in_cinemas(mut films: Vec<(CinemaFilm, u32)>) -> Vec<CinemaFilm> {
    films.sort_by_key(|(film, _)| std::cmp::Reverse(film.score));
    let best = films.len().min(SCORED_IN_CINEMAS - LOWS_IN_CINEMAS);
    let rest = films.split_off(best);
    // The lowest come last.
    let lows: Vec<u64> = rest
        .iter()
        .rev()
        .filter(|(_, votes)| *votes >= WIDELY_SEEN_VOTES)
        .take(LOWS_IN_CINEMAS)
        .map(|(film, _)| film.id)
        .collect();
    let (lows, others): (Vec<_>, Vec<_>) = rest
        .into_iter()
        .partition(|(film, _)| lows.contains(&film.id));
    // The next best fill any places the lows don't.
    let room = SCORED_IN_CINEMAS - best - lows.len();
    films.extend(others.into_iter().take(room));
    films.extend(lows);
    let mut films: Vec<CinemaFilm> = films.into_iter().map(|(film, _)| film).collect();
    films.sort_by(|a, b| a.release_date.cmp(&b.release_date));
    films
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RatingsQuery {
    title: String,
    group: RatingGroup,
    sort: RatingSort,
}

#[derive(Serialize)]
struct RatingRow {
    row: usize,
    title: String,
    year: Option<u16>,
    rating: f32,
    tmdb_id: Option<u64>,
    /// The matched film's title and release date on TMDB, once ranked.
    matched: Option<(String, String)>,
}

async fn ratings(
    Extension(web): Extension<Arc<Web>>,
    Query(query): Query<RatingsQuery>,
) -> Json<Vec<RatingRow>> {
    let data = web.data();
    let Some(ratings) = &data.ratings else {
        return Json(Vec::new());
    };
    let matched: HashMap<u64, &MovieDetails> = data
        .ranking
        .iter()
        .flat_map(|r| &r.resolved.rated)
        .map(|r| (r.movie.id, &r.movie))
        .collect();
    let rows = filter::filter_ratings(
        &ratings.movies,
        &query.title,
        query.group,
        query.sort,
        None,
        |id| matched.get(&id).map(|m| m.release_date.as_str()),
    );
    let rows = rows
        .into_iter()
        .map(|row| {
            let movie = &ratings.movies[row];
            RatingRow {
                row,
                title: movie.label(),
                year: movie.year,
                rating: movie.rating(),
                tmdb_id: movie.tmdb_id,
                matched: movie
                    .tmdb_id
                    .and_then(|id| matched.get(&id))
                    .map(|m| (m.title.clone(), m.release_date.clone())),
            }
        })
        .collect();
    Json(rows)
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
}

#[derive(Serialize)]
struct Found {
    id: u64,
    title: String,
    release_date: String,
}

async fn search(
    Extension(web): Extension<Arc<Web>>,
    Query(query): Query<SearchQuery>,
) -> Answer<Vec<Found>> {
    if query.q.trim().is_empty() {
        return Ok(Json(Vec::new()));
    }
    let found = recommend::search_movies(&web.fetcher(false), &query.q).await?;
    Ok(Json(
        found
            .into_iter()
            .map(|movie| Found {
                id: movie.id,
                title: movie.title,
                release_date: movie.release_date,
            })
            .collect(),
    ))
}

#[derive(Serialize)]
struct ExplainAnswer<'a> {
    film: Film<'a>,
    your_rating: Option<f32>,
    basis: Basis,
    unusual: bool,
    explanation: &'a Explanation,
}

async fn explain(
    Extension(web): Extension<Arc<Web>>,
    Path(id): Path<u64>,
) -> Result<Response, Failure> {
    let (movies, options) = {
        let data = web.data();
        let Some(ratings) = &data.ratings else {
            return Err(Failure::bad("Import your ratings first."));
        };
        (ratings.movies.clone(), data.settings.options())
    };
    let found = recommend::explain_movie_id(&web.fetcher(false), &movies, &options, id).await?;
    let Some(explained) = found else {
        return Err(Failure(
            StatusCode::NOT_FOUND,
            "TMDB no longer has that movie.".into(),
        ));
    };
    let breakdown = &explained.explanation.breakdown;
    Ok(Json(ExplainAnswer {
        film: Film::new(&explained.movie),
        your_rating: explained.your_rating,
        basis: breakdown.basis(),
        unusual: breakdown.is_unusual(),
        explanation: &explained.explanation,
    })
    .into_response())
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WatchQuery {
    /// For the YouTube search offered when TMDB has no trailer.
    title: String,
    release_date: String,
}

#[derive(Serialize)]
struct WatchAnswer {
    trailer: Option<Trailer>,
    trailer_search: Option<String>,
    region: String,
    /// How, and the services that offer the film that way.
    services: Vec<(&'static str, Vec<String>)>,
    page: String,
}

async fn watch(
    Extension(web): Extension<Arc<Web>>,
    Path(id): Path<u64>,
    Query(query): Query<WatchQuery>,
) -> Answer<WatchAnswer> {
    let region = watch_region(&web.data().settings);
    let info = web.fetcher(false).watch_info(id).await?;
    Ok(Json(WatchAnswer {
        trailer_search: trailer_search_url(&query.title, &query.release_date),
        region: region.to_string(),
        services: info
            .services(region)
            .into_iter()
            .map(|(how, names)| (how, names.into_iter().map(str::to_string).collect()))
            .collect(),
        page: watch_page_url(id, region),
        trailer: info.trailer,
    }))
}

#[derive(Deserialize)]
struct RankBody {
    /// Fetch fresh lists and details instead of reusing downloads.
    refresh: bool,
}

async fn rank(Extension(web): Extension<Arc<Web>>, Json(body): Json<RankBody>) -> Answer<Done> {
    let mut data = web.data();
    if data.ratings.is_none() {
        return Err(Failure::bad("Import your ratings first."));
    }
    if body.refresh {
        if data
            .refreshed
            .is_some_and(|at| at.elapsed() < REFRESH_EVERY)
        {
            return Err(Failure(
                StatusCode::TOO_MANY_REQUESTS,
                "Everything was downloaded again minutes ago, so it's up to date.".into(),
            ));
        }
        data.refreshed = Some(Instant::now());
    }
    web.start_ranking(&mut data, body.refresh, false);
    done("Ranking your lists again.")
}

#[derive(Deserialize)]
struct ImportQuery {
    /// The file's name, which tells its format.
    name: String,
    /// The country of the browser's language, for the first import.
    region: Option<String>,
}

async fn import_ratings(
    Extension(web): Extension<Arc<Web>>,
    Query(query): Query<ImportQuery>,
    text: String,
) -> Answer<Done> {
    let movies = import::parse_ratings(&query.name, &text)
        .map_err(|err| Failure::bad(format!("{err:#}")))?;
    if movies.is_empty() {
        return Err(Failure::bad(
            "No rated movies found in that file. Use ratings.csv from your Letterboxd export.",
        ));
    }
    let mut guard = web.data();
    let data = &mut *guard;
    if !data.has_settings {
        if let Some(region) = query.region.as_deref().and_then(Region::parse) {
            // A start like the desktop app's, which takes the computer's country.
            data.settings.upcoming_region = region.to_string();
        }
    }
    let (movies, changes) = match &data.ratings {
        Some(old) => {
            let (movies, changes) = resync::merge(&old.movies, movies);
            (movies, Some(changes))
        }
        None => (movies, None),
    };
    if changes.as_ref().is_some_and(Vec::is_empty) {
        // Left as it is: the export may list the same ratings in another order, and a
        // ranking in progress maps the ids it finds onto rows by position.
        return done("Already up to date: no ratings changed since the last import.");
    }
    if !data.has_settings {
        let store = data.store()?;
        let saved = store.save_settings(&data.settings);
        saved.map_err(Failure::unsaved)?;
        data.has_settings = true;
    }
    done(web.apply_ratings(data, movies, changes, query.name)?)
}

async fn sync(Extension(web): Extension<Arc<Web>>) -> Answer<Done> {
    // On its own task, so it finishes even if the page is closed meanwhile.
    let synced = tokio::spawn(async move { web.sync().await }).await;
    done(synced.map_err(anyhow::Error::new)??)
}

#[derive(Deserialize)]
struct InterestBody {
    id: u64,
    interested: bool,
}

/// Marks a film not interested, or brings it back. Scores are unaffected.
async fn set_interest(
    Extension(web): Extension<Arc<Web>>,
    Json(body): Json<InterestBody>,
) -> Answer<Done> {
    let mut data = web.data();
    let mut films = data.not_interested.clone();
    if body.interested {
        films.remove(&body.id);
    } else {
        films.insert(body.id);
    }
    let saved = data.store()?.save_not_interested(&films);
    saved.map_err(Failure::unsaved)?;
    data.not_interested = films;
    data.version += 1;
    done(if body.interested {
        "Back in your lists."
    } else {
        "Hidden from your lists."
    })
}

#[derive(Deserialize)]
struct MatchBody {
    row: usize,
    /// The rating expected in that row, as another tab may have changed the list.
    title: String,
    year: Option<u16>,
    /// A pasted TMDB link or id; `None` to look the film up by title again.
    link: Option<String>,
}

/// Fixes or clears one rating's TMDB match, then ranks again.
async fn set_match(
    Extension(web): Extension<Arc<Web>>,
    Json(body): Json<MatchBody>,
) -> Answer<Done> {
    let found = match &body.link {
        None => None,
        Some(link) => {
            let id = parse_movie_id(link).ok_or_else(|| {
                Failure::bad("Paste a themoviedb.org/movie/… link or just the number.")
            })?;
            // Checked first, so a wrong or deleted id is never saved.
            let mut found = web.fetcher(false).details_if_found(&[id]).await?;
            Some(found.pop().flatten().ok_or_else(|| {
                Failure::bad(format!(
                    "TMDB has no movie with id {id}. Paste the link from the movie's \
                     themoviedb.org page (it contains /movie/)."
                ))
            })?)
        }
    };
    let mut guard = web.data();
    let data = &mut *guard;
    let mut saved = data
        .ratings
        .clone()
        .ok_or_else(|| Failure::bad("Import your ratings first."))?;
    let movie = saved
        .movies
        .get_mut(body.row)
        .filter(|movie| movie.label() == body.title && movie.year == body.year)
        .ok_or_else(|| {
            Failure(
                StatusCode::CONFLICT,
                "Your ratings changed since this page loaded. Try again.".into(),
            )
        })?;
    movie.tmdb_id = found.as_ref().map(|film| film.id);
    let store = data.store()?;
    store.save_ratings(&saved).map_err(Failure::unsaved)?;
    data.ratings = Some(saved);
    data.version += 1;
    // Replaces a ranking in progress, which used the old ids.
    web.start_ranking(data, false, false);
    done(match found {
        Some(film) => format!("Matched to {}.", film.title),
        None => "Cleared. It'll be looked up by title again.".into(),
    })
}

async fn save_settings(
    Extension(web): Extension<Arc<Web>>,
    Json(mut settings): Json<Settings>,
) -> Answer<Done> {
    settings.upcoming_region = settings.upcoming_region.trim().to_uppercase();
    settings.letterboxd_username = settings.letterboxd_username.trim().to_string();
    if let Some(problem) = settings.problem() {
        return Err(Failure::bad(problem));
    }
    let mut guard = web.data();
    let data = &mut *guard;
    let store = data.store()?;
    store.save_settings(&settings).map_err(Failure::unsaved)?;
    let lists_changed = Settings {
        letterboxd_username: data.settings.letterboxd_username.clone(),
        ..settings.clone()
    } != data.settings;
    data.settings = settings;
    data.has_settings = true;
    data.version += 1;
    if lists_changed && data.ratings.is_some() {
        web.start_ranking(data, false, false);
        return done("Settings saved. Ranking your lists again with them.");
    }
    done("Settings saved.")
}

async fn dismiss_resync(Extension(web): Extension<Arc<Web>>) -> Answer<Done> {
    let mut data = web.data();
    data.resync = None;
    data.version += 1;
    done("")
}

/// Deletes the website's cached TMDB downloads. The next ranking fetches them again. They
/// serve everyone, so only the owner can.
async fn clear_downloads(
    Extension(web): Extension<Arc<Web>>,
    Extension(member): Extension<Member>,
) -> Answer<Done> {
    member.must_be_owner()?;
    if let Some(dir) = &web.services.cache_dir {
        match std::fs::remove_dir_all(dir) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                return Err(Failure::unsaved(
                    anyhow::Error::new(err).context(format!("could not delete {}", dir.display())),
                ));
            }
            _ => {}
        }
    }
    done("Downloaded data cleared.")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Films 1 to `count`, the lower the id the better the score, each with `votes(id)`.
    fn films(count: u64, votes: impl Fn(u64) -> u32) -> Vec<(CinemaFilm, u32)> {
        let film = |id: u64| CinemaFilm {
            id,
            title: format!("Film {id}"),
            release_date: format!("2030-01-{:02}", 31 - id % 30),
            poster: String::new(),
            score: Some(u8::try_from(100 - id).unwrap_or_default()),
        };
        (1..=count).map(|id| (film(id), votes(id))).collect()
    }

    fn ids(picked: &[CinemaFilm]) -> BTreeSet<u64> {
        picked.iter().map(|film| film.id).collect()
    }

    #[test]
    fn the_strip_shows_the_best_and_the_lowest_widely_seen_films() {
        // Only 25 and 28 to 30 have lots of votes: the lowest two of them take the last places.
        let seen = |id| if id == 25 || id >= 28 { 500 } else { 10 };
        let picked = pick_in_cinemas(films(30, seen));
        let mut expected: BTreeSet<u64> = (1..=18).collect();
        expected.extend([29, 30]);
        assert_eq!(ids(&picked), expected);
        let dates: Vec<_> = picked.iter().map(|film| &film.release_date).collect();
        assert!(dates.is_sorted(), "oldest first");
    }

    #[test]
    fn without_widely_seen_lows_the_next_best_are_shown() {
        assert_eq!(ids(&pick_in_cinemas(films(30, |_| 10))), (1..=20).collect());
        let one_low = pick_in_cinemas(films(30, |id| if id == 27 { 500 } else { 10 }));
        let mut expected: BTreeSet<u64> = (1..=19).collect();
        expected.insert(27);
        assert_eq!(ids(&one_low), expected);
        // A low already among the best isn't shown twice.
        assert_eq!(
            ids(&pick_in_cinemas(films(19, |_| 500))),
            (1..=19).collect()
        );
        assert!(pick_in_cinemas(Vec::new()).is_empty());
    }
}
