//! The app's state and screens.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, RichText};
use movie_match::cache::DiskCache;
use movie_match::catalog::CatalogOptions;
use movie_match::fetch::Fetcher;
use movie_match::filter::{self, ListFilter, ListSort, RatingGroup, RatingSort};
use movie_match::import;
use movie_match::letterboxd::{self, LetterboxdClient};
use movie_match::profile::{self, RatedMovie, DISLIKED_UP_TO, LIKED_FROM};
use movie_match::quality::Role;
use movie_match::recommend::{self, MovieExplanation, Options, Ranking, Stage};
use movie_match::resync::{self, Moved, RatingChange};
use movie_match::scoring::{AudienceView, Basis, Breakdown, Ranked, TrackRecordNudge};
use movie_match::tmdb::{Movie, MovieDetails, Region, TmdbClient};
use movie_match::watch::{self, WatchInfo};
use tokio::runtime::Runtime;

use crate::jobs::Job;
use crate::store::{system_region, SavedRatings, Settings, Store};

const POSTER_SIZE: egui::Vec2 = egui::vec2(72.0, 108.0);
const API_KEY_URL: &str = "https://www.themoviedb.org/settings/api";
const LETTERBOXD_EXPORT_URL: &str = "https://letterboxd.com/settings/data/";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Upcoming,
    Recent,
    Explain,
    Ratings,
    Settings,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ShowCount {
    #[default]
    Top20,
    Top50,
    All,
}

impl ShowCount {
    const ALL: [ShowCount; 3] = [ShowCount::Top20, ShowCount::Top50, ShowCount::All];

    fn limit(self) -> usize {
        match self {
            ShowCount::Top20 => 20,
            ShowCount::Top50 => 50,
            ShowCount::All => usize::MAX,
        }
    }

    fn label(self) -> &'static str {
        match self {
            ShowCount::Top20 => "Top 20",
            ShowCount::Top50 => "Top 50",
            ShowCount::All => "All",
        }
    }
}

/// How Upcoming or Recent is being browsed. Each tab keeps its own.
#[derive(Default)]
struct ListView {
    filter: ListFilter,
    sort: ListSort,
    show: ShowCount,
}

/// How My ratings is being browsed.
#[derive(Default)]
struct RatingsView {
    title: String,
    group: RatingGroup,
    sort: RatingSort,
}

const LIST_SORTS: [(ListSort, &str); 4] = [
    (ListSort::BestMatch, "Best match"),
    (ListSort::EarliestRelease, "Earliest release"),
    (ListSort::LatestRelease, "Latest release"),
    (ListSort::Title, "Title"),
];

fn rating_groups() -> [(RatingGroup, String); 5] {
    [
        (RatingGroup::All, "All ratings".into()),
        (
            RatingGroup::Liked,
            format!("Liked ({}+)", rating_text(LIKED_FROM)),
        ),
        (RatingGroup::Between, "In between".into()),
        (
            RatingGroup::Disliked,
            format!("Disliked ({} or less)", rating_text(DISLIKED_UP_TO)),
        ),
        (RatingGroup::Unmatched, "Not matched".into()),
    ]
}

const RATING_SORTS: [(RatingSort, &str); 5] = [
    (RatingSort::Listed, "File order"),
    (RatingSort::Highest, "Highest rated"),
    (RatingSort::Lowest, "Lowest rated"),
    (RatingSort::Title, "Title"),
    (RatingSort::Newest, "Newest film"),
];

enum Notice {
    Info(String),
    Error(String),
}

/// One film's trailer and where to watch it, shown under the film.
enum Watch {
    Loading(Job<WatchInfo>),
    Ready(WatchInfo),
    Failed(String),
}

/// Something a screen asked for, carried out after drawing so screens can stay
/// simple borrows of the app state.
enum Action {
    Rank {
        refresh: bool,
    },
    /// Search TMDB for movies matching the text.
    Search(String),
    /// Explain the score of one TMDB movie, by id.
    Explain(u64),
    /// Show one film's trailer and where to watch it, or hide them again.
    ToggleWatch(u64),
    /// Mark a film not interested, or undo that.
    SetInterest {
        id: u64,
        title: String,
        interested: bool,
    },
    Import,
    /// Check a pasted TMDB id against TMDB, then save it for that rating row.
    CheckTmdbId(usize, u64),
    /// Forget a rating row's TMDB match, so it's looked up by title again.
    ClearTmdbId(usize),
    OpenTab(Tab),
    /// Hide the last re-sync's changes.
    DismissResync,
    /// Fetch the recent ratings from the Letterboxd username in Settings.
    SyncLetterboxd,
}

/// The last Letterboxd re-sync: what changed in the ratings, and, once the new
/// ranking is in, how the lists moved.
struct Resync {
    ratings: Vec<RatingChange>,
    /// The ranking from before the re-sync, kept until the new one finishes.
    previous: Option<Ranking>,
    /// The ratings `previous` was ranked from. A second re-sync before the ranking
    /// finishes lists its changes from these, so every change behind the moves shows.
    baseline: Vec<RatedMovie>,
    upcoming: Option<Vec<Moved>>,
    recent: Option<Vec<Moved>>,
}

type Explained = Option<MovieExplanation>;

pub struct MovieMatchApp {
    runtime: Runtime,
    store: Store,
    settings: Settings,
    ratings: Option<SavedRatings>,
    tab: Tab,
    notice: Option<Notice>,

    ranking: Option<Ranking>,
    ranking_job: Option<Job<Ranking>>,
    /// The step the current ranking job is on, set from its background thread.
    ranking_stage: Arc<Mutex<Option<Stage>>>,
    /// The films whose trailer and services are showing, by TMDB id.
    watch: HashMap<u64, Watch>,
    /// TMDB ids of the films marked not interested, left out of Upcoming and Recent.
    not_interested: BTreeSet<u64>,
    upcoming_view: ListView,
    recent_view: ListView,
    ratings_view: RatingsView,

    search_query: String,
    /// TMDB's matches for the last search, best first; `None` before any search.
    search_results: Option<Vec<Movie>>,
    search_job: Option<Job<Vec<Movie>>>,
    explained: Explained,
    explain_job: Option<Job<Explained>>,

    /// What's typed in the API key box. The saved key is never shown.
    key_input: String,
    /// Rating row whose TMDB match is being fixed, with the id typed so far.
    editing: Option<(usize, String)>,
    /// A pasted id being checked against TMDB before it's saved: row, id, and the
    /// lookup (`None` if TMDB has no movie with that id).
    checking: Option<(usize, u64, Job<Option<MovieDetails>>)>,
    resync: Option<Resync>,
    /// Recent ratings being fetched from Letterboxd, and whether it's the quiet sync
    /// after the first ranking (no tab switch, no "up to date" notice).
    feed_job: Option<(Job<Vec<RatedMovie>>, bool)>,
    /// Sync from Letterboxd once the first ranking is in, so its lists show at once
    /// and a sync that changes ratings has a ranking to compare against.
    sync_after_ranking: bool,
}

impl MovieMatchApp {
    /// Loads saved settings and ratings. `import` is a ratings file to import right
    /// away, e.g. one opened with the app.
    pub fn new(cc: &eframe::CreationContext<'_>, import: Option<PathBuf>) -> Result<Self> {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("could not start background tasks")?;
        let store = Store::open()?;

        let mut notice = None;
        let settings = store.load_settings().unwrap_or_else(|err| {
            notice = Some(Notice::Error(format!("{err:#}")));
            Settings::default()
        });
        let not_interested = store.load_not_interested().unwrap_or_else(|err| {
            notice = Some(Notice::Error(format!("{err:#}")));
            BTreeSet::new()
        });
        let ratings = store.load_ratings().unwrap_or_else(|err| {
            notice = Some(Notice::Error(format!("{err:#}")));
            None
        });

        let mut app = Self {
            runtime,
            store,
            settings,
            ratings,
            tab: Tab::Upcoming,
            notice,
            ranking: None,
            ranking_job: None,
            ranking_stage: Arc::default(),
            watch: HashMap::new(),
            not_interested,
            upcoming_view: ListView::default(),
            recent_view: ListView::default(),
            ratings_view: RatingsView::default(),
            search_query: String::new(),
            search_results: None,
            search_job: None,
            explained: None,
            explain_job: None,
            key_input: String::new(),
            editing: None,
            checking: None,
            resync: None,
            feed_job: None,
            sync_after_ranking: false,
        };
        if let Some(path) = import {
            // Imports, then ranks (or asks for an API key first).
            app.import_file(&cc.egui_ctx, &path);
        } else if !app.has_tmdb() {
            app.tab = Tab::Settings;
        } else if app.ratings.is_some() {
            app.start_ranking(&cc.egui_ctx, false);
            app.sync_after_ranking = app.letterboxd_username().is_some();
        }
        Ok(app)
    }

    /// The saved key, or else `TMDB_API_KEY` from the environment or a `.env` file.
    fn api_key(&self) -> Option<String> {
        let saved = self.settings.api_key.trim();
        if !saved.is_empty() {
            return Some(saved.to_string());
        }
        std::env::var("TMDB_API_KEY")
            .ok()
            .filter(|key| !key.trim().is_empty())
    }

    /// The Movie Match server to use instead of TMDB: the saved one if it looks like a
    /// web address, or else `MOVIE_MATCH_SERVER` from the environment (which
    /// `cargo dev` sets).
    fn server_url(&self) -> Option<String> {
        let web = |url: &str| url.starts_with("http://") || url.starts_with("https://");
        let saved = self.settings.server_url.trim();
        if !saved.is_empty() {
            return web(saved).then(|| saved.to_string());
        }
        std::env::var("MOVIE_MATCH_SERVER")
            .ok()
            .map(|url| url.trim().to_string())
            .filter(|url| web(url))
    }

    /// Whether the app can look movies up: through a server, or with a key.
    fn has_tmdb(&self) -> bool {
        self.server_url().is_some() || self.api_key().is_some()
    }

    /// The country to show streaming services for: the one in Settings, or else this
    /// computer's.
    fn watch_region(&self) -> Region {
        Region::parse(&self.settings.upcoming_region)
            .or_else(system_region)
            .unwrap_or(Region::US)
    }

