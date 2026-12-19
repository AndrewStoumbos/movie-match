//! Filtering and sorting ranked lists and the user's ratings.

mod common;

use std::collections::BTreeSet;

use common::{movie, Spec, COMEDY, DRAMA, HORROR};
use movie_match::filter::{
    filter_list, filter_ratings, genres, months, ListFilter, ListSort, RatingGroup, RatingSort,
};
use movie_match::profile::RatedMovie;
use movie_match::scoring::{Breakdown, Ranked};
use movie_match::tmdb::MovieDetails;

/// A ranked film; `unusual` ones have nothing similar among the rated movies.
fn ranked(title: &str, score: u8, date: &str, genres: Vec<u32>, unusual: bool) -> Ranked {
    let rating = f32::from(score) / 10.0;
    Ranked {
        movie: MovieDetails {
            release_date: date.into(),
            ..movie(
                title,
                Spec {
                    genres,
                    ..Spec::default()
                },
            )
        },
        score,
        closest_liked: None,
        closest_disliked: None,
        reasons: Vec::new(),
        breakdown: Breakdown {
            similarity: rating,
            neighbours: if unusual { 0 } else { 20 },
            closest_similarity: if unusual { 0.0 } else { 0.5 },
            track_record: None,
            unreleased: rating,
            audience: None,
            audience_share: 0.0,
            rating,
        },
    }
}

fn list() -> Vec<Ranked> {
    vec![
        ranked("Night Train", 90, "2027-02-10", vec![DRAMA], false),
        ranked("amber", 80, "", vec![COMEDY], false),
        ranked(
            "The Night Shift",
            70,
            "2026-12-25",
            vec![DRAMA, HORROR],
            true,
        ),
        ranked("Zebra", 60, "2027-01-05", vec![COMEDY], false),
    ]
}

/// Each shown film as (place in the whole list, title).
fn shown(filter: ListFilter, sort: ListSort, limit: usize) -> Vec<(usize, String)> {
    filter_list(&list(), &BTreeSet::new(), &filter, sort, limit)
        .into_iter()
        .map(|(place, r)| (place, r.movie.title.clone()))
        .collect()
}

fn places(filter: ListFilter, sort: ListSort) -> Vec<usize> {
    shown(filter, sort, usize::MAX)
        .into_iter()
        .map(|(place, _)| place)
        .collect()
}

#[test]
fn each_filter_narrows_the_list_and_films_keep_their_place() {
    let filter = |change: fn(&mut ListFilter)| {
        let mut filter = ListFilter::default();
        change(&mut filter);
        places(filter, ListSort::BestMatch)
    };
    assert_eq!(filter(|_| {}), [1, 2, 3, 4]);
    assert_eq!(filter(|f| f.title = " NIGHT ".into()), [1, 3]);
    assert_eq!(filter(|f| f.genre = Some(COMEDY)), [2, 4]);
    assert_eq!(filter(|f| f.month = Some("2026-12".into())), [3]);
    assert_eq!(filter(|f| f.min_score = 70), [1, 2, 3], "70 itself counts");
    assert_eq!(filter(|f| f.hide_unusual = true), [1, 2, 4]);
}

#[test]
fn filters_combine() {
    let filter = ListFilter {
        title: "night".into(),
        genre: Some(DRAMA),
        hide_unusual: true,
        ..ListFilter::default()
    };
    assert_eq!(places(filter, ListSort::BestMatch), [1]);
}

#[test]
fn sorting_by_date_puts_undated_films_last_both_ways() {
    let all = ListFilter::default;
    assert_eq!(places(all(), ListSort::EarliestRelease), [3, 4, 1, 2]);
    assert_eq!(places(all(), ListSort::LatestRelease), [1, 4, 3, 2]);
    assert_eq!(places(all(), ListSort::Title), [2, 1, 3, 4], "ignores case");
}

#[test]
fn the_limit_keeps_the_best_matches_whatever_the_order() {
    let top = shown(ListFilter::default(), ListSort::Title, 2);
    assert_eq!(top, [(2, "amber".into()), (1, "Night Train".into())]);
}

