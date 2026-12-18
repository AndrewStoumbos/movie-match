//! Recent ratings from a Letterboxd RSS feed: parsing, usernames, applying them to
//! saved ratings, and fetching against a local stand-in server.

mod common;

use common::tmdb::{http, serve_once};
use movie_match::letterboxd::{parse_feed, parse_username, LetterboxdClient};
use movie_match::profile::RatedMovie;
use movie_match::resync::{update, RatingChange};

const FEED: &str = include_str!("fixtures/letterboxd_rss.xml");

fn film(title: &str, year: u16, rating: f32, tmdb_id: Option<u64>) -> RatedMovie {
    RatedMovie {
        tmdb_id,
        title: Some(title.to_string()),
        year: Some(year),
        rating: Some(rating),
    }
}

#[test]
fn the_feed_gives_rated_films_newest_first_with_tmdb_ids() {
    let movies = parse_feed(FEED).expect("parse");

    // Dune has no rating and the list isn't a film; Past Lives' older log is skipped.
    assert_eq!(
        movies,
        [
            film("Past Lives", 2023, 9.0, Some(666277)),
            film("Mr. & Mrs. Smith", 2005, 6.0, Some(787)),
        ]
    );
}

#[test]
fn a_feed_with_no_entries_is_empty_and_broken_xml_is_an_error() {
    let empty = r#"<rss version="2.0"><channel><title>New member</title></channel></rss>"#;
    assert!(parse_feed(empty).expect("parse").is_empty());
    assert!(parse_feed("<rss><channel><item></channel>").is_err());
}

#[test]
fn usernames_come_from_names_handles_and_profile_links() {
    for (text, name) in [
        ("testmember", "testmember"),
        ("  @test_member ", "test_member"),
        ("https://letterboxd.com/testmember/", "testmember"),
        ("letterboxd.com/testmember/films/", "testmember"),
    ] {
        assert_eq!(parse_username(text).as_deref(), Some(name), "{text}");
    }
    for bad in ["", "two words", "https://letterboxd.com/", "a/../b?x=1"] {
        assert_eq!(parse_username(bad), None, "{bad}");
    }
}

#[test]
fn recent_ratings_update_and_add_but_never_remove() {
    let saved = vec![
        // From the CSV: matched to TMDB on an earlier run.
        film("Past Lives", 2023, 6.0, Some(666277)),
        film("Arrival", 2016, 10.0, Some(329865)),
        // Never matched yet: found by title and year, and given the feed's id.
        film("Mr. & Mrs. Smith", 2005, 6.0, None),
    ];
    let recent = vec![
        film("Past Lives", 2023, 9.0, Some(666277)),
        film("Mr. & Mrs. Smith", 2005, 6.0, Some(787)),
        film("Aftersun", 2022, 9.0, Some(965150)),
    ];

    let (movies, changes) = update(&saved, recent);

    assert_eq!(
        movies,
        [
            film("Past Lives", 2023, 9.0, Some(666277)),
            film("Arrival", 2016, 10.0, Some(329865)),
            film("Mr. & Mrs. Smith", 2005, 6.0, Some(787)),
            film("Aftersun", 2022, 9.0, Some(965150)),
        ],
        "rows stay in place; Arrival isn't in the feed but stays"
    );
    assert_eq!(
        changes,
        [
            RatingChange {
                title: "Past Lives".into(),
                year: Some(2023),
                before: Some(6.0),
                after: Some(9.0),
            },
            RatingChange {
                title: "Aftersun".into(),
                year: Some(2022),
                before: None,
                after: Some(9.0),
            },
        ]
    );
}

#[test]
fn a_fixed_tmdb_id_is_kept_when_the_feed_disagrees() {
    let saved = vec![film("Dune", 2021, 8.0, Some(438631))];
    let (movies, changes) = update(&saved, vec![film("Dune", 2021, 8.0, Some(841))]);

    assert_eq!(movies, saved, "matched by title; the saved id stays");
    assert!(changes.is_empty());
}

#[tokio::test]
async fn the_client_reads_a_members_feed() {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{FEED}",
        FEED.len()
    );
    let client = LetterboxdClient::with_base_url(http(), serve_once(response));

    let movies = client
        .recent_ratings("letterboxd.com/testmember")
        .await
        .expect("fetch");

    assert_eq!(movies.len(), 2);
}

#[tokio::test]
async fn an_unknown_member_is_a_clear_error() {
    let client = LetterboxdClient::with_base_url(
        http(),
        serve_once("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
    );

    let err = client.recent_ratings("nobody_here").await.expect_err("404");

    assert!(
        format!("{err:#}").contains("no member called \"nobody_here\""),
        "{err:#}"
    );
}

#[test]
fn same_titled_films_in_the_feed_land_on_their_own_rows() {
    let saved = vec![
        film("Brothers", 2009, 7.0, None),
        film("Brothers", 2009, 5.0, None),
    ];
    let recent = vec![
        film("Brothers", 2009, 8.0, Some(7445)),
        film("Brothers", 2009, 5.0, Some(999001)),
    ];

    let (movies, changes) = update(&saved, recent);

    assert_eq!(
        movies,
        [
            film("Brothers", 2009, 8.0, Some(7445)),
            film("Brothers", 2009, 5.0, Some(999001)),
        ]
    );
    assert_eq!(changes.len(), 1, "only the first was re-rated");
}

#[test]
fn an_id_from_the_feed_alone_changes_the_ratings_but_isnt_a_rating_change() {
    let saved = vec![film("Obscure Title", 1971, 8.0, None)];

    let (movies, changes) = update(&saved, vec![film("Obscure Title", 1971, 8.0, Some(12345))]);

    assert!(changes.is_empty());
    assert_ne!(
        movies, saved,
        "the app saves ratings that differ from the saved ones"
    );
    assert_eq!(movies[0].tmdb_id, Some(12345));
}
