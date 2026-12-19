//! TMDB movie ids from what people paste.

use movie_match::tmdb::parse_movie_id;

#[test]
fn tmdb_ids_come_from_links_or_numbers() {
    assert_eq!(parse_movie_id("603"), Some(603));
    assert_eq!(
        parse_movie_id("https://www.themoviedb.org/movie/603-the-matrix"),
        Some(603)
    );
    assert_eq!(parse_movie_id(" 27205 "), Some(27205));
    assert_eq!(parse_movie_id("the matrix"), None);
    assert_eq!(parse_movie_id("0"), None);
}

#[test]
fn non_movie_links_and_stray_text_are_rejected() {
    // A TV show's id would point at an unrelated movie.
    assert_eq!(parse_movie_id("https://www.themoviedb.org/tv/1399"), None);
    assert_eq!(
        parse_movie_id("https://www.themoviedb.org/person/287"),
        None
    );
    assert_eq!(parse_movie_id("603abc"), None);
    assert_eq!(parse_movie_id(""), None);
}