    fn options(&self) -> Options {
        Options {
            catalog: CatalogOptions {
                upcoming_pages: self.settings.upcoming_pages,
                upcoming_region: Region::parse(&self.settings.upcoming_region),
                recent_pages: self.settings.recent_pages,
                recent_months: self.settings.recent_months,
                reference_pages: self.settings.reference_pages,
                ..CatalogOptions::default()
            },
            ..Options::default()
        }
    }

    /// A TMDB fetcher for one task, or `None` (with a notice) when there's neither a
    /// server nor a key. A server, when set, wins over a key.
    fn fetcher(&mut self, refresh: bool) -> Option<Arc<Fetcher>> {
        let client = match (self.server_url(), self.api_key()) {
            (Some(url), _) => TmdbClient::via_server(&url),
            (None, Some(key)) => TmdbClient::new(key),
            (None, None) => {
                self.notice = Some(Notice::Error(
                    "Add a Movie Match server or a TMDB API key in Settings first.".into(),
                ));
                self.tab = Tab::Settings;
                return None;
            }
        };
        let cache = self.settings.use_cache.then(|| {
            let cache = DiskCache::new(self.store.cache_dir());
            if refresh {
                cache.refreshing()
            } else {
                cache
            }
        });
        Some(Arc::new(Fetcher::new(client, cache)))
    }

    fn start_ranking(&mut self, ctx: &egui::Context, refresh: bool) {
        let Some(movies) = self.ratings.as_ref().map(|r| r.movies.clone()) else {
            return;
        };
        let Some(fetcher) = self.fetcher(refresh) else {
            return;
        };
        // What failed may work by now, e.g. with the server updated.
        self.watch
            .retain(|_, watch| !matches!(watch, Watch::Failed(_)));
        let options = self.options();
        // A fresh cell per job: a replaced job keeps running until it finishes, and
        // must not write its stages over this one's.
        self.ranking_stage = Arc::default();
        let stage = Arc::clone(&self.ranking_stage);
        let repaint = ctx.clone();
        let report = move |now: Stage| {
            if let Ok(mut current) = stage.lock() {
                *current = Some(now);
            }
            repaint.request_repaint();
        };
        self.ranking_job = Some(Job::spawn(&self.runtime, ctx, async move {
            recommend::rank_upcoming_reporting(&fetcher, &movies, &options, report).await
        }));
    }

    fn start_search(&mut self, ctx: &egui::Context, query: String) {
        let query = query.trim().to_string();
        if query.is_empty() {
            return;
        }
        let Some(fetcher) = self.fetcher(false) else {
            return;
        };
        self.search_query = query.clone();
        self.search_job = Some(Job::spawn(&self.runtime, ctx, async move {
            recommend::search_movies(&fetcher, &query).await
        }));
    }

    fn start_explain(&mut self, ctx: &egui::Context, id: u64) {
        self.tab = Tab::Explain;
        let Some(movies) = self.ratings.as_ref().map(|r| r.movies.clone()) else {
            self.notice = Some(Notice::Error("Import your ratings first.".into()));
            return;
        };
        let Some(fetcher) = self.fetcher(false) else {
            return;
        };
        let options = self.options();
        self.explained = None;
        self.explain_job = Some(Job::spawn(&self.runtime, ctx, async move {
            recommend::explain_movie_id(&fetcher, &movies, &options, id).await
        }));
    }

    fn poll_jobs(&mut self, ctx: &egui::Context) {
        for watch in self.watch.values_mut() {
            let done = match watch {
                Watch::Loading(job) => job.poll(),
                _ => None,
            };
            if let Some(result) = done {
                *watch = result.map_or_else(Watch::Failed, Watch::Ready);
            }
        }
        if let Some(result) = self.feed_job.as_ref().and_then(|(job, _)| job.poll()) {
            let (_, quiet) = self.feed_job.take().unzip();
            self.finish_feed_sync(ctx, result, quiet.unwrap_or(false));
        }
        if let Some(result) = self.ranking_job.as_ref().and_then(Job::poll) {
            self.ranking_job = None;
            match result {
                Ok(ranking) => {
                    self.finish_ranking(ranking);
                    if std::mem::take(&mut self.sync_after_ranking) {
                        self.start_feed_sync(ctx, true);
                    }
                }
                Err(err) => self.notice = Some(Notice::Error(err)),
            }
        }
        if let Some(result) = self.search_job.as_ref().and_then(Job::poll) {
            self.search_job = None;
            match result {
                Ok(found) => self.search_results = Some(found),
                Err(err) => self.notice = Some(Notice::Error(err)),
            }
        }
        if let Some(result) = self.explain_job.as_ref().and_then(Job::poll) {
            self.explain_job = None;
            match result {
                Ok(Some(found)) => self.explained = Some(found),
                Ok(None) => {
                    self.notice = Some(Notice::Info("TMDB no longer has that movie.".into()));
                }
                Err(err) => self.notice = Some(Notice::Error(err)),
            }
        }
        let checked = self
            .checking
            .as_ref()
            .and_then(|(row, id, job)| Some((*row, *id, job.poll()?)));
        if let Some((row, id, result)) = checked {
            self.checking = None;
            match result {
                Ok(Some(movie)) => {
                    self.notice = Some(Notice::Info(format!(
                        "Matched to {} ({}).",
                        movie.title,
                        year(&movie.release_date)
                    )));
                    self.save_tmdb_id(ctx, row, Some(id));
                }
                Ok(None) => {
                    self.notice = Some(Notice::Error(format!(
                        "TMDB has no movie with id {id}. Paste the link from the movie's \
                         themoviedb.org page (it contains /movie/)."
                    )));
                }
                Err(err) => self.notice = Some(Notice::Error(err)),
            }
        }
    }

    /// Keeps the ranking and saves the TMDB ids it found, so the next run skips the
    /// title searches. A saved id TMDB no longer has comes back as `None` and is
    /// dropped, so that rating is looked up by title next time.
    fn finish_ranking(&mut self, ranking: Ranking) {
        if let Some(ratings) = &mut self.ratings {
            if apply_resolved_ids(&mut ratings.movies, &ranking.resolved.ids) {
                if let Err(err) = self.store.save_ratings(ratings) {
                    self.notice = Some(Notice::Error(format!("{err:#}")));
                }
            }
        }
        let unmatched = ranking.resolved.unmatched.len();
        if unmatched > 0 {
            self.notice = Some(Notice::Info(format!(
                "{unmatched} of your ratings couldn't be found on TMDB. You can fix them under My ratings."
            )));
        }
        if let Some(resync) = &mut self.resync {
            if let Some(previous) = resync.previous.take() {
                // As the lists are shown: without the films marked not interested.
                let shown = |list: &[Ranked]| -> Vec<Ranked> {
                    list.iter()
                        .filter(|r| !self.not_interested.contains(&r.movie.id))
                        .cloned()
                        .collect()
                };
                let moved = |before: &[Ranked], after: &[Ranked]| {
                    resync::ranking_changes(&shown(before), &shown(after))
                };
                resync.upcoming = Some(moved(&previous.ranked, &ranking.ranked));
                resync.recent = Some(moved(&previous.recent, &ranking.recent));
            }
        }
        self.ranking = Some(ranking);
    }

    /// Shows a film's trailer and services, fetching them first, or hides them.
    /// Showing them again after a failure retries.
    fn toggle_watch(&mut self, ctx: &egui::Context, id: u64) {
        if self.watch.remove(&id).is_some() {
            return;
        }
        let Some(fetcher) = self.fetcher(false) else {
            return;
        };
        let job = Job::spawn(
            &self.runtime,
            ctx,
            async move { fetcher.watch_info(id).await },
        );
        self.watch.insert(id, Watch::Loading(job));
    }

    /// Marks a film not interested, so Upcoming and Recent leave it out, or with
    /// `interested` brings it back. Its score and the user's taste are unaffected.
    fn set_interest(&mut self, id: u64, title: &str, interested: bool) {
        let mut films = self.not_interested.clone();
        if interested {
            films.remove(&id);
        } else {
            films.insert(id);
        }
        if let Err(err) = self.store.save_not_interested(&films) {
            self.notice = Some(Notice::Error(format!("{err:#}")));
            return;
        }
        self.not_interested = films;
        self.notice = Some(Notice::Info(if interested {
            format!("\"{title}\" is back in your lists.")
        } else {
            format!(
                "Hid \"{title}\". Tick \"Show not interested\" above the list to bring it back."
            )
        }));
    }

    fn import_file(&mut self, ctx: &egui::Context, path: &Path) {
        let movies = match read_ratings_file(path) {
            Ok(movies) if !movies.is_empty() => movies,
            Ok(_) => {
                self.notice = Some(Notice::Error(
                    "No rated movies found in that file. Use ratings.csv from your Letterboxd export."
                        .into(),
                ));
                return;
            }
            Err(err) => {
                self.notice = Some(Notice::Error(format!("{err:#}")));
                return;
            }
        };
        // A re-sync keeps the TMDB ids already found for the same movies, and notes
        // what changed.
        let (movies, changes) = match &self.ratings {
            Some(old) => {
                let (movies, changes) = resync::merge(&old.movies, movies);
                (movies, Some(changes))
            }
            None => (movies, None),
        };
        let source = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.apply_ratings(ctx, movies, changes, source, true, false);
    }

    /// Starts fetching the recent ratings of the Letterboxd username in Settings.
    /// `quiet` for the automatic sync: see [`Self::finish_feed_sync`].
    fn start_feed_sync(&mut self, ctx: &egui::Context, quiet: bool) {
        let Some(username) = self.letterboxd_username() else {
            self.notice = Some(Notice::Error(
                "Add your Letterboxd username under Settings first.".into(),
            ));
            return;
        };
        let job = Job::spawn(&self.runtime, ctx, async move {
            LetterboxdClient::default().recent_ratings(&username).await
        });
        self.feed_job = Some((job, quiet));
    }

