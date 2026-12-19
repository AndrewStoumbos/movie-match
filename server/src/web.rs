//! The website: the desktop app's screens in a browser, for one user. It keeps their
//! ratings, settings and films they're not interested in on the server, ranks in the
//! background, and answers the pages in `server/web/` as JSON under `/api`.
//!
//! There's no login: anyone who can reach the server can use it, so it's for a home
//! network only.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderName, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use movie_match::cache::DiskCache;
use movie_match::catalog::{today, CatalogOptions};
use movie_match::fetch::Fetcher;
use movie_match::filter::{self, ListFilter, ListSort, RatingGroup, RatingSort};
use movie_match::import;
use movie_match::letterboxd::{parse_username, LetterboxdClient};
use movie_match::profile::{RatedMovie, DISLIKED_UP_TO, LIKED_FROM};
use movie_match::recommend::{self, Options, Ranking, Stage};
use movie_match::resync::{self, Moved, RatingChange, Resync};
use movie_match::scoring::{Basis, Breakdown, Explanation, Ranked};
use movie_match::store::{SavedRatings, Store};
use movie_match::tmdb::{parse_movie_id, MovieDetails, Region, TmdbClient};
use movie_match::watch::{trailer_search_url, watch_page_url, Trailer};
use serde::{Deserialize, Serialize};

/// How often the server checks whether today's lists still need ranking.
const FRESHNESS_CHECK: Duration = Duration::from_secs(60 * 60);

/// The largest ratings file accepted. Letterboxd exports are well under 1 MB.
const MAX_UPLOAD: usize = 10 * 1024 * 1024;

/// The header the pages send with every change. Another website's page can't add it to
/// a request without the browser asking this server first, which it never allows, so
/// no other site can change anything here through the user's browser. That holds only
/// because [`crate::app`] refuses sites posing as this one.
const CHANGE_HEADER: HeaderName = HeaderName::from_static("x-movie-match");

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
}

#[derive(Default)]
struct Data {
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
    resync: Option<Resync>,
    syncing: bool,
    /// Why the last background ranking or sync failed, until one works.
    error: Option<String>,
    /// Goes up whenever what the pages show changes, so they know to load it again.
    version: u64,
}

pub struct Web {
    client: TmdbClient,
    letterboxd: LetterboxdClient,
    /// Downloads for the website alone, so clearing them can't touch anything else.
    cache_dir: Option<PathBuf>,
    store: Store,
    data: Mutex<Data>,
}

/// An error answer: a status, and a message for the user.
struct Failure(StatusCode, String);

impl Failure {
    fn bad(message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, message.into())
    }
}

