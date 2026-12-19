//! Re-syncing ratings from a fresh export: what changed in the ratings, and how the
//! rankings moved because of it. Pure.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use serde::Serialize;

use crate::profile::RatedMovie;
use crate::recommend::Ranking;
use crate::scoring::Ranked;

/// One rating that differs between two imports.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RatingChange {
    pub title: String,
    pub year: Option<u16>,
    /// The rating before the re-sync; `None` for a newly rated movie.
    pub before: Option<f32>,
    /// The rating after; `None` for one no longer in the export.
    pub after: Option<f32>,
}

/// Merges a fresh export `new` with the saved ratings `old`: every entry in `new`
/// keeps the TMDB id `old` found (or the user fixed) for the same title and year, so
/// a re-sync never searches TMDB again for movies it already matched. Returns the
/// merged ratings, in `new`'s order, and what changed: new and re-rated movies in
/// `new`'s order, then removed ones in `old`'s.
///
/// Movies are matched by title (ignoring case and surrounding whitespace) and year;
/// an entry without a title, by its TMDB id. Films with the same title and year pair up
/// by equal rating, since an export can list them in another order, and those left over
/// in order.
pub fn merge(old: &[RatedMovie], mut new: Vec<RatedMovie>) -> (Vec<RatedMovie>, Vec<RatingChange>) {
    let mut before: HashMap<Key, VecDeque<usize>> = HashMap::new();
    for (row, movie) in old.iter().enumerate() {
        if let Some(key) = key(movie) {
            before.entry(key).or_default().push_back(row);
        }
    }
    // Every equal rating is paired before any leftover, so a re-rated film can't take
    // the row of an unchanged one listed after it.
    let mut rows: Vec<Option<usize>> = new
        .iter()
        .map(|movie| {
            let free = before.get_mut(&key(movie)?)?;
            let same = free
                .iter()
                .position(|&row| old[row].rating() == movie.rating())?;
            free.remove(same)
        })
        .collect();
    for (movie, row) in new.iter().zip(&mut rows) {
        if row.is_none() {
            *row = key(movie)
                .and_then(|key| before.get_mut(&key))
                .and_then(VecDeque::pop_front);
        }
    }
    let mut changes = Vec::new();
    for (movie, row) in new.iter_mut().zip(rows) {
        if key(movie).is_none() {
            continue;
        }
        match row {
            Some(row) => {
                let previous = &old[row];
                if movie.tmdb_id.is_none() {
                    movie.tmdb_id = previous.tmdb_id;
                }
                if previous.rating() != movie.rating() {
                    changes.push(change(movie, Some(previous.rating()), Some(movie.rating())));
                }
            }
            None => changes.push(change(movie, None, Some(movie.rating()))),
        }
    }
    // What's left in `before` is gone from the export; report it in `old`'s order.
    let mut gone: Vec<usize> = before.into_values().flatten().collect();
    gone.sort_unstable();
    changes.extend(
        gone.into_iter()
            .map(|row| change(&old[row], Some(old[row].rating()), None)),
    );
    (new, changes)
}

