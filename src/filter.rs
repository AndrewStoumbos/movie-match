//! Filtering and sorting the ranked lists and the user's own ratings, for browsing.
//! Pure: nothing here changes a score or a rank.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::profile::{RatedMovie, DISLIKED_UP_TO, LIKED_FROM};
use crate::scoring::Ranked;

/// Which films of a ranked list to show. The default shows all but those marked not
/// interested.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ListFilter {
    /// Text the title must contain, ignoring case and surrounding whitespace.
    pub title: String,
    /// A TMDB genre id the film must have.
    pub genre: Option<u32>,
    /// The month it's released in, as `YYYY-MM`.
    pub month: Option<String>,
    /// The lowest score to show, 0 to 100.
    pub min_score: u8,
    /// Leave out films unlike anything the user rated (see
    /// [`crate::scoring::Breakdown::is_unusual`]).
    pub hide_unusual: bool,
    /// Show the films marked not interested instead of the rest.
    pub not_interested: bool,
}

impl ListFilter {
    fn matches(&self, ranked: &Ranked) -> bool {
        let movie = &ranked.movie;
        contains(&movie.title, &self.title)
            && self
                .genre
                .is_none_or(|id| movie.genres.iter().any(|g| g.id == id))
            && self
                .month
                .as_deref()
                .is_none_or(|month| release_month(&movie.release_date) == Some(month))
            && ranked.score >= self.min_score
            && !(self.hide_unusual && ranked.breakdown.is_unusual())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListSort {
    /// Highest score first, the ranking's own order.
    #[default]
    BestMatch,
    EarliestRelease,
    LatestRelease,
    Title,
}

/// The films of `list` (a ranking, best match first) that `filter` lets through, each
/// with its 1-based place in the whole list. `not_interested` holds the TMDB ids the
/// user isn't interested in: they're left out and take up no place, or with
/// [`ListFilter::not_interested`] are the only ones shown and counted. The best
/// `limit` of them are kept, then put in `sort`'s order, so "top 20 by release date"
/// is still the 20 best matches. Films without a release date come last in either
/// date order.
pub fn filter_list<'a>(
    list: &'a [Ranked],
    not_interested: &BTreeSet<u64>,
    filter: &ListFilter,
    sort: ListSort,
    limit: usize,
) -> Vec<(usize, &'a Ranked)> {
    let mut shown: Vec<(usize, &Ranked)> = list
        .iter()
        .filter(|ranked| not_interested.contains(&ranked.movie.id) == filter.not_interested)
        .enumerate()
        .filter(|(_, ranked)| filter.matches(ranked))
        .map(|(i, ranked)| (i + 1, ranked))
        .take(limit)
        .collect();
    let date = |r: &'a Ranked| r.movie.release_date.as_str();
    // Stable sorts: ties keep the better match first.
    match sort {
        ListSort::BestMatch => {}
        ListSort::EarliestRelease => shown.sort_by_key(|(_, r)| (date(r).is_empty(), date(r))),
        // An empty date is the lowest string, so it's already last here.
        ListSort::LatestRelease => shown.sort_by(|(_, a), (_, b)| date(b).cmp(date(a))),
        ListSort::Title => shown.sort_by_key(|(_, r)| r.movie.title.to_lowercase()),
    }
    shown
}

/// The genres in `list`, as (TMDB id, name), by name.
pub fn genres(list: &[Ranked]) -> Vec<(u32, String)> {
    let names: BTreeMap<u32, &str> = list
        .iter()
        .flat_map(|r| &r.movie.genres)
        .map(|g| (g.id, g.name.as_str()))
        .collect();
    let mut genres: Vec<(u32, String)> = names
        .into_iter()
        .map(|(id, name)| (id, name.to_string()))
        .collect();
    genres.sort_by(|a, b| a.1.cmp(&b.1));
    genres
}

/// The months films in `list` are released in, as `YYYY-MM`, earliest first.
pub fn months(list: &[Ranked]) -> Vec<String> {
    let months: BTreeSet<&str> = list
        .iter()
        .filter_map(|r| release_month(&r.movie.release_date))
        .collect();
    months.into_iter().map(str::to_string).collect()
}

/// The `YYYY-MM` of a `YYYY-MM-DD` date.
fn release_month(date: &str) -> Option<&str> {
    date.get(..7)
}

/// Which of the user's ratings to show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RatingGroup {
    #[default]
    All,
    /// [`LIKED_FROM`] and up.
    Liked,
    Between,
    /// [`DISLIKED_UP_TO`] and down.
    Disliked,
    /// Without a TMDB match.
    Unmatched,
}

impl RatingGroup {
    fn holds(self, movie: &RatedMovie) -> bool {
        let liked = movie.rating() >= LIKED_FROM;
        let disliked = movie.rating() <= DISLIKED_UP_TO;
        match self {
            Self::All => true,
            Self::Liked => liked,
            Self::Between => !liked && !disliked,
            Self::Disliked => disliked,
            Self::Unmatched => movie.tmdb_id.is_none(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RatingSort {
    /// The order of the ratings file.
    #[default]
    Listed,
    Highest,
    Lowest,
    Title,
    /// Latest release first. A film with only a year comes after that year's dated
    /// ones, and those without either come last.
    Newest,
}

/// The rows of `movies` in `group` whose title contains `title`, in `sort`'s order
/// (ties in file order). Rows rather than movies, since a rating is edited by its row.
/// `keep` is a row listed whatever the filters, for one being edited. `release_date`
/// gives the `YYYY-MM-DD` date of a TMDB id where known: ratings themselves only hold
/// the year.
pub fn filter_ratings<'a>(
    movies: &[RatedMovie],
    title: &str,
    group: RatingGroup,
    sort: RatingSort,
    keep: Option<usize>,
    release_date: impl Fn(u64) -> Option<&'a str>,
) -> Vec<usize> {
    let mut rows: Vec<usize> = (0..movies.len())
        .filter(|&row| {
            let movie = &movies[row];
            keep == Some(row) || (group.holds(movie) && contains(&movie.label(), title))
        })
        .collect();
    let rating = |row: usize| movies[row].rating();
    match sort {
        RatingSort::Listed => {}
        RatingSort::Highest => rows.sort_by(|&a, &b| rating(b).total_cmp(&rating(a))),
        RatingSort::Lowest => rows.sort_by(|&a, &b| rating(a).total_cmp(&rating(b))),
        RatingSort::Title => rows.sort_by_key(|&row| movies[row].label().to_lowercase()),
        // Reversed, `None` ends up last and "2026" after "2026-03-20".
        RatingSort::Newest => rows.sort_by_cached_key(|&row| {
            let movie = &movies[row];
            let date = movie.tmdb_id.and_then(&release_date);
            Reverse(
                date.filter(|date| !date.is_empty())
                    .map(str::to_string)
                    .or_else(|| movie.year.map(|year| format!("{year:04}"))),
            )
        }),
    }
    rows
}

/// Whether `text` contains `wanted`, ignoring case and whitespace around `wanted`.
fn contains(text: &str, wanted: &str) -> bool {
    let wanted = wanted.trim();
    wanted.is_empty() || text.to_lowercase().contains(&wanted.to_lowercase())
}