    /// Applies a Letterboxd sync: new ratings are added and changed ones updated;
    /// nothing is removed, since the feed holds only the latest entries. A `quiet`
    /// sync says nothing when nothing changed and doesn't switch tabs.
    fn finish_feed_sync(
        &mut self,
        ctx: &egui::Context,
        result: std::result::Result<Vec<RatedMovie>, String>,
        quiet: bool,
    ) {
        let recent = match result {
            Ok(recent) => recent,
            Err(err) => {
                self.notice = Some(Notice::Error(format!("Letterboxd sync failed: {err}")));
                return;
            }
        };
        let username = self.letterboxd_username().unwrap_or_default();
        match &self.ratings {
            Some(old) => {
                let (movies, changes) = resync::update(&old.movies, recent);
                if changes.is_empty() {
                    if movies != old.movies {
                        // Only TMDB ids the feed filled in: worth keeping, nothing to show.
                        self.save_filled_ids(ctx, movies);
                    } else if !quiet {
                        self.notice = Some(Notice::Info(
                            "Already up to date: no new ratings on Letterboxd.".into(),
                        ));
                    }
                    return;
                }
                let source = old.source.clone();
                // The feed only re-rates rows in place and adds new ones at the end.
                self.apply_ratings(ctx, movies, Some(changes), source, !quiet, true);
            }
            None if recent.is_empty() => {
                self.notice = Some(Notice::Info(format!(
                    "No rated films in {username}'s recent Letterboxd activity. Import \
                     ratings.csv from your Letterboxd export for your full history."
                )));
            }
            None => {
                let source = format!("Letterboxd ({username}, recent ratings only)");
                self.apply_ratings(ctx, recent, None, source, !quiet, false);
            }
        }
    }

    /// Saves ratings that only gained TMDB ids from the Letterboxd feed, then ranks
    /// again so the newly matched films count. Rows stay in place, so open edits stay.
    fn save_filled_ids(&mut self, ctx: &egui::Context, movies: Vec<RatedMovie>) {
        let Some(ratings) = &mut self.ratings else {
            return;
        };
        ratings.movies = movies;
        if let Err(err) = self.store.save_ratings(ratings) {
            self.notice = Some(Notice::Error(format!("{err:#}")));
            return;
        }
        // A running ranking would write back the ids it resolved without them.
        self.ranking_job = None;
        self.start_ranking(ctx, false);
    }

    /// Saves `movies` as the ratings and ranks them again. `changes` is what a
    /// re-sync changed (`None` for a first import), shown on My ratings. With
    /// `switch_tab`, the app goes there (or to Upcoming after a first import);
    /// without, it's the quiet sync and adds to the notice already showing.
    /// `rows_kept` says every saved rating keeps its row (a Letterboxd feed sync), so
    /// a TMDB id being fixed and an open explanation stay.
    fn apply_ratings(
        &mut self,
        ctx: &egui::Context,
        movies: Vec<RatedMovie>,
        changes: Option<Vec<RatingChange>>,
        source: String,
        switch_tab: bool,
        rows_kept: bool,
    ) {
        if changes.as_ref().is_some_and(Vec::is_empty) {
            // Keep the saved list as it is: the export may list the same ratings in
            // another order, and a running ranking maps its ids onto rows by position.
            self.notice = Some(Notice::Info(
                "Already up to date: no ratings changed since the last import.".into(),
            ));
            return;
        }
        let before = self
            .ratings
            .as_ref()
            .map(|r| r.movies.clone())
            .unwrap_or_default();
        let saved = SavedRatings { source, movies };
        if let Err(err) = self.store.save_ratings(&saved) {
            self.notice = Some(Notice::Error(format!("{err:#}")));
            return;
        }
        let movies = saved.movies.clone();
        self.ratings = Some(saved);
        match changes {
            Some(changes) => {
                // Compare against the last finished ranking, or else the one an
                // earlier re-sync is still waiting to compare against: then list the
                // changes since that one's ratings too.
                let (previous, baseline, changes) = match self.ranking.take() {
                    Some(ranking) => (Some(ranking), before, changes),
                    None => match self.resync.take() {
                        Some(Resync {
                            previous: Some(previous),
                            baseline,
                            ..
                        }) => {
                            let (_, since) = resync::merge(&baseline, movies);
                            (Some(previous), baseline, since)
                        }
                        _ => (None, before, changes),
                    },
                };
                let synced = format!(
                    "Re-synced: {}. Re-ranking to see what moved.",
                    change_summary(&changes)
                );
                self.notice = Some(Notice::Info(match (switch_tab, self.notice.take()) {
                    (false, Some(Notice::Info(shown))) => {
                        format!("{shown} {synced} See My ratings for what changed.")
                    }
                    (false, _) => format!("{synced} See My ratings for what changed."),
                    (true, _) => synced,
                }));
                self.resync = Some(Resync {
                    ratings: changes,
                    previous,
                    baseline,
                    upcoming: None,
                    recent: None,
                });
            }
            None => {
                self.notice = Some(Notice::Info(format!(
                    "Imported {} ratings from {}.",
                    self.ratings.as_ref().map_or(0, |r| r.movies.len()),
                    self.ratings.as_ref().map_or("", |r| r.source.as_str())
                )));
                self.resync = None;
            }
        }
        // Jobs started from the old list refer to its rows by position, so their
        // results would land on the wrong movies. Drop them even if no new ranking
        // can start (e.g. no API key).
        self.ranking_job = None;
        self.ranking = None;
        if !rows_kept {
            self.checking = None;
            self.explained = None;
            self.editing = None;
        }
        if switch_tab {
            self.tab = if self.resync.is_some() {
                Tab::Ratings
            } else {
                Tab::Upcoming
            };
        }
        self.start_ranking(ctx, false);
    }

    /// Looks a pasted id up on TMDB first, so a wrong or deleted id is never saved.
    fn check_tmdb_id(&mut self, ctx: &egui::Context, row: usize, id: u64) {
        let Some(fetcher) = self.fetcher(false) else {
            return;
        };
        let job = Job::spawn(&self.runtime, ctx, async move {
            let mut found = fetcher.details_if_found(&[id]).await?;
            Ok(found.pop().flatten())
        });
        self.checking = Some((row, id, job));
    }

    /// Saves (or with `None`, clears) one rating's TMDB id, then ranks again.
    fn save_tmdb_id(&mut self, ctx: &egui::Context, row: usize, id: Option<u64>) {
        let Some(ratings) = &mut self.ratings else {
            return;
        };
        let Some(movie) = ratings.movies.get_mut(row) else {
            return;
        };
        movie.tmdb_id = id;
        if let Err(err) = self.store.save_ratings(ratings) {
            self.notice = Some(Notice::Error(format!("{err:#}")));
            return;
        }
        self.editing = None;
        // A running ranking used the old ids; drop it even if no new one can start.
        self.ranking_job = None;
        self.start_ranking(ctx, false);
    }