impl From<anyhow::Error> for Failure {
    fn from(err: anyhow::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{err:#}"))
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

type Answer<T> = Result<Json<T>, Failure>;

/// What a change did, in words for the user.
#[derive(Serialize)]
struct Done {
    message: String,
}

fn done(message: impl Into<String>) -> Answer<Done> {
    Ok(Json(Done {
        message: message.into(),
    }))
}

impl Web {
    /// The website for the files in `store`, looking films up with `client` and caching
    /// them under `cache_dir`. Files that can't be read are reported on the pages.
    pub fn new(
        client: TmdbClient,
        letterboxd: LetterboxdClient,
        store: Store,
        cache_dir: Option<PathBuf>,
    ) -> Arc<Self> {
        let mut data = Data::default();
        let mut report = |err: anyhow::Error| {
            eprintln!("warning: {err:#}");
            data.error = Some(format!("{err:#}"));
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
        Arc::new(Self {
            client,
            letterboxd,
            cache_dir,
            store,
            data: Mutex::new(data),
        })
    }

    /// Ranks and syncs from Letterboxd at the start of every day, and when the server
    /// starts, so the lists are ready when the pages are opened. Never returns.
    pub async fn keep_fresh(self: Arc<Self>) {
        loop {
            self.rank_if_stale();
            tokio::time::sleep(FRESHNESS_CHECK).await;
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

    /// Ranks in the background, replacing any ranking in progress. With `then_sync`,
    /// picks up new Letterboxd ratings once it's done. Does nothing without ratings.
    fn start_ranking(self: &Arc<Self>, data: &mut Data, refresh: bool, then_sync: bool) {
        let Some(movies) = data.ratings.as_ref().map(|r| r.movies.clone()) else {
            return;
        };
        data.last_job += 1;
        let id = data.last_job;
        data.job = Some(RankingJob { id, stage: None });
        data.ranked_on = Some(today());
        let options = data.settings.options();
        let web = Arc::clone(self);
        tokio::spawn(async move {
            let reporter = Arc::clone(&web);
            let report = move |stage: Stage| {
                if let Some(job) = reporter.data().job.as_mut().filter(|job| job.id == id) {
                    job.stage = Some(stage);
                }
            };
            let fetcher = web.fetcher(refresh);
            let result =
                recommend::rank_upcoming_reporting(&fetcher, &movies, &options, report).await;
            if !web.finish_ranking(id, result) {
                return;
            }
            if then_sync && web.username().is_some() {
                if let Err(Failure(_, err)) = web.sync().await {
                    web.data().error = Some(err);
                }
            }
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
        if let Some(ratings) = &mut data.ratings {
            if ranking.resolved.save_ids(&mut ratings.movies) {
                if let Err(err) = self.store.save_ratings(ratings) {
                    data.error = Some(format!("{err:#}"));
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
        let saved = SavedRatings { source, movies };
        self.store.save_ratings(&saved)?;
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
        let recent = self.letterboxd.recent_ratings(&username).await;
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
            self.store.save_ratings(&saved)?;
            data.ratings = Some(saved);
            self.start_ranking(data, false, false);
        }
        Ok("Already up to date: no new ratings on Letterboxd.".into())
    }
}

/// The pages and their API.
pub fn router(web: Arc<Web>) -> Router {
    Router::new()
        .route("/", get(|| page(HTML, include_str!("../web/index.html"))))
        .route("/app.js", get(|| page(JS, include_str!("../web/app.js"))))
        .route(
            "/style.css",
            get(|| page(CSS, include_str!("../web/style.css"))),
        )
        .route(
            "/icon.png",
            get(|| async {
                let icon: &[u8] = include_bytes!("../../app/assets/icon.png");
                ([(header::CONTENT_TYPE, "image/png")], icon)
            }),
        )
        .route("/api/state", get(state))
        .route("/api/lists/{list}", get(list))
        .route("/api/ratings", get(ratings))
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
        .layer(DefaultBodyLimit::max(MAX_UPLOAD))
        .layer(middleware::from_fn(only_from_the_pages))
        .with_state(web)
}

/// Refuses changes not sent by the website's own pages (see [`CHANGE_HEADER`]).
async fn only_from_the_pages(request: Request, next: Next) -> Response {
    if request.method() == Method::POST && !request.headers().contains_key(CHANGE_HEADER) {
        return Failure(
            StatusCode::FORBIDDEN,
            "changes can only come from the website".into(),
        )
        .into_response();
    }
    next.run(request).await
}

const HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";

/// One of the website's files. Only its own scripts and styles run, and only TMDB's
/// posters load from elsewhere, whatever a film's title or description holds.
async fn page(kind: &'static str, body: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, kind),
            // Checked again on every visit, so an updated server shows at once.
            (header::CACHE_CONTROL, "no-cache"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'self'; img-src 'self' https://image.tmdb.org; \
                 base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        body,
    )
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

async fn state(State(web): State<Arc<Web>>) -> Response {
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
    State(web): State<Arc<Web>>,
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
    State(web): State<Arc<Web>>,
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
    State(web): State<Arc<Web>>,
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

async fn explain(State(web): State<Arc<Web>>, Path(id): Path<u64>) -> Result<Response, Failure> {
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
    State(web): State<Arc<Web>>,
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

async fn rank(State(web): State<Arc<Web>>, Json(body): Json<RankBody>) -> Answer<Done> {
    let mut data = web.data();
    if data.ratings.is_none() {
        return Err(Failure::bad("Import your ratings first."));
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
    State(web): State<Arc<Web>>,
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
        web.store.save_settings(&data.settings)?;
        data.has_settings = true;
    }
    done(web.apply_ratings(data, movies, changes, query.name)?)
}

async fn sync(State(web): State<Arc<Web>>) -> Answer<Done> {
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
async fn set_interest(State(web): State<Arc<Web>>, Json(body): Json<InterestBody>) -> Answer<Done> {
    let mut data = web.data();
    let mut films = data.not_interested.clone();
    if body.interested {
        films.remove(&body.id);
    } else {
        films.insert(body.id);
    }
    web.store.save_not_interested(&films)?;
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
async fn set_match(State(web): State<Arc<Web>>, Json(body): Json<MatchBody>) -> Answer<Done> {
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
    web.store.save_ratings(&saved)?;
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
    State(web): State<Arc<Web>>,
    Json(mut settings): Json<Settings>,
) -> Answer<Done> {
    settings.upcoming_region = settings.upcoming_region.trim().to_uppercase();
    settings.letterboxd_username = settings.letterboxd_username.trim().to_string();
    if let Some(problem) = settings.problem() {
        return Err(Failure::bad(problem));
    }
    // Saved under the lock, like every other file, so two saves at once can't leave the
    // file with one's settings and the server with the other's.
    let mut guard = web.data();
    let data = &mut *guard;
    web.store.save_settings(&settings)?;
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

async fn dismiss_resync(State(web): State<Arc<Web>>) -> Answer<Done> {
    let mut data = web.data();
    data.resync = None;
    data.version += 1;
    done("")
}

/// Deletes the website's cached TMDB downloads. The next ranking fetches them again.
async fn clear_downloads(State(web): State<Arc<Web>>) -> Answer<Done> {
    if let Some(dir) = &web.cache_dir {
        match std::fs::remove_dir_all(dir) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                return Err(anyhow::Error::new(err)
                    .context(format!("could not delete {}", dir.display()))
                    .into());
            }
            _ => {}
        }
    }
    done("Downloaded data cleared.")
}