/// Applies `recent` ratings (say a Letterboxd feed's, which holds only the latest
/// entries) to the saved ratings `old`: a movie already there takes its new rating,
/// and any other is added at the end. Nothing is removed, since `recent` isn't the
/// whole history. Returns the updated ratings, with `old`'s rows in place, and what
/// changed, in `recent`'s order.
///
/// A movie is found by TMDB id when both entries have one, otherwise by title and
/// year as in [`merge`]: the first saved row with that title and year not matched yet,
/// preferring one without another id, so same-titled films stay apart. A saved TMDB id is
/// never replaced, so a match the user fixed stays; one missing is filled in from
/// `recent` (compare the result with `old` to tell, as that alone isn't a change).
pub fn update(old: &[RatedMovie], recent: Vec<RatedMovie>) -> (Vec<RatedMovie>, Vec<RatingChange>) {
    let mut movies = old.to_vec();
    let mut by_id: HashMap<u64, usize> = HashMap::new();
    let mut by_key: HashMap<Key, Vec<usize>> = HashMap::new();
    for (row, movie) in movies.iter().enumerate() {
        if let Some(id) = movie.tmdb_id {
            by_id.entry(id).or_insert(row);
        }
        if let Some(key) = key(movie) {
            by_key.entry(key).or_default().push(row);
        }
    }
    let mut matched = HashSet::new();
    let mut changes = Vec::new();
    for movie in recent {
        let row = movie
            .tmdb_id
            .and_then(|id| by_id.get(&id).copied())
            .or_else(|| {
                let rows = by_key.get(&key(&movie)?)?;
                let free = || rows.iter().copied().filter(|row| !matched.contains(row));
                // A row with no id (or this one) first, so same-titled films stay
                // apart; else any, as the user may have fixed this row's id by hand.
                free()
                    .find(|&row| {
                        movies[row]
                            .tmdb_id
                            .is_none_or(|id| Some(id) == movie.tmdb_id)
                    })
                    .or_else(|| free().next())
            });
        match row {
            Some(row) => {
                matched.insert(row);
                let saved = &mut movies[row];
                if saved.tmdb_id.is_none() {
                    saved.tmdb_id = movie.tmdb_id;
                }
                if saved.rating() != movie.rating() {
                    changes.push(change(saved, Some(saved.rating()), Some(movie.rating())));
                    saved.rating = movie.rating;
                }
            }
            None => {
                changes.push(change(&movie, None, Some(movie.rating())));
                let row = movies.len();
                matched.insert(row);
                if let Some(id) = movie.tmdb_id {
                    by_id.insert(id, row);
                }
                if let Some(key) = key(&movie) {
                    by_key.entry(key).or_default().push(row);
                }
                movies.push(movie);
            }
        }
    }
    (movies, changes)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Title(String, Option<u16>),
    Tmdb(u64),
}

fn key(movie: &RatedMovie) -> Option<Key> {
    match (&movie.title, movie.tmdb_id) {
        (Some(title), _) if !title.trim().is_empty() => {
            Some(Key::Title(title.trim().to_lowercase(), movie.year))
        }
        (_, Some(id)) => Some(Key::Tmdb(id)),
        _ => None,
    }
}

fn change(movie: &RatedMovie, before: Option<f32>, after: Option<f32>) -> RatingChange {
    RatingChange {
        title: movie.label().trim().to_string(),
        year: movie.year,
        before,
        after,
    }
}

/// A film whose place in a ranked list changed between two rankings.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Moved {
    pub id: u64,
    pub title: String,
    /// 1-based position and score before; `None` if it wasn't listed (say a film
    /// the user un-rated, which is ranked again).
    pub before: Option<(usize, u8)>,
    /// Position and score after; `None` if it left the list (say a film the user
    /// has now rated).
    pub after: Option<(usize, u8)>,
}

impl Moved {
    /// How many points the score moved; `None` if the film is only in one list.
    pub fn score_change(&self) -> Option<i16> {
        Some(i16::from(self.after?.1) - i16::from(self.before?.1))
    }
}

/// How the films in a ranked list moved from `before` to `after`: those whose score
/// changed, biggest change first (ties by new position), then those that joined or
/// left the list. Films whose score is unchanged are left out, even if they shifted
/// places because others moved past them.
pub fn ranking_changes(before: &[Ranked], after: &[Ranked]) -> Vec<Moved> {
    let place = |list: &[Ranked]| -> HashMap<u64, (usize, u8, String)> {
        list.iter()
            .enumerate()
            .map(|(i, r)| (r.movie.id, (i + 1, r.score, r.movie.title.clone())))
            .collect()
    };
    let (old, new) = (place(before), place(after));
    let mut moved: Vec<Moved> = after
        .iter()
        .filter_map(|r| {
            let (position, score, title) = new.get(&r.movie.id)?.clone();
            let previous = old.get(&r.movie.id).map(|(p, s, _)| (*p, *s));
            (previous.map(|(_, s)| s) != Some(score)).then_some(Moved {
                id: r.movie.id,
                title,
                before: previous,
                after: Some((position, score)),
            })
        })
        .collect();
    moved.extend(before.iter().filter_map(|r| {
        let (position, score, title) = old.get(&r.movie.id)?.clone();
        (!new.contains_key(&r.movie.id)).then_some(Moved {
            id: r.movie.id,
            title,
            before: Some((position, score)),
            after: None,
        })
    }));
    // Score changes first, largest first; then films that joined, then those that left.
    moved.sort_by_key(|m| {
        let group = match (m.before, m.after) {
            (Some(_), Some(_)) => 0,
            (None, _) => 1,
            (_, None) => 2,
        };
        let size = m.score_change().map_or(0, |c| -c.abs());
        let position = m.after.or(m.before).map_or(usize::MAX, |(p, _)| p);
        (group, size, position)
    });
    moved
}

