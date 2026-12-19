//! Picking a trailer and the services that have a film, and fetching them against a
//! local stand-in server. The fixtures are from TMDB's API documentation.

mod common;

use common::tmdb::{http, local_client, serve_with};
use movie_match::cache::DiskCache;
use movie_match::fetch::Fetcher;
use movie_match::tmdb::models::{Video, Videos, WatchProviders};
use movie_match::tmdb::{Region, TmdbClient, SERVER_REFUSAL};
use movie_match::watch::{trailer_search_url, watch_page_url, WatchInfo};

const VIDEOS: &str = include_str!("fixtures/movie_videos.json");
const PROVIDERS: &str = include_str!("fixtures/movie_watch_providers.json");

fn documented() -> WatchInfo {
    let videos: Videos = serde_json::from_str(VIDEOS).expect("videos");
    let providers: WatchProviders = serde_json::from_str(PROVIDERS).expect("providers");
    WatchInfo::new(videos, providers)
}

fn region(code: &str) -> Region {
    Region::parse(code).expect("country code")
}

#[test]
fn services_are_listed_per_country_streaming_first() {
    let info = documented();

    let us = info.services(Region::US);
    let ways: Vec<&str> = us.iter().map(|(how, _)| *how).collect();
    assert_eq!(ways, ["Stream", "Rent", "Buy"], "only ways with a service");
    assert_eq!(us[0].1[..3], ["fuboTV", "Hulu", "Paramount Plus"]);

    assert_eq!(
        info.services(region("AE"))[0],
        ("Stream", vec!["Amazon Prime Video"])
    );
    assert!(info.services(region("FR")).is_empty());
}

#[test]
fn services_follow_tmdbs_order_not_the_answers() {
    let providers = r#"{"results":{"US":{
        "ads":[{"provider_name":"Tubi TV","display_priority":9},
               {"provider_name":"Pluto TV","display_priority":2}],
        "free":[{"provider_name":"Kanopy"}]}}}"#;
    let providers: WatchProviders = serde_json::from_str(providers).expect("providers");
    let info = WatchInfo::new(Videos::default(), providers);

    assert_eq!(
        info.services(Region::US),
        [
            ("Free", vec!["Kanopy"]),
            ("Free with ads", vec!["Pluto TV", "Tubi TV"]),
        ]
    );
}

fn video(key: &str, kind: &str, official: bool, published_at: &str) -> Video {
    Video {
        key: key.into(),
        name: key.into(),
        site: "YouTube".into(),
        kind: kind.into(),
        official,
        published_at: published_at.into(),
    }
}

/// The address of the trailer picked from `results`.
fn picked(results: Vec<Video>) -> Option<String> {
    let info = WatchInfo::new(Videos { results }, WatchProviders::default());
    info.trailer.map(|t| t.url)
}

#[test]
fn the_newest_official_trailer_is_picked() {
    let link = |key: &str| Some(format!("https://www.youtube.com/watch?v={key}"));
    assert_eq!(
        documented().trailer.map(|t| t.url),
        link("BdJKm16Co6M"),
        "official beats a newer unofficial one"
    );
    assert_eq!(
        picked(vec![
            video("teaser", "Teaser", true, "2026-12-01"),
            video("first", "Trailer", true, "2026-06-01"),
            video("second", "Trailer", true, "2026-09-01"),
            video("clip", "Clip", true, "2026-12-05"),
        ]),
        link("second")
    );
    assert_eq!(
        picked(vec![video("teaser", "Teaser", false, "")]),
        link("teaser"),
        "a teaser when that's all there is"
    );
}

#[test]
fn only_videos_with_a_safe_youtube_address_count() {
    let vimeo = Video {
        site: "Vimeo".into(),
        ..video("123456", "Trailer", true, "2026-01-01")
    };
    let odd = video("abc&list=x", "Trailer", true, "2026-01-01");
    assert_eq!(
        picked(vec![vimeo, odd, video("", "Trailer", true, "")]),
        None
    );
}

#[test]
fn links_are_encoded_and_name_the_country() {
    assert_eq!(
        trailer_search_url("Mr. & Mrs. Smith", "2005-06-10").as_deref(),
        Some("https://www.youtube.com/results?search_query=Mr.+%26+Mrs.+Smith+2005+trailer")
    );
    assert_eq!(
        trailer_search_url("Untitled", "").as_deref(),
        Some("https://www.youtube.com/results?search_query=Untitled+trailer")
    );
    assert_eq!(
        watch_page_url(550, Region::US),
        "https://www.themoviedb.org/movie/550/watch?locale=US"
    );
}

#[tokio::test]
async fn watch_info_is_fetched_once_then_cached() {
    let dir = std::env::temp_dir().join(format!("movie-match-test-watch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let base = serve_with(|request| {
        let body = if request.starts_with("GET /movie/550/videos?") {
            VIDEOS
        } else if request.starts_with("GET /movie/550/watch/providers?") {
            PROVIDERS
        } else {
            return "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .into();
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    });
    let fetched = Fetcher::new(local_client(base), Some(DiskCache::new(&dir)))
        .watch_info(550)
        .await
        .expect("fetch");
    // Nothing answers here, so this can only come from the cache.
    let offline = local_client("http://127.0.0.1:9".into());
    let cached = Fetcher::new(offline, Some(DiskCache::new(&dir)))
        .watch_info(550)
        .await
        .expect("cached");
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(fetched.trailer, cached.trailer);
    assert_eq!(fetched.services(Region::US), cached.services(Region::US));
    assert!(!cached.services(Region::US).is_empty());
}

#[tokio::test]
async fn an_outdated_server_is_named_as_the_problem() {
    // What servers already running answer: changing the text would break telling them
    // apart from TMDB.
    assert_eq!(SERVER_REFUSAL, "not a request Movie Match makes");
    for (body, outdated) in [
        (SERVER_REFUSAL, true),
        // TMDB's own refusal, passed through by the server, is another problem.
        (r#"{"status_code":45,"status_message":"Suspended"}"#, false),
    ] {
        let base = serve_with(move |_| {
            format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        });
        let client = TmdbClient::via_server_using(http(), &base);
        let err = Fetcher::new(client, None)
            .watch_info(550)
            .await
            .expect_err("refused");
        let text = format!("{err:#}");
        assert_eq!(text.contains("needs updating"), outdated, "{text}");
        assert!(text.contains("403"), "{text}");
    }
}

#[test]
fn a_video_without_a_key_doesnt_lose_the_others() {
    let videos = r#"{"results":[
        {"name":"No key","site":"YouTube","type":"Trailer"},
        {"key":null,"name":null,"site":"YouTube","type":"Trailer"},
        {"key":"good","name":"Good","site":"YouTube","type":"Trailer"}]}"#;
    let videos: Videos = serde_json::from_str(videos).expect("videos");
    assert_eq!(
        picked(videos.results).as_deref(),
        Some("https://www.youtube.com/watch?v=good")
    );
}
