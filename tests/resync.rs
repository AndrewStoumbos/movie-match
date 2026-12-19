//! Re-syncing ratings from a fresh Letterboxd export, and comparing rankings.

mod common;

use std::collections::BTreeSet;

use common::{movie, Spec};
use movie_match::profile::RatedMovie;
use movie_match::recommend::{Ranking, Resolved};
use movie_match::resync::{merge, ranking_changes, summary, Moved, RatingChange, Resync};
use movie_match::scoring::{Breakdown, Ranked};

fn entry(title: &str, year: u16, rating: f32, tmdb_id: Option<u64>) -> RatedMovie {
    RatedMovie {
        tmdb_id,
        title: Some(title.to_string()),
        year: Some(year),
        rating: Some(rating),
    }
}

#[test]
fn a_resync_keeps_found_ids_and_reports_new_rerated_and_removed_movies() {
    let old = vec![
        entry("Arrival", 2016, 10.0, Some(329865)),
        entry("Cats", 2019, 2.0, Some(536869)),
        // An id the user fixed by hand: kept even though the export has none.
        entry("Dune", 2021, 8.0, Some(438631)),
    ];
    // A fresh export: never any TMDB ids, a different order, other spacing and case.
    let new = vec![
        entry("Dune ", 2021, 9.0, None),
        entry("arrival", 2016, 10.0, None),
        entry("Past Lives", 2023, 9.0, None),
    ];

    let (merged, changes) = merge(&old, new);

    let ids: Vec<Option<u64>> = merged.iter().map(|m| m.tmdb_id).collect();
    assert_eq!(
        ids,
        [Some(438631), Some(329865), None],
        "the export's order"
    );
    assert_eq!(
        changes,
        [
            RatingChange {
                title: "Dune".into(),
                year: Some(2021),
                before: Some(8.0),
                after: Some(9.0),
            },
            RatingChange {
                title: "Past Lives".into(),
                year: Some(2023),
                before: None,
                after: Some(9.0),
            },
            RatingChange {
                title: "Cats".into(),
                year: Some(2019),
                before: Some(2.0),
                after: None,
            },
        ]
    );
}

#[test]
fn the_same_title_in_another_year_is_another_movie() {
    let old = vec![entry("Dune", 1984, 5.0, Some(841))];
    let new = vec![entry("Dune", 2021, 9.0, None)];

    let (merged, changes) = merge(&old, new);

    assert_eq!(merged[0].tmdb_id, None, "not the 1984 film's id");
    assert_eq!(changes.len(), 2, "one new, one removed");
}

#[test]
fn an_unchanged_export_reports_nothing() {
    let old = vec![entry("Arrival", 2016, 10.0, Some(329865))];
    let (_, changes) = merge(&old, vec![entry("Arrival", 2016, 10.0, None)]);
    assert!(changes.is_empty());
}

fn ranked(id: u64, title: &str, score: u8) -> Ranked {
    let rating = f32::from(score) / 10.0;
    Ranked {
        movie: movie(
            title,
            Spec {
                id,
                ..Spec::default()
            },
        ),
        score,
        closest_liked: None,
        closest_disliked: None,
        reasons: Vec::new(),
        breakdown: Breakdown {
            similarity: rating,
            neighbours: 0,
            closest_similarity: 0.0,
            track_record: None,
            unreleased: rating,
            audience: None,
            audience_share: 0.0,
            rating,
        },
    }
}

#[test]
fn ranking_changes_list_score_moves_biggest_first_then_joins_and_leaves() {
    let before = [
        ranked(1, "Steady", 80),
        ranked(2, "Rated now", 75),
        ranked(3, "Small rise", 70),
        ranked(4, "Big rise", 60),
    ];
    let after = [
        ranked(4, "Big rise", 85),
        ranked(1, "Steady", 80),
        ranked(3, "Small rise", 72),
        ranked(5, "Un-rated", 65),
    ];

    let moved = ranking_changes(&before, &after);

    assert_eq!(
        moved,
        [
            Moved {
                id: 4,
                title: "Big rise".into(),
                before: Some((4, 60)),
                after: Some((1, 85)),
            },
            Moved {
                id: 3,
                title: "Small rise".into(),
                before: Some((3, 70)),
                after: Some((3, 72)),
            },
            Moved {
                id: 5,
                title: "Un-rated".into(),
                before: None,
                after: Some((4, 65)),
            },
            Moved {
                id: 2,
                title: "Rated now".into(),
                before: Some((2, 75)),
                after: None,
            },
        ],
        "Steady shifted a place but kept its score, so it's left out"
    );
    assert_eq!(moved[0].score_change(), Some(25));
    assert_eq!(moved[2].score_change(), None);
}