/// "3 new ratings, 1 re-rated, 2 removed", leaving out kinds with none.
pub fn summary(changes: &[RatingChange]) -> String {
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

/// The last re-sync: what changed in the ratings, and, once the ranking after it is in,
/// how the lists moved.
#[derive(Debug, Clone)]
pub struct Resync {
    pub ratings: Vec<RatingChange>,
    /// The ranking from before the re-sync, kept until the new one finishes.
    previous: Option<Ranking>,
    /// The ratings `previous` was ranked from. A second re-sync before the ranking
    /// finishes lists its changes from these, so every change behind the moves shows.
    baseline: Vec<RatedMovie>,
    moved: Option<ListMoves>,
}

/// How both lists moved, each as from [`ranking_changes`].
#[derive(Debug, Clone)]
pub struct ListMoves {
    pub upcoming: Vec<Moved>,
    pub recent: Vec<Moved>,
}

impl Resync {
    /// A re-sync that turned the ratings `before` into `after`, with `changes` between
    /// them. The lists will be compared with `ranking`, the last finished one, or
    /// without one, with the ranking an `earlier` re-sync is still waiting to compare
    /// with; the changes listed are then those since that one's ratings.
    pub fn new(
        changes: Vec<RatingChange>,
        before: Vec<RatedMovie>,
        after: &[RatedMovie],
        ranking: Option<Ranking>,
        earlier: Option<Resync>,
    ) -> Self {
        let (previous, baseline, ratings) = match (ranking, earlier) {
            (Some(ranking), _) => (Some(ranking), before, changes),
            (
                None,
                Some(Resync {
                    previous: Some(previous),
                    baseline,
                    ..
                }),
            ) => {
                let (_, since) = merge(&baseline, after.to_vec());
                (Some(previous), baseline, since)
            }
            _ => (None, before, changes),
        };
        Self {
            ratings,
            previous,
            baseline,
            moved: None,
        }
    }

    /// Compares the lists with `ranking`, the first to finish since the re-sync (later
    /// ones change nothing), as they're shown: without the films `not_interested` in.
    pub fn finish(&mut self, ranking: &Ranking, not_interested: &BTreeSet<u64>) {
        let Some(previous) = self.previous.take() else {
            return;
        };
        let shown = |list: &[Ranked]| -> Vec<Ranked> {
            list.iter()
                .filter(|r| !not_interested.contains(&r.movie.id))
                .cloned()
                .collect()
        };
        let moved =
            |before: &[Ranked], after: &[Ranked]| ranking_changes(&shown(before), &shown(after));
        self.moved = Some(ListMoves {
            upcoming: moved(&previous.ranked, &ranking.ranked),
            recent: moved(&previous.recent, &ranking.recent),
        });
    }

    /// How the lists moved, without films in `not_interested` (some may have been
    /// marked since the lists were compared). `None` until they're compared.
    pub fn moves(&self, not_interested: &BTreeSet<u64>) -> Option<ListMoves> {
        let moved = self.moved.as_ref()?;
        let shown = |list: &[Moved]| -> Vec<Moved> {
            list.iter()
                .filter(|m| !not_interested.contains(&m.id))
                .cloned()
                .collect()
        };
        Some(ListMoves {
            upcoming: shown(&moved.upcoming),
            recent: shown(&moved.recent),
        })
    }

    /// Whether the lists are still to be compared. When they neither are nor have been
    /// (see [`Self::moves`]), there was no earlier ranking to compare them with.
    pub fn is_waiting(&self) -> bool {
        self.previous.is_some()
    }
}
