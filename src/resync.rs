//! Re-syncing ratings from a fresh export: what changed in the ratings, and how the
//! rankings moved because of it. Pure.

use std::collections::HashMap;

use crate::profile::RatedMovie;
use crate::scoring::Ranked;

/// One rating that differs between two imports.
#[derive(Debug, Clone, PartialEq)]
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
/// an entry without a title, by its TMDB id.
pub fn merge(old: &[RatedMovie], mut new: Vec<RatedMovie>) -> (Vec<RatedMovie>, Vec<RatingChange>) {
    let mut before: HashMap<Key, &RatedMovie> = HashMap::new();
    for movie in old {
        if let Some(key) = key(movie) {
            before.entry(key).or_insert(movie);
        }
    }
    let mut changes = Vec::new();
    for movie in &mut new {
        let Some(key) = key(movie) else { continue };
        match before.remove(&key) {
            Some(previous) => {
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
    changes.extend(
        old.iter()
            .filter(|movie| key(movie).is_some_and(|key| before.remove(&key).is_some()))
            .map(|movie| change(movie, Some(movie.rating()), None)),
    );
    (new, changes)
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
#[derive(Debug, Clone, PartialEq)]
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