    fn run(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Rank { refresh } => self.start_ranking(ctx, refresh),
            Action::Search(query) => self.start_search(ctx, query),
            Action::Explain(id) => self.start_explain(ctx, id),
            Action::ToggleWatch(id) => self.toggle_watch(ctx, id),
            Action::SetInterest {
                id,
                title,
                interested,
            } => self.set_interest(id, &title, interested),
            Action::Import => {
                let picked = rfd::FileDialog::new()
                    .set_title("Choose your Letterboxd ratings.csv")
                    .add_filter("Letterboxd ratings", &["csv"])
                    .add_filter("movie-match ratings", &["toml"])
                    .pick_file();
                if let Some(path) = picked {
                    self.import_file(ctx, &path);
                }
            }
            Action::CheckTmdbId(row, id) => self.check_tmdb_id(ctx, row, id),
            Action::ClearTmdbId(row) => self.save_tmdb_id(ctx, row, None),
            Action::OpenTab(tab) => self.tab = tab,
            Action::DismissResync => self.resync = None,
            Action::SyncLetterboxd => self.start_feed_sync(ctx, false),
        }
    }

    fn save_settings(&mut self) {
        if let Err(err) = self.store.save_settings(&self.settings) {
            self.notice = Some(Notice::Error(format!("{err:#}")));
        }
    }

    /// The Letterboxd username from Settings, if one valid one is set.
    fn letterboxd_username(&self) -> Option<String> {
        letterboxd::parse_username(&self.settings.letterboxd_username)
    }

    fn busy_text(&self) -> Option<String> {
        if self.ranking_job.is_some() {
            Some(self.stage_text())
        } else if self.explain_job.is_some() {
            Some("Working out a score…".into())
        } else if self.search_job.is_some() {
            Some("Searching TMDB…".into())
        } else if self.feed_job.is_some() {
            Some("Syncing your Letterboxd ratings…".into())
        } else if self.checking.is_some() {
            Some("Checking that TMDB id…".into())
        } else {
            None
        }
    }

    /// What the ranking job is doing right now.
    fn stage_text(&self) -> String {
        let stage = self.ranking_stage.lock().ok().and_then(|s| *s);
        match stage {
            None | Some(Stage::Catalog) => "Listing upcoming and recent movies…".into(),
            Some(Stage::Ratings) => "Matching your ratings to TMDB…".into(),
            Some(Stage::TrackRecords { people }) => format!(
                "Looking up {} cast and crew's earlier films…",
                thousands(u32::try_from(people).unwrap_or(u32::MAX))
            ),
            Some(Stage::Scoring) => "Scoring…".into(),
        }
    }

    // ---- Screens ---------------------------------------------------------------

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Movie Match").strong());
            ui.add_space(18.0);
            for (tab, label) in [
                (Tab::Upcoming, "Upcoming"),
                (Tab::Recent, "Recent"),
                (Tab::Explain, "Search any movie"),
                (Tab::Ratings, "My ratings"),
                (Tab::Settings, "Settings"),
            ] {
                ui.selectable_value(&mut self.tab, tab, RichText::new(label).size(15.0));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(text) = self.busy_text() {
                    ui.label(text);
                    ui.spinner();
                }
            });
        });
        ui.add_space(6.0);
    }

    fn notice_banner(&mut self, ui: &mut egui::Ui) {
        let Some(notice) = &self.notice else {
            return;
        };
        let (text, fill) = match notice {
            Notice::Info(text) => (text.as_str(), Color32::from_rgb(28, 64, 96)),
            Notice::Error(text) => (text.as_str(), Color32::from_rgb(110, 36, 36)),
        };
        let mut dismissed = false;
        egui::Frame::new()
            .fill(fill)
            .corner_radius(6.0)
            .inner_margin(10.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(text).color(Color32::WHITE));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Dismiss").clicked() {
                            dismissed = true;
                        }
                    });
                });
            });
        if dismissed {
            self.notice = None;
        }
        ui.add_space(8.0);
    }

    /// What a screen needs before it can show anything: a key, then ratings.
    fn missing_setup(&self) -> Option<Action> {
        if !self.has_tmdb() {
            Some(Action::OpenTab(Tab::Settings))
        } else if self.ratings.is_none() {
            Some(Action::Import)
        } else {
            None
        }
    }

    fn setup_prompt(&self, ui: &mut egui::Ui, needed: &Action) -> Option<Action> {
        let mut action = None;
        ui.vertical_centered(|ui| {
            ui.add_space(60.0);
            match needed {
                Action::OpenTab(_) => {
                    ui.heading("Add your TMDB API key");
                    ui.add_space(6.0);
                    ui.label("Movie Match looks movies up on TMDB, which needs a free API key.");
                    ui.add_space(12.0);
                    if ui
                        .button(RichText::new("Open Settings").size(16.0))
                        .clicked()
                    {
                        action = Some(Action::OpenTab(Tab::Settings));
                    }
                }
                _ => {
                    ui.heading("Import your Letterboxd ratings");
                    ui.add_space(6.0);
                    ui.label("On Letterboxd, go to Settings → Import & Export → Export your data.");
                    ui.label("Unzip the download and choose ratings.csv.");
                    ui.hyperlink_to("Open Letterboxd's export page", LETTERBOXD_EXPORT_URL);
                    ui.add_space(14.0);
                    if ui
                        .button(RichText::new("Choose ratings.csv…").size(16.0))
                        .clicked()
                    {
                        action = Some(Action::Import);
                    }
                    ui.add_space(6.0);
                    ui.label(RichText::new("…or drag the file onto this window.").weak());
                }
            }
        });
        action
    }

    /// The Upcoming (today or later) or, with `recent`, the Recent releases list.
    fn list_tab(&mut self, ui: &mut egui::Ui, recent: bool) -> Option<Action> {
        if let Some(needed) = self.missing_setup() {
            return self.setup_prompt(ui, &needed);
        }
        let mut action = None;
        let idle = self.ranking_job.is_none();
        let months = self.settings.recent_months;
        let kind = if recent { "recent" } else { "upcoming" };
        let region = self.watch_region();

        ui.heading(if recent {
            format!("Recent releases (the last {months} months), ranked for you")
        } else {
            "Upcoming releases, ranked for you".to_string()
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(idle, egui::Button::new("Reload"))
                .on_hover_text("Rank again, reusing downloaded data")
                .clicked()
            {
                action = Some(Action::Rank { refresh: false });
            }
            if ui
                .add_enabled(idle, egui::Button::new("Re-download"))
                .on_hover_text("Fetch fresh movie lists and details from TMDB")
                .clicked()
            {
                action = Some(Action::Rank { refresh: true });
            }
        });
        ui.add_space(6.0);

        let Some(ranking) = &self.ranking else {
            if idle {
                ui.label("Nothing ranked yet.");
                if ui.button("Rank now").clicked() {
                    action = Some(Action::Rank { refresh: false });
                }
            } else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!(
                        "{} The first run can take a minute or two; later runs are quick.",
                        self.stage_text()
                    ));
                });
            }
            return action;
        };

        let list = if recent {
            &ranking.recent
        } else {
            &ranking.ranked
        };
        let rated = &ranking.resolved.rated;
        let liked = rated.iter().filter(|r| r.rating >= LIKED_FROM).count();
        let disliked = rated.iter().filter(|r| r.rating <= DISLIKED_UP_TO).count();
        let which = if recent {
            "released before today"
        } else {
            "out today or later"
        };
        ui.label(
            RichText::new(format!(
                "Based on {} rated movies ({liked} liked, {disliked} disliked) · {} {kind} releases, \
                 {which}. Scores are your predicted rating × 10.",
                rated.len(),
                list.len()
            ))
            .weak(),
        );
        ui.add_space(4.0);

        let view = if recent {
            &mut self.recent_view
        } else {
            &mut self.upcoming_view
        };
        let hidden = list
            .iter()
            .filter(|r| self.not_interested.contains(&r.movie.id))
            .count();
        list_filters(ui, view, list, hidden);
        ui.add_space(6.0);

        let shown = filter::filter_list(
            list,
            &self.not_interested,
            &view.filter,
            view.sort,
            view.show.limit(),
        );
        let hiding = !view.filter.not_interested;
        egui::ScrollArea::vertical()
            .id_salt(kind)
            .auto_shrink(false)
            .show(ui, |ui| {
                for (place, ranked) in &shown {
                    let watch = self.watch.get(&ranked.movie.id);
                    match movie_card(ui, *place, ranked, hiding, watch, region) {
                        Some(CardClick::Watch) => {
                            action = Some(Action::ToggleWatch(ranked.movie.id));
                        }
                        Some(CardClick::Explain) => {
                            action = Some(Action::Explain(ranked.movie.id));
                        }
                        Some(CardClick::Interest) => {
                            action = Some(Action::SetInterest {
                                id: ranked.movie.id,
                                title: ranked.movie.title.clone(),
                                interested: !hiding,
                            });
                        }
                        None => {}
                    }
                }
                if shown.is_empty() {
                    if list.is_empty() {
                        ui.label(format!("No {kind} releases found."));
                    } else {
                        ui.label(format!("No {kind} movies match these filters."));
                    }
                }
            });
        action
    }

    fn explain_tab(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        if let Some(needed) = self.missing_setup() {
            return self.setup_prompt(ui, &needed);
        }
        let mut action = None;
        ui.heading("Search any movie");
        ui.label("Search TMDB for any movie, then pick one to see how it would score for you.");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.search_query)
                    .hint_text("e.g. Dune")
                    .desired_width(320.0),
            );
            let entered = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let searching = self.search_job.is_some();
            let clicked = ui
                .add_enabled(!searching, egui::Button::new("Search"))
                .clicked();
            if (entered || clicked) && !searching {
                action = Some(Action::Search(self.search_query.clone()));
            }
        });
        ui.add_space(8.0);

        let explained_id = self.explained.as_ref().map(|e| e.movie.id);
        let explaining = self.explain_job.is_some();
        let region = self.watch_region();
        // Your ratings by TMDB id, to mark the results you've seen.
        let yours: HashMap<u64, f32> = self
            .ratings
            .iter()
            .flat_map(|r| &r.movies)
            .filter_map(|m| Some((m.tmdb_id?, m.rating())))
            .collect();
        ui.horizontal_top(|ui| {
            if let Some(results) = &self.search_results {
                ui.vertical(|ui| {
                    ui.set_width(280.0);
                    egui::ScrollArea::vertical()
                        .id_salt("search_results")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if results.is_empty() {
                                ui.label("No TMDB movies match that search.");
                            }
                            for movie in results {
                                let mut text =
                                    format!("{} ({})", movie.title, year(&movie.release_date));
                                if let Some(rating) = yours.get(&movie.id) {
                                    text.push_str(&format!(
                                        " · you rated {}",
                                        rating_text(*rating)
                                    ));
                                }
                                let picked = explained_id == Some(movie.id);
                                let clicked = ui
                                    .add_enabled(
                                        !explaining,
                                        egui::Button::selectable(picked, text).wrap(),
                                    )
                                    .clicked();
                                if clicked {
                                    action = Some(Action::Explain(movie.id));
                                }
                            }
                        });
                });
                ui.separator();
            }
            ui.vertical(|ui| {
                if explaining {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Working it out…");
                    });
                }
                if let Some(explained) = &self.explained {
                    egui::ScrollArea::vertical()
                        .id_salt("explanation")
                        .auto_shrink(false)
                        .show(ui, |ui| {
                            let id = explained.movie.id;
                            if explanation_view(ui, explained, self.watch.get(&id), region) {
                                action = Some(Action::ToggleWatch(id));
                            }
                        });
                }
            });
        });
        action
    }

    fn ratings_tab(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let Some(ratings) = &self.ratings else {
            return self.setup_prompt(ui, &Action::Import);
        };
        let mut action = None;
        let movies = &ratings.movies;
        let liked = movies.iter().filter(|m| m.rating() >= LIKED_FROM).count();
        let disliked = movies
            .iter()
            .filter(|m| m.rating() <= DISLIKED_UP_TO)
            .count();
        let neutral = movies.len() - liked - disliked;

        ui.heading("My ratings");
        ui.label(format!(
            "{} ratings from {}: {liked} liked ({}+), {neutral} in between, {disliked} disliked \
             ({} or less).",
            movies.len(),
            ratings.source,
            rating_text(LIKED_FROM),
            rating_text(DISLIKED_UP_TO)
        ));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui
                .button("Re-sync from Letterboxd…")
                .on_hover_text(
                    "Choose a newer ratings.csv: shows what changed and how your lists moved",
                )
                .clicked()
            {
                action = Some(Action::Import);
            }
            if self.letterboxd_username().is_some()
                && ui
                    .add_enabled(
                        self.feed_job.is_none(),
                        egui::Button::new("Sync recent ratings"),
                    )
                    .on_hover_text("Adds or updates your latest Letterboxd ratings (your most recent diary entries)")
                    .clicked()
            {
                action = Some(Action::SyncLetterboxd);
            }
            if ui
                .add_enabled(self.ranking_job.is_none(), egui::Button::new("Match again"))
                .clicked()
            {
                action = Some(Action::Rank { refresh: false });
            }
            ui.hyperlink_to("Letterboxd export page", LETTERBOXD_EXPORT_URL);
        });
        ui.label(
            RichText::new(
                "Wrong or missing match? Click Fix and paste the link from the movie's \
                 themoviedb.org page, or Clear to look it up by title again.",
            )
            .weak(),
        );
        ui.add_space(6.0);
        if let Some(resync) = &self.resync {
            if resync_view(ui, resync, &self.not_interested, self.ranking_job.is_some()) {
                action = Some(Action::DismissResync);
            }
        }

        // TMDB titles for matched ids, once a ranking has run.
        let matched: HashMap<u64, &MovieDetails> = self
            .ranking
            .iter()
            .flat_map(|r| &r.resolved.rated)
            .map(|r| (r.movie.id, &r.movie))
            .collect();
        let ranked_once = self.ranking.is_some();
        let checking = self.checking.is_some();
        let editing = &mut self.editing;

        let view = &mut self.ratings_view;
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut view.title)
                    .hint_text("Filter by title")
                    .desired_width(220.0),
            );
            choice(ui, "rating_group", &mut view.group, &rating_groups());
            ui.label("Sort by");
            choice(ui, "rating_sort", &mut view.sort, &RATING_SORTS);
        });
        // A row being edited stays, or the edit would be left open out of sight.
        let edited = editing.as_ref().map(|(row, _)| *row);
        let rows =
            filter::filter_ratings(movies, &view.title, view.group, view.sort, edited, |id| {
                matched.get(&id).map(|m| m.release_date.as_str())
            });
        if rows.len() < movies.len() {
            ui.label(RichText::new(format!("{} of {} shown", rows.len(), movies.len())).weak());
        }
        ui.add_space(6.0);

        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                egui::Grid::new("ratings_grid")
                    .num_columns(4)
                    .striped(true)
                    .spacing([16.0, 6.0])
                    .show(ui, |ui| {
                        ui.label(RichText::new("Title").strong());
                        ui.label(RichText::new("Your rating").strong());
                        ui.label(RichText::new("Matched on TMDB").strong());
                        ui.label("");
                        ui.end_row();

                        for row in rows {
                            let movie = &movies[row];
                            ui.label(rated_title(movie));
                            ui.label(format!("{}/10", rating_text(movie.rating())));
                            match movie.tmdb_id {
                                Some(id) => {
                                    let text = matched
                                        .get(&id)
                                        .map(|m| format!("{} ({})", m.title, year(&m.release_date)))
                                        .unwrap_or_else(|| format!("TMDB #{id}"));
                                    ui.hyperlink_to(
                                        text,
                                        format!("https://www.themoviedb.org/movie/{id}"),
                                    );
                                }
                                None if ranked_once => {
                                    ui.label(
                                        RichText::new("Not found")
                                            .color(Color32::from_rgb(230, 120, 100)),
                                    );
                                }
                                None => {
                                    ui.label(RichText::new("Not matched yet").weak());
                                }
                            }
                            match editing {
                                Some((editing_row, text)) if *editing_row == row => {
                                    let mut cancel = false;
                                    ui.vertical(|ui| {
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::TextEdit::singleline(text)
                                                    .hint_text("themoviedb.org/movie/… link or id")
                                                    .desired_width(220.0),
                                            );
                                            let parsed = parse_tmdb_id(text);
                                            if ui
                                                .add_enabled(
                                                    parsed.is_some() && !checking,
                                                    egui::Button::new("Save"),
                                                )
                                                .on_hover_text("Checks the id on TMDB, then saves it")
                                                .clicked()
                                            {
                                                if let Some(id) = parsed {
                                                    action = Some(Action::CheckTmdbId(row, id));
                                                }
                                            }
                                            if movie.tmdb_id.is_some()
                                                && ui
                                                    .add_enabled(!checking, egui::Button::new("Clear"))
                                                    .on_hover_text(
                                                        "Forget this match and look the movie up by title again",
                                                    )
                                                    .clicked()
                                            {
                                                action = Some(Action::ClearTmdbId(row));
                                            }
                                            if ui.button("Cancel").clicked() {
                                                cancel = true;
                                            }
                                        });
                                        if !text.trim().is_empty() && parse_tmdb_id(text).is_none() {
                                            ui.label(
                                                RichText::new(
                                                    "Paste a themoviedb.org/movie/… link or just the number.",
                                                )
                                                .small()
                                                .color(Color32::from_rgb(230, 120, 100)),
                                            );
                                        }
                                    });
                                    if cancel {
                                        *editing = None;
                                    }
                                }
                                _ => {
                                    if ui.small_button("Fix").clicked() {
                                        *editing = Some((row, String::new()));
                                    }
                                }
                            }
                            ui.end_row();
                        }
                    });
            });
        action
    }

    fn settings_tab(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        let mut settings_changed = false;
        ui.heading("Settings");
        ui.add_space(6.0);

        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                section(ui, "Movie Match server", |ui| {
                    ui.label(
                        "Optional. With a server, Movie Match needs no TMDB API key: the \
                         server looks movies up with its own.",
                    );
                    let typed = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.settings.server_url)
                                .hint_text("http://127.0.0.1:8765")
                                .desired_width(320.0),
                        )
                        .changed();
                    if typed {
                        // Those came from, or failed on, the old server.
                        self.watch.clear();
                        settings_changed = true;
                    }
                    let typed = !self.settings.server_url.trim().is_empty();
                    if typed && self.server_url().is_none() {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            "Start the address with http:// or https://. Until then, the API \
                             key below is used.",
                        );
                    } else if typed {
                        ui.label(RichText::new("Using this server instead of an API key.").weak());
                    } else if let Some(url) = self.server_url() {
                        ui.label(
                            RichText::new(format!(
                                "Using {url} from MOVIE_MATCH_SERVER instead of an API key."
                            ))
                            .weak(),
                        );
                    }
                });

                section(ui, "Letterboxd", |ui| {
                    ui.label(
                        "Your username: on every start, and with Sync on My ratings, your \
                         latest Letterboxd ratings are added. It reads your public profile \
                         feed (only your most recent diary entries), so no password is needed. \
                         Import ratings.csv once for your full history.",
                    );
                    ui.horizontal(|ui| {
                        settings_changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut self.settings.letterboxd_username)
                                    .hint_text("username or letterboxd.com/username")
                                    .desired_width(320.0),
                            )
                            .changed();
                        if ui
                            .add_enabled(
                                self.letterboxd_username().is_some() && self.feed_job.is_none(),
                                egui::Button::new("Sync now"),
                            )
                            .clicked()
                        {
                            action = Some(Action::SyncLetterboxd);
                        }
                    });
                    let typed = !self.settings.letterboxd_username.trim().is_empty();
                    if typed && self.letterboxd_username().is_none() {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            "Use your Letterboxd username (letters, numbers and _) or your \
                             profile link.",
                        );
                    }
                });

                section(ui, "TMDB API key", |ui| {
                    let saved = !self.settings.api_key.trim().is_empty();
                    let status = if saved {
                        "A key is saved on this computer."
                    } else if self.api_key().is_some() {
                        "Using TMDB_API_KEY from the environment."
                    } else {
                        "No key yet. Movie Match needs a free TMDB API key to look up movies."
                    };
                    ui.label(status);
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.key_input)
                                .password(true)
                                .hint_text("Paste your API key")
                                .desired_width(320.0),
                        );
                        let has_input = !self.key_input.trim().is_empty();
                        if ui
                            .add_enabled(has_input, egui::Button::new("Save key"))
                            .clicked()
                        {
                            self.settings.api_key = self.key_input.trim().to_string();
                            self.key_input.clear();
                            self.watch.clear();
                            settings_changed = true;
                            self.notice = Some(Notice::Info("API key saved.".into()));
                            if self.ratings.is_some() && self.ranking.is_none() {
                                action = Some(Action::Rank { refresh: false });
                            }
                        }
                        if saved && ui.button("Remove saved key").clicked() {
                            self.settings.api_key.clear();
                            self.watch.clear();
                            settings_changed = true;
                        }
                    });
                    ui.hyperlink_to("Get a free key from TMDB", API_KEY_URL);
                    ui.label(
                        RichText::new(
                            "Use the \"API Key\", not the \"Read Access Token\". For the \
                             application URL, your GitHub repository link or http://localhost is fine.",
                        )
                        .weak(),
                    );
                });

                section(ui, "Ranking", |ui| {
                    ui.horizontal(|ui| {
                        settings_changed |= ui
                            .add(egui::DragValue::new(&mut self.settings.upcoming_pages).range(1..=10))
                            .changed();
                        ui.label("pages of upcoming releases to rate (20 movies each)");
                    });
                    ui.horizontal(|ui| {
                        settings_changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut self.settings.upcoming_region)
                                    .char_limit(2)
                                    .desired_width(28.0),
                            )
                            .changed();
                        ui.label("country: Upcoming shows only films in cinemas there (blank for all)");
                    });
                    let region = self.settings.upcoming_region.trim();
                    if !region.is_empty() && Region::parse(region).is_none() {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            "Use a two-letter country code such as US or GB. Until then, \
                             Upcoming shows films from every country.",
                        );
                    }
                    ui.horizontal(|ui| {
                        settings_changed |= ui
                            .add(egui::DragValue::new(&mut self.settings.recent_pages).range(0..=10))
                            .changed();
                        ui.label("pages of recent releases to rate per 3 months");
                    });
                    ui.horizontal(|ui| {
                        settings_changed |= ui
                            .add(
                                egui::DragValue::new(&mut self.settings.recent_months)
                                    .range(1..=24)
                                    .suffix(" months"),
                            )
                            .changed();
                        ui.label("how far back Recent reaches");
                    });
                    ui.horizontal(|ui| {
                        settings_changed |= ui
                            .add(
                                egui::DragValue::new(&mut self.settings.reference_pages)
                                    .range(0..=20),
                            )
                            .changed();
                        ui.label("pages of popular movies used to judge how rare each feature is");
                    });
                    settings_changed |= ui
                        .checkbox(
                            &mut self.settings.use_cache,
                            "Reuse downloaded TMDB data (lists for a day, details for 3 days)",
                        )
                        .changed();
                    ui.label(RichText::new("Changes apply the next time you reload.").weak());
                });

                section(ui, "Storage", |ui| {
                    ui.label("Your ratings, settings and downloaded movie data are kept in:");
                    ui.label(RichText::new(self.store.dir().display().to_string()).monospace());
                    if ui.button("Clear downloaded data").clicked() {
                        self.notice = Some(match self.store.clear_cache() {
                            Ok(()) => Notice::Info("Downloaded data cleared.".into()),
                            Err(err) => Notice::Error(format!("{err:#}")),
                        });
                    }
                });

                section(ui, "About", |ui| {
                    ui.label(format!(
                        "Movie Match {} · movie data from TMDB. This product uses the TMDB API \
                         but is not endorsed or certified by TMDB.",
                        env!("CARGO_PKG_VERSION")
                    ));
                });
            });

        if settings_changed {
            self.save_settings();
        }
        action
    }
}