#[test]
fn films_not_interested_in_take_no_place_and_show_only_on_their_own() {
    let mut list = list();
    for (id, ranked) in (1..).zip(&mut list) {
        ranked.movie.id = id;
    }
    // 2 is "amber"; 99 isn't in this list.
    let not_interested = BTreeSet::from([2, 99]);
    let shown = |filter: &ListFilter, limit| -> Vec<(usize, u64)> {
        filter_list(&list, &not_interested, filter, ListSort::BestMatch, limit)
            .into_iter()
            .map(|(place, r)| (place, r.movie.id))
            .collect()
    };

    assert_eq!(
        shown(&ListFilter::default(), usize::MAX),
        [(1, 1), (2, 3), (3, 4)]
    );
    assert_eq!(
        shown(&ListFilter::default(), 2),
        [(1, 1), (2, 3)],
        "a hidden film doesn't use up the top 2"
    );
    let hidden = ListFilter {
        not_interested: true,
        ..ListFilter::default()
    };
    assert_eq!(shown(&hidden, usize::MAX), [(1, 2)]);
}

#[test]
fn choices_offer_only_what_the_list_has() {
    let list = list();
    let ids: Vec<u32> = genres(&list).into_iter().map(|(id, _)| id).collect();
    // By name: "Genre 18", "Genre 27", "Genre 35".
    assert_eq!(ids, [DRAMA, HORROR, COMEDY]);
    assert_eq!(months(&list), ["2026-12", "2027-01", "2027-02"]);
}

fn ratings() -> Vec<RatedMovie> {
    [
        ("Dune", Some(2021), 8.0, Some(1)),
        ("Cats", Some(2019), 2.0, None),
        ("arrival", Some(2016), 10.0, Some(3)),
        ("Old Reel", None, 5.0, Some(4)),
        ("Dunkirk", Some(2017), 8.0, Some(5)),
    ]
    .into_iter()
    .map(|(title, year, rating, tmdb_id)| RatedMovie {
        tmdb_id,
        title: Some(title.into()),
        year,
        rating: Some(rating),
    })
    .collect()
}

#[test]
fn ratings_filter_by_group_and_title_giving_their_rows() {
    let rows =
        |title, group| filter_ratings(&ratings(), title, group, RatingSort::Listed, None, |_| None);
    assert_eq!(rows("", RatingGroup::All), [0, 1, 2, 3, 4]);
    assert_eq!(rows("", RatingGroup::Liked), [0, 2, 4]);
    assert_eq!(rows("", RatingGroup::Between), [3]);
    assert_eq!(rows("", RatingGroup::Disliked), [1]);
    assert_eq!(rows("", RatingGroup::Unmatched), [1]);
    assert_eq!(rows("dun ", RatingGroup::Liked), [0, 4]);
}

#[test]
fn ratings_sort_with_ties_in_file_order() {
    let rows = |sort| filter_ratings(&ratings(), "", RatingGroup::All, sort, None, |_| None);
    assert_eq!(rows(RatingSort::Highest), [2, 0, 4, 3, 1]);
    assert_eq!(rows(RatingSort::Lowest), [1, 3, 0, 4, 2]);
    assert_eq!(rows(RatingSort::Title), [2, 1, 0, 4, 3]);
    assert_eq!(rows(RatingSort::Newest), [0, 1, 4, 2, 3], "no year last");
}

#[test]
fn newest_goes_by_release_date_within_a_year() {
    let rated = |title: &str, year, tmdb_id| RatedMovie {
        tmdb_id,
        title: Some(title.into()),
        year,
        rating: Some(8.0),
    };
    let movies = [
        rated("March", Some(2026), Some(1)),
        rated("Unmatched", Some(2026), None),
        rated("October", Some(2026), Some(2)),
        rated("No date on TMDB", Some(2026), Some(3)),
        rated("Last year", Some(2025), Some(4)),
        rated("Id only", None, Some(5)),
    ];
    let date = |id| match id {
        1 => Some("2026-03-20"),
        2 => Some("2026-10-02"),
        3 => Some(""),
        4 => Some("2025-12-31"),
        5 => Some("2026-06-01"),
        _ => None,
    };

    let rows = filter_ratings(
        &movies,
        "",
        RatingGroup::All,
        RatingSort::Newest,
        None,
        date,
    );

    assert_eq!(rows, [2, 5, 0, 1, 3, 4]);
}

#[test]
fn a_row_being_edited_stays_listed_in_its_sorted_place() {
    // Row 1, "Cats", is disliked and doesn't match "dun".
    let rows = filter_ratings(
        &ratings(),
        "dun",
        RatingGroup::Liked,
        RatingSort::Lowest,
        Some(1),
        |_| None,
    );
    assert_eq!(rows, [1, 0, 4]);
}