#[test]
fn same_titled_films_from_one_year_pair_up_in_order_and_keep_their_ids() {
    let old = vec![
        entry("Brothers", 2009, 7.0, Some(7445)),
        // A second film with the same title and year, matched by hand.
        entry("Brothers", 2009, 5.0, Some(999001)),
    ];
    let unchanged = vec![
        entry("Brothers", 2009, 7.0, None),
        entry("Brothers", 2009, 5.0, None),
    ];

    let (merged, changes) = merge(&old, unchanged);

    let ids: Vec<Option<u64>> = merged.iter().map(|m| m.tmdb_id).collect();
    assert_eq!(ids, [Some(7445), Some(999001)]);
    assert!(changes.is_empty(), "{changes:?}");

    // One of them gone from the export: it's the one reported as removed.
    let (_, changes) = merge(&old, vec![entry("Brothers", 2009, 7.0, None)]);
    assert_eq!(
        changes,
        [RatingChange {
            title: "Brothers".into(),
            year: Some(2009),
            before: Some(5.0),
            after: None,
        }]
    );
}

#[test]
fn same_titled_films_listed_in_another_order_keep_their_own_ids() {
    let old = vec![
        entry("Brothers", 2009, 7.0, Some(7445)),
        entry("Brothers", 2009, 5.0, Some(999001)),
    ];
    let ids =
        |merged: &[RatedMovie]| -> Vec<Option<u64>> { merged.iter().map(|m| m.tmdb_id).collect() };

    let swapped = vec![
        entry("Brothers", 2009, 5.0, None),
        entry("Brothers", 2009, 7.0, None),
    ];
    let (merged, changes) = merge(&old, swapped);
    assert_eq!(ids(&merged), [Some(999001), Some(7445)]);
    assert!(changes.is_empty(), "{changes:?}");

    // The second is re-rated and now listed first: the unchanged one keeps its row.
    let rerated = vec![
        entry("Brothers", 2009, 9.0, None),
        entry("Brothers", 2009, 7.0, None),
    ];
    let (merged, changes) = merge(&old, rerated);
    assert_eq!(ids(&merged), [Some(999001), Some(7445)]);
    assert_eq!(changes.len(), 1);
    assert_eq!(
        (changes[0].before, changes[0].after),
        (Some(5.0), Some(9.0))
    );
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
    assert_eq!(summary(&changes), "2 new ratings, 1 re-rated, 1 removed");
    assert_eq!(summary(&[]), "no ratings changed overall");
}

fn ranking(upcoming: &[(u64, u8)]) -> Ranking {
    Ranking {
        resolved: Resolved::default(),
        ranked: upcoming
            .iter()
            .map(|&(id, score)| ranked(id, &format!("Film {id}"), score))
            .collect(),
        recent: Vec::new(),
    }
}

#[test]
fn a_second_resync_before_the_first_is_compared_covers_both() {
    let first = vec![entry("Arrival", 2016, 8.0, None)];
    let second = vec![entry("Arrival", 2016, 9.0, None)];
    let third = vec![
        entry("Arrival", 2016, 9.0, None),
        entry("Dune", 2021, 7.0, None),
    ];
    let between = |old: &[RatedMovie], new: &[RatedMovie]| merge(old, new.to_vec()).1;

    let one = Resync::new(
        between(&first, &second),
        first.clone(),
        &second,
        Some(ranking(&[(1, 50), (2, 40)])),
        None,
    );
    // No ranking finished in between.
    let mut two = Resync::new(between(&second, &third), second, &third, None, Some(one));

    assert_eq!(summary(&two.ratings), "1 new rating, 1 re-rated");
    assert!(two.is_waiting() && two.moves(&BTreeSet::new()).is_none());

    two.finish(&ranking(&[(1, 60), (2, 45)]), &BTreeSet::new());
    let moved = two.moves(&BTreeSet::new()).expect("compared");
    assert_eq!(moved.upcoming.len(), 2);
    assert!(!two.is_waiting());

    // A film marked not interested since leaves at once, and a later ranking isn't
    // compared again.
    two.finish(&ranking(&[(1, 10)]), &BTreeSet::new());
    let ids: Vec<u64> = two
        .moves(&BTreeSet::from([1]))
        .expect("compared")
        .upcoming
        .iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(ids, [2]);
}

#[test]
fn without_an_earlier_ranking_there_is_nothing_to_compare() {
    let mut resync = Resync::new(Vec::new(), Vec::new(), &[], None, None);
    resync.finish(&ranking(&[(1, 60)]), &BTreeSet::new());
    assert!(!resync.is_waiting() && resync.moves(&BTreeSet::new()).is_none());
}