impl eframe::App for MovieMatchApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_jobs(&ctx);

        let dropped = ui.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        if let Some(path) = dropped {
            self.import_file(&ctx, &path);
        }

        egui::Panel::top("top_bar").show(ui, |ui| self.top_bar(ui));
        let action = egui::CentralPanel::default_margins()
            .show(ui, |ui| {
                self.notice_banner(ui);
                match self.tab {
                    Tab::Upcoming => self.list_tab(ui, false),
                    Tab::Recent => self.list_tab(ui, true),
                    Tab::Explain => self.explain_tab(ui),
                    Tab::Ratings => self.ratings_tab(ui),
                    Tab::Settings => self.settings_tab(ui),
                }
            })
            .inner;
        if let Some(action) = action {
            self.run(&ctx, action);
        }
    }
}

// ---- Widgets -------------------------------------------------------------------

fn section(ui: &mut egui::Ui, title: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style())
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong().size(16.0));
            ui.add_space(4.0);
            add_contents(ui);
        });
    ui.add_space(10.0);
}

/// A dropdown picking one of `options`, each a value and its label.
fn choice<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut T,
    options: &[(T, impl AsRef<str>)],
) {
    let label = options
        .iter()
        .find(|(option, _)| option == value)
        .map_or("", |(_, label)| label.as_ref());
    egui::ComboBox::new(id, "")
        .selected_text(label)
        .show_ui(ui, |ui| {
            for (option, label) in options {
                ui.selectable_value(value, *option, label.as_ref());
            }
        });
}

/// The filter and sort controls above Upcoming or Recent, offering the genres and
/// months that `list` has. `hidden` is how many of its films are marked not interested.
fn list_filters(ui: &mut egui::Ui, view: &mut ListView, list: &[Ranked], hidden: usize) {
    ui.horizontal_wrapped(|ui| {
        let filter = &mut view.filter;
        ui.add(
            egui::TextEdit::singleline(&mut filter.title)
                .hint_text("Filter by title")
                .desired_width(180.0),
        );

        let genres = filter::genres(list);
        let picked = genres.iter().find(|(id, _)| Some(*id) == filter.genre);
        egui::ComboBox::new("genre", "")
            .selected_text(match (filter.genre, picked) {
                (None, _) => "Any genre",
                (Some(_), Some((_, name))) => name,
                // Picked before a new ranking that has none.
                (Some(_), None) => "No longer listed",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut filter.genre, None, "Any genre");
                for (id, name) in &genres {
                    ui.selectable_value(&mut filter.genre, Some(*id), name);
                }
            });

        egui::ComboBox::new("month", "")
            .selected_text(
                filter
                    .month
                    .as_deref()
                    .map_or_else(|| "Any month".to_string(), month_text),
            )
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut filter.month, None, "Any month");
                for month in filter::months(list) {
                    let text = month_text(&month);
                    ui.selectable_value(&mut filter.month, Some(month), text);
                }
            });

        ui.label("Score from");
        ui.add(egui::DragValue::new(&mut filter.min_score).range(0..=100));
        ui.checkbox(&mut filter.hide_unusual, "Hide unusual")
            .on_hover_text(
                "Leaves out films unlike anything you've rated, whose scores are rougher",
            );

        if hidden > 0 || filter.not_interested {
            ui.checkbox(
                &mut filter.not_interested,
                format!("Show not interested ({hidden})"),
            )
            .on_hover_text("Shows only the films you've hidden, to bring any back");
        }

        ui.label("Sort by");
        choice(ui, "list_sort", &mut view.sort, &LIST_SORTS);
        egui::ComboBox::new("show_count", "")
            .selected_text(view.show.label())
            .show_ui(ui, |ui| {
                for count in ShowCount::ALL {
                    ui.selectable_value(&mut view.show, count, count.label());
                }
            });
        if view.filter != ListFilter::default() && ui.button("Clear filters").clicked() {
            view.filter = ListFilter::default();
        }
    });
}

/// `December 2026` for `2026-12`; anything else unchanged.
fn month_text(month: &str) -> String {
    const NAMES: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    month
        .split_once('-')
        .and_then(|(year, number)| {
            let name = NAMES.get(number.parse::<usize>().ok()?.checked_sub(1)?)?;
            Some(format!("{name} {year}"))
        })
        .unwrap_or_else(|| month.to_string())
}

/// What was clicked on a movie card.
enum CardClick {
    /// "Why this score?"
    Explain,
    /// "Trailer & where to watch"
    Watch,
    /// "Not interested", or "Bring back" on a hidden film.
    Interest,
}

/// One ranked movie, with its place in the whole ranking. `listed` is `false` for a
/// film marked not interested, whose button brings it back instead. `watch` is its
/// trailer and services in `region`, when showing.
fn movie_card(
    ui: &mut egui::Ui,
    position: usize,
    ranked: &Ranked,
    listed: bool,
    watch: Option<&Watch>,
    region: Region,
) -> Option<CardClick> {
    let mut clicked = None;
    egui::Frame::group(ui.style())
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                poster(ui, &ranked.movie);
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{position}.")).weak());
                        ui.label(RichText::new(&ranked.movie.title).strong().size(17.0));
                        ui.label(RichText::new(release_text(&ranked.movie)).weak());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            score_badge(ui, ranked.score);
                        });
                    });
                    let breakdown = &ranked.breakdown;
                    ui.horizontal(|ui| {
                        basis_chip(ui, breakdown);
                        if breakdown.is_unusual() {
                            unusual_chip(ui);
                        }
                    });
                    let basis = breakdown.basis();
                    if let Some(audience) = &breakdown.audience {
                        if basis != Basis::Estimate {
                            ui.label(audience_text(audience));
                        }
                    }
                    if let Some((title, rating)) = &ranked.closest_liked {
                        let because = if ranked.reasons.is_empty() {
                            String::new()
                        } else {
                            format!(": {}", ranked.reasons.join(", "))
                        };
                        ui.label(format!(
                            "Like {title} (you rated {}/10){because}",
                            rating_text(*rating)
                        ));
                    }
                    if basis != Basis::Audience {
                        if let Some(text) =
                            breakdown.track_record.as_ref().and_then(track_record_text)
                        {
                            ui.label(text);
                        }
                    }
                    if let Some((title, rating)) = &ranked.closest_disliked {
                        ui.label(
                            RichText::new(format!(
                                "But resembles {title}, which you rated {}/10",
                                rating_text(*rating)
                            ))
                            .color(Color32::from_rgb(230, 120, 100)),
                        );
                    }
                    if let Some(overview) = ranked.movie.overview.as_deref() {
                        if !overview.is_empty() {
                            ui.label(RichText::new(shorten(overview, 240)).weak());
                        }
                    }
                    ui.horizontal(|ui| {
                        if ui.small_button("Why this score?").clicked() {
                            clicked = Some(CardClick::Explain);
                        }
                        if ui.small_button(WATCH_BUTTON).clicked() {
                            clicked = Some(CardClick::Watch);
                        }
                        let interest = if listed {
                            "Not interested"
                        } else {
                            "Bring back"
                        };
                        if ui.small_button(interest).clicked() {
                            clicked = Some(CardClick::Interest);
                        }
                    });
                    if let Some(watch) = watch {
                        watch_view(ui, &ranked.movie, watch, region);
                    }
                });
            });
        });
    ui.add_space(6.0);
    clicked
}

const WATCH_BUTTON: &str = "Trailer & where to watch";

/// A film's trailer, and the services that have it in `region`.
fn watch_view(ui: &mut egui::Ui, movie: &MovieDetails, watch: &Watch, region: Region) {
    let info = match watch {
        Watch::Loading(_) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Looking up the trailer and services…");
            });
            return;
        }
        Watch::Failed(err) => {
            ui.colored_label(Color32::from_rgb(230, 120, 100), err);
            return;
        }
        Watch::Ready(info) => info,
    };
    ui.horizontal_wrapped(|ui| match &info.trailer {
        Some(trailer) => {
            ui.label(RichText::new("Trailer:").strong());
            ui.hyperlink_to(&trailer.name, &trailer.url);
        }
        None => {
            ui.label("No trailer on TMDB yet.");
            if let Some(url) = watch::trailer_search_url(&movie.title, &movie.release_date) {
                ui.hyperlink_to("Search YouTube", url);
            }
        }
    });
    let services = info.services(region);
    if services.is_empty() {
        ui.label(format!(
            "No streaming, rental or purchase listed in {region} yet."
        ));
        return;
    }
    for (how, names) in services {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("{how}:")).strong());
            ui.label(names.join(", "));
        });
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("Services in {region}, from")).weak());
        // TMDB's terms require crediting JustWatch for this data.
        ui.hyperlink_to("JustWatch", "https://www.justwatch.com");
        ui.label(RichText::new("·").weak());
        ui.hyperlink_to("Links on TMDB", watch::watch_page_url(movie.id, region));
    });
}

/// One movie's score in full, with its trailer and services when `watch` is showing.
/// Returns `true` when the button for those was clicked.
fn explanation_view(
    ui: &mut egui::Ui,
    explained: &MovieExplanation,
    watch: Option<&Watch>,
    region: Region,
) -> bool {
    let mut clicked = false;
    let (movie, explanation) = (&explained.movie, &explained.explanation);
    ui.horizontal_top(|ui| {
        poster(ui, movie);
        ui.add_space(8.0);
        ui.vertical(|ui| {
            ui.label(RichText::new(&movie.title).strong().size(20.0));
            ui.label(RichText::new(release_text(movie)).weak());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                score_badge(ui, explanation.score);
                ui.label(format!(
                    "Predicted rating {:.1}/10",
                    explanation.predicted_rating
                ));
            });
            if let Some(rating) = explained.your_rating {
                ui.label(
                    RichText::new(format!("You rated it {}/10", rating_text(rating))).strong(),
                );
                ui.label(
                    RichText::new(
                        "The prediction leaves your rating out, as if you hadn't seen it.",
                    )
                    .weak(),
                );
            }
            if let Some(overview) = movie.overview.as_deref() {
                if !overview.is_empty() {
                    ui.label(RichText::new(overview).weak());
                }
            }
            clicked = ui.small_button(WATCH_BUTTON).clicked();
            if let Some(watch) = watch {
                watch_view(ui, movie, watch, region);
            }
        });
    });
    ui.add_space(10.0);
    section(ui, "How the score was predicted", |ui| {
        breakdown_view(ui, &explanation.breakdown);
    });
    section(ui, "Similarity rating", |ui| {
        if explanation.neighbours.is_empty() {
            ui.label(format!(
                "Nothing you've rated is similar, so the similarity rating is your overall \
                 average ({:.1}/10).",
                explanation.mean_rating
            ));
        } else {
            ui.label(format!(
                "Your ratings of the {} movies below average {:.1}/10, with closer movies \
                 counting far more: weight = (similarity / closest similarity)².",
                explanation.neighbours.len(),
                explanation.neighbour_rating
            ));
            ui.label(format!(
                "Your overall average ({:.1}/10) makes up {:.0}% of the similarity rating; it \
                 counts more when few movies are similar.",
                explanation.mean_rating,
                explanation.overall_share * 100.0
            ));
        }
    });
    section(ui, "Most similar movies you've rated", |ui| {
        if explanation.neighbours.is_empty() {
            ui.label("None share any features with this movie.");
        }
        for (i, n) in explanation.neighbours.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{}. {}", i + 1, n.title)).strong());
                ui.label(format!("you rated {}/10", rating_text(n.rating)));
                ui.label(
                    RichText::new(format!(
                        "similarity {:.3} · weight {:.2}",
                        n.similarity, n.weight
                    ))
                    .weak(),
                );
            });
            if !n.shared.is_empty() {
                ui.label(RichText::new(format!("Shares {}", n.shared.join(", "))).weak());
            }
            ui.add_space(4.0);
        }
    });
    clicked
}

/// The score's parts: the released formula (audience + the user's shift), the
/// unreleased one (similarity + track record), and how they blend.
fn breakdown_view(ui: &mut egui::Ui, breakdown: &Breakdown) {
    ui.horizontal(|ui| {
        basis_chip(ui, breakdown);
        if breakdown.is_unusual() {
            unusual_chip(ui);
        }
    });
    let share = breakdown.audience_share;
    ui.add(
        egui::ProgressBar::new(share)
            .desired_width(320.0)
            .text(format!(
                "{:.0}% audience · {:.0}% your similar movies",
                share * 100.0,
                (1.0 - share) * 100.0
            )),
    );
    ui.add_space(6.0);

    if let Some(audience) = &breakdown.audience {
        ui.label(RichText::new("From the audience").strong());
        ui.label(format!(
            "TMDB audience {:.1}/10 from {} votes",
            audience.score,
            thousands(audience.votes)
        ));
        let shift = &audience.shift;
        let reasons: Vec<String> = shift
            .reasons
            .iter()
            .map(|(label, value)| format!("{label} {value:+.1}"))
            .collect();
        ui.label(format!(
            "{:+.1} for you: you usually rate {:+.1} vs the audience{}{}",
            shift.total(),
            shift.average,
            if reasons.is_empty() { "" } else { "; " },
            reasons.join(", ")
        ));
        ui.label(format!("= {:.1}", audience.rating));
        ui.add_space(6.0);
    }

    ui.label(RichText::new("From your similar movies").strong());
    ui.label(format!(
        "Similarity rating {:.1}/10 from {} movies you've rated (below)",
        breakdown.similarity, breakdown.neighbours
    ));
    match &breakdown.track_record {
        Some(t) => {
            ui.label(format!(
                "{:+.1} for its cast and crew: their earlier films average {:.1}, a typical \
                 film {:.1}",
                t.nudge, t.estimate, t.typical
            ));
            for person in &t.people {
                ui.label(
                    RichText::new(format!(
                        "  {} {}: {:.1} over {} earlier films",
                        role_word(person.role),
                        person.name,
                        person.record,
                        person.films
                    ))
                    .weak(),
                );
            }
        }
        None => {
            ui.label(
                RichText::new("No track record: its cast and crew have no earlier films").weak(),
            );
        }
    }
    ui.label(format!("= {:.1}", breakdown.unreleased));

    if breakdown.audience.is_some() {
        ui.add_space(6.0);
        ui.label(format!(
            "Blended by votes: {:.0}% × {:.1} + {:.0}% × {:.1} = {:.1}",
            share * 100.0,
            breakdown.audience.as_ref().map_or(0.0, |a| a.rating),
            (1.0 - share) * 100.0,
            breakdown.unreleased,
            breakdown.rating
        ));
    }
    if breakdown.is_unusual() {
        ui.add_space(4.0);
        ui.label(RichText::new(UNUSUAL_HINT).weak());
    }
}

const UNUSUAL_HINT: &str = "Little you've rated is like this film, so the similar-movies part \
     says less than usual. Treat the score as a rough guess.";

/// What the score mostly rests on: an estimate, early votes or the audience.
fn basis_chip(ui: &mut egui::Ui, breakdown: &Breakdown) {
    let votes = breakdown.audience.as_ref().map_or(0, |a| a.votes);
    let (text, hover) = match breakdown.basis() {
        Basis::Estimate => (
            "Estimate".to_string(),
            "No or very few audience ratings yet: predicted from the movies you've rated and \
             its cast and crew's earlier films",
        ),
        Basis::EarlyAudience => (
            format!("Early audience · {} votes", thousands(votes)),
            "Partly from its first audience ratings, partly estimated",
        ),
        Basis::Audience => (
            format!("Based on {} audience ratings", thousands(votes)),
            "Mostly its audience score, adjusted for how you usually differ from the audience",
        ),
    };
    chip(ui, &text, Color32::from_rgb(70, 110, 160)).on_hover_text(hover);
}

fn unusual_chip(ui: &mut egui::Ui) {
    chip(
        ui,
        "Not your usual kind of film",
        Color32::from_rgb(150, 100, 40),
    )
    .on_hover_text(UNUSUAL_HINT);
}

fn chip(ui: &mut egui::Ui, text: &str, fill: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(fill)
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.0).color(Color32::WHITE));
        })
        .response
}

/// "Audience 7.9, +0.5 for you: genre Science Fiction +0.3, director … +0.2"
fn audience_text(audience: &AudienceView) -> String {
    let reasons: Vec<String> = audience
        .shift
        .reasons
        .iter()
        .map(|(label, value)| format!("{label} {value:+.1}"))
        .collect();
    let because = if reasons.is_empty() {
        String::new()
    } else {
        format!(": {}", reasons.join(", "))
    };
    format!(
        "Audience {:.1}, {:+.1} for you{because}",
        audience.score,
        audience.shift.total()
    )
}

/// "Director Denis Villeneuve's earlier films average 7.8 (+0.4)", or `None` when
/// nobody is named.
fn track_record_text(track_record: &TrackRecordNudge) -> Option<String> {
    let mut people = track_record.people.iter();
    let first = people.next()?;
    let mut text = format!(
        "{} {}'s earlier films average {:.1}",
        capitalized(role_word(first.role)),
        first.name,
        first.record
    );
    for person in people {
        text += &format!(
            "; {} {}'s {:.1}",
            role_word(person.role),
            person.name,
            person.record
        );
    }
    Some(format!("{text} ({:+.1})", track_record.nudge))
}

fn role_word(role: Role) -> &'static str {
    match role {
        Role::Director => "director",
        Role::Writer => "writer",
        Role::Cast => "actor",
    }
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map_or(String::new(), |c| c.to_uppercase().chain(chars).collect())
}

fn poster(ui: &mut egui::Ui, movie: &MovieDetails) {
    match movie.poster_url("w185") {
        Some(url) => {
            ui.add(
                egui::Image::new(url)
                    .fit_to_exact_size(POSTER_SIZE)
                    .corner_radius(4.0),
            );
        }
        None => {
            let (rect, _) = ui.allocate_exact_size(POSTER_SIZE, egui::Sense::hover());
            ui.painter()
                .rect_filled(rect, 4.0, ui.visuals().faint_bg_color);
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                "No poster",
                FontId::proportional(11.0),
                ui.visuals().weak_text_color(),
            );
        }
    }
}

fn score_badge(ui: &mut egui::Ui, score: u8) {
    let fill = match score {
        75.. => Color32::from_rgb(40, 140, 70),
        60..=74 => Color32::from_rgb(170, 125, 30),
        _ => Color32::from_rgb(110, 110, 110),
    };
    egui::Frame::new()
        .fill(fill)
        .corner_radius(6.0)
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(
                RichText::new(score.to_string())
                    .strong()
                    .size(18.0)
                    .color(Color32::WHITE),
            );
        })
        .response
        .on_hover_text(
            "Your predicted rating × 10: from the movies you've rated that are most like it \
             and its cast and crew's earlier films, or once people have seen it, from the \
             audience score adjusted for how you usually differ from it",
        );
}

/// How many rating changes to list, and how many moved films per list.
const RESYNC_SHOWN: usize = 10;

/// "3 new ratings, 1 re-rated, 2 removed", leaving out kinds with none.
fn change_summary(changes: &[RatingChange]) -> String {
    let count = |f: fn(&RatingChange) -> bool| changes.iter().filter(|c| f(c)).count();
    let added = count(|c| c.before.is_none());
    let removed = count(|c| c.after.is_none());
    let rerated = changes.len() - added - removed;
    let mut parts = Vec::new();
    if added > 0 {
        let s = if added == 1 { "" } else { "s" };
        parts.push(format!("{added} new rating{s}"));
    }
    if rerated > 0 {
        parts.push(format!("{rerated} re-rated"));
    }
    if removed > 0 {
        parts.push(format!("{removed} removed"));
    }
    if parts.is_empty() {
        return "no ratings changed overall".into();
    }
    parts.join(", ")
}

/// The last re-sync's changes, without films in `not_interested` (some may have been
/// marked since the lists were compared). Returns `true` when Dismiss was clicked.
fn resync_view(
    ui: &mut egui::Ui,
    resync: &Resync,
    not_interested: &BTreeSet<u64>,
    ranking: bool,
) -> bool {
    let mut dismiss = false;
    section(ui, "What changed in your last re-sync", |ui| {
        ui.label(format!("{}.", change_summary(&resync.ratings)));
        for change in resync.ratings.iter().take(RESYNC_SHOWN) {
            let year = change.year.map_or(String::new(), |y| format!(" ({y})"));
            let text = match (change.before, change.after) {
                (None, Some(after)) => {
                    format!("New: {}{year}, {}/10", change.title, rating_text(after))
                }
                (Some(before), Some(after)) => format!(
                    "Re-rated: {}{year}, {} → {}",
                    change.title,
                    rating_text(before),
                    rating_text(after)
                ),
                (Some(before), None) => {
                    format!(
                        "Removed: {}{year}, was {}/10",
                        change.title,
                        rating_text(before)
                    )
                }
                (None, None) => continue,
            };
            ui.label(text);
        }
        more(ui, resync.ratings.len());
        ui.add_space(6.0);
        match (&resync.upcoming, &resync.recent) {
            (Some(upcoming), Some(recent)) => {
                moved_list(ui, "Upcoming", upcoming, not_interested);
                moved_list(ui, "Recent", recent, not_interested);
                ui.label(
                    RichText::new(
                        "Films can also join or leave a list because the release lists \
                         changed since the last ranking.",
                    )
                    .weak(),
                );
            }
            _ if resync.previous.is_none() => {
                ui.label(
                    RichText::new(
                        "There was no finished ranking before this re-sync, so there's \
                         nothing to compare your lists against.",
                    )
                    .weak(),
                );
            }
            _ if ranking => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Re-ranking to see how your lists moved…");
                });
            }
            _ => {
                ui.label(
                    RichText::new("Your lists will be compared once they're ranked again.").weak(),
                );
            }
        }
        ui.add_space(4.0);
        dismiss = ui.button("Dismiss").clicked();
    });
    dismiss
}

/// One list's moved films, biggest score change first.
fn moved_list(ui: &mut egui::Ui, name: &str, moved: &[Moved], not_interested: &BTreeSet<u64>) {
    let moved: Vec<&Moved> = moved
        .iter()
        .filter(|m| !not_interested.contains(&m.id))
        .collect();
    ui.label(RichText::new(name).strong());
    if moved.is_empty() {
        ui.label(RichText::new("No scores changed.").weak());
        return;
    }
    let up = Color32::from_rgb(110, 190, 120);
    let down = Color32::from_rgb(230, 120, 100);
    for m in moved.iter().take(RESYNC_SHOWN) {
        match (m.before, m.after) {
            (Some((was, old)), Some((now, new))) => {
                let change = i16::from(new) - i16::from(old);
                let (arrow, color) = if change > 0 {
                    ("▲", up)
                } else {
                    ("▼", down)
                };
                ui.label(
                    RichText::new(format!(
                        "{arrow} {change:+}  {}: {old} → {new} (#{was} → #{now})",
                        m.title
                    ))
                    .color(color),
                );
            }
            (None, Some((now, score))) => {
                ui.label(format!("Joined: {} at #{now}, {score}", m.title));
            }
            (Some((was, score)), None) => {
                ui.label(RichText::new(format!("Left: {}, was #{was}, {score}", m.title)).weak());
            }
            (None, None) => {}
        }
    }
    more(ui, moved.len());
}

/// "and 4 more" under a list cut to [`RESYNC_SHOWN`].
fn more(ui: &mut egui::Ui, total: usize) {
    if total > RESYNC_SHOWN {
        ui.label(RichText::new(format!("and {} more", total - RESYNC_SHOWN)).weak());
    }
}

fn read_ratings_file(path: &Path) -> Result<Vec<RatedMovie>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read {}", path.display()))?;
    let is_toml = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"));
    if is_toml {
        profile::parse_rated_movies(&text)
    } else {
        import::parse_letterboxd_csv(&text)
    }
}

/// A TMDB movie id from a bare number or a movie link like
/// `themoviedb.org/movie/603-the-matrix`. Anything else, such as a TV link
/// (`/tv/1399`), is rejected rather than guessed at.
fn parse_tmdb_id(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits: String = match text.rsplit_once("/movie/") {
        Some((_, tail)) => tail.chars().take_while(char::is_ascii_digit).collect(),
        None if text.chars().all(|c| c.is_ascii_digit()) => text.to_string(),
        None => return None,
    };
    digits.parse().ok().filter(|id| *id > 0)
}

fn rated_title(movie: &RatedMovie) -> String {
    match movie.year {
        Some(year) => format!("{} ({year})", movie.label()),
        None => movie.label(),
    }
}

fn release_text(movie: &MovieDetails) -> String {
    if movie.release_date.is_empty() {
        "release date unknown".to_string()
    } else {
        movie.release_date.clone()
    }
}

fn year(release_date: &str) -> &str {
    release_date.get(..4).unwrap_or("unknown year")
}

/// `9` for whole ratings, `7.5` otherwise.
fn rating_text(rating: f32) -> String {
    if rating.fract() == 0.0 {
        format!("{rating:.0}")
    } else {
        format!("{rating:.1}")
    }
}

/// `1234567` as `1,234,567`.
fn thousands(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `text` cut to about `max_chars` characters at a word boundary.
fn shorten(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let cut: String = text.chars().take(max_chars).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    format!("{cut}…")
}

/// Writes the TMDB ids a ranking resolved onto the ratings it was ranked from (one
/// id per rating, in order). Returns whether anything changed. Ids for a list of a
/// different length can't belong to these ratings, so they're ignored.
fn apply_resolved_ids(movies: &mut [RatedMovie], ids: &[Option<u64>]) -> bool {
    if movies.len() != ids.len() {
        return false;
    }
    let mut changed = false;
    for (movie, id) in movies.iter_mut().zip(ids) {
        if movie.tmdb_id != *id {
            movie.tmdb_id = *id;
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::{
        apply_resolved_ids, change_summary, month_text, parse_tmdb_id, shorten, thousands,
    };
    use movie_match::profile::RatedMovie;
    use movie_match::resync::RatingChange;

    fn rated(title: &str, tmdb_id: Option<u64>) -> RatedMovie {
        RatedMovie {
            title: Some(title.into()),
            tmdb_id,
            ..RatedMovie::default()
        }
    }

    #[test]
    fn resolved_ids_are_saved_in_order() {
        let mut movies = vec![rated("Alien", None), rated("Heat", Some(949))];
        assert!(apply_resolved_ids(&mut movies, &[Some(348), Some(949)]));
        assert_eq!(movies[0].tmdb_id, Some(348));
        assert_eq!(movies[1].tmdb_id, Some(949));
        // Nothing new: nothing to save.
        assert!(!apply_resolved_ids(&mut movies, &[Some(348), Some(949)]));
        // An id TMDB no longer has comes back as `None` and is cleared.
        assert!(apply_resolved_ids(&mut movies, &[None, Some(949)]));
        assert_eq!(movies[0].tmdb_id, None);
    }

    #[test]
    fn ids_for_a_different_list_are_ignored() {
        let mut movies = vec![rated("Alien", None), rated("Heat", None)];
        assert!(!apply_resolved_ids(&mut movies, &[Some(603)]));
        assert!(!apply_resolved_ids(
            &mut movies,
            &[Some(603), Some(1), Some(2)]
        ));
        assert!(movies.iter().all(|m| m.tmdb_id.is_none()));
    }

    #[test]
    fn vote_counts_get_thousands_separators() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(2300), "2,300");
        assert_eq!(thousands(1234567), "1,234,567");
    }

    #[test]
    fn tmdb_ids_come_from_links_or_numbers() {
        assert_eq!(parse_tmdb_id("603"), Some(603));
        assert_eq!(
            parse_tmdb_id("https://www.themoviedb.org/movie/603-the-matrix"),
            Some(603)
        );
        assert_eq!(parse_tmdb_id(" 27205 "), Some(27205));
        assert_eq!(parse_tmdb_id("the matrix"), None);
        assert_eq!(parse_tmdb_id("0"), None);
    }

    #[test]
    fn non_movie_links_and_stray_text_are_rejected() {
        // A TV show's id would point at an unrelated movie.
        assert_eq!(parse_tmdb_id("https://www.themoviedb.org/tv/1399"), None);
        assert_eq!(parse_tmdb_id("https://www.themoviedb.org/person/287"), None);
        assert_eq!(parse_tmdb_id("603abc"), None);
        assert_eq!(parse_tmdb_id(""), None);
    }

    #[test]
    fn shorten_cuts_at_a_word() {
        assert_eq!(shorten("short", 10), "short");
        assert_eq!(shorten("one two three four", 9), "one two…");
    }

    #[test]
    fn change_summary_counts_each_kind_and_says_when_nothing_changed() {
        let change = |before, after| RatingChange {
            title: "A film".into(),
            year: None,
            before,
            after,
        };
        let changes = [
            change(None, Some(8.0)),
            change(None, Some(6.0)),
            change(Some(5.0), Some(7.0)),
            change(Some(4.0), None),
        ];
        assert_eq!(
            change_summary(&changes),
            "2 new ratings, 1 re-rated, 1 removed"
        );
        assert_eq!(change_summary(&[]), "no ratings changed overall");
    }

    #[test]
    fn months_are_named_and_odd_ones_left_alone() {
        assert_eq!(month_text("2026-12"), "December 2026");
        assert_eq!(month_text("2027-01"), "January 2027");
        assert_eq!(month_text("2027-00"), "2027-00");
        assert_eq!(month_text("soon"), "soon");
    }
}
