//! The website's API, with a stand-in TMDB and Letterboxd.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use movie_match::catalog::today;
use movie_match::dates::Date;
use movie_match::letterboxd::LetterboxdClient;
use movie_match::store::Store;
use movie_match::tmdb::TmdbClient;
use movie_match_server::web::Web;
use movie_match_server::{app, Server};
use serde_json::{json, Value};

/// Genre ids.
const DRAMA: u32 = 18;
const COMEDY: u32 = 35;

/// The stand-in TMDB's films: id, title, genre, and days from today to its release.
const FILMS: [(u64, &str, u32, i64); 6] = [
    (1, "Arrival", DRAMA, -3000),
    (2, "Cats", COMEDY, -2000),
    (3, "Heat", DRAMA, -9000),
    (10, "Soon a Drama", DRAMA, 30),
    (11, "Soon a Comedy", COMEDY, 60),
    (20, "Just Out", DRAMA, -10),
];

const CSV: &str = "Name,Year,Rating\nArrival,2016,5\nCats,2019,1\n";

fn release_date(days: i64) -> String {
    Date::from_unix_days(today() + days).to_string()
}

fn film(id: u64) -> Option<Value> {
    let (id, title, genre, days) = FILMS.into_iter().find(|film| film.0 == id)?;
    Some(json!({
        "id": id,
        "title": title,
        "release_date": release_date(days),
        "genres": [{ "id": genre, "name": format!("Genre {genre}") }],
        "vote_average": if days < 0 { 7.0 } else { 0.0 },
        "vote_count": if days < 0 { 500 } else { 0 },
    }))
}

fn films(ids: &[u64]) -> Json<Value> {
    let results: Vec<Value> = ids.iter().filter_map(|id| film(*id)).collect();
    Json(json!({ "page": 1, "results": results, "total_pages": 1, "total_results": results.len() }))
}

async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("HTTP client")
}

async fn tmdb() -> SocketAddr {
    let details = |Path(id): Path<u64>| async move {
        film(id).map_or_else(
            || StatusCode::NOT_FOUND.into_response(),
            |film| Json(film).into_response(),
        )
    };
    let discover = |Query(query): Query<Vec<(String, String)>>| async move {
        // Only Recent asks for a least number of votes.
        if query.iter().any(|(name, _)| name == "vote_count.gte") {
            films(&[20])
        } else {
            films(&[10, 11])
        }
    };
    let search = |Query(query): Query<Vec<(String, String)>>| async move {
        let wanted = query
            .iter()
            .find(|(name, _)| name == "query")
            .map(|(_, value)| value.to_lowercase())
            .unwrap_or_default();
        let found: Vec<u64> = FILMS
            .iter()
            .filter(|(_, title, ..)| title.to_lowercase().contains(&wanted))
            .map(|film| film.0)
            .collect();
        films(&found)
    };
    serve(
        Router::new()
            .route("/movie/popular", get(|| async { films(&[1, 2, 3]) }))
            .route("/movie/{id}", get(details))
            .route("/discover/movie", get(discover))
            .route("/search/movie", get(search))
            .route(
                "/movie/{id}/videos",
                get(|| async { Json(json!({ "results": [] })) }),
            )
            .route(
                "/movie/{id}/watch/providers",
                get(|| async {
                    Json(json!({ "results": {
                        "GB": { "flatrate": [{ "provider_name": "BBC iPlayer" }] },
                        "US": { "flatrate": [{ "provider_name": "Hulu" }] },
                    } }))
                }),
            ),
    )
    .await
}

/// A Letterboxd where everyone has just rated Heat.
async fn letterboxd() -> SocketAddr {
    let feed = "<rss xmlns:letterboxd=\"l\" xmlns:tmdb=\"t\"><channel><item>\
        <letterboxd:filmTitle>Heat</letterboxd:filmTitle>\
        <letterboxd:filmYear>1995</letterboxd:filmYear>\
        <letterboxd:memberRating>4.5</letterboxd:memberRating>\
        <tmdb:movieId>3</tmdb:movieId></item></channel></rss>";
    serve(Router::new().route("/{name}/rss/", get(move || async move { feed }))).await
}

/// The website on a folder of its own.
struct Site {
    web: Arc<Web>,
    url: String,
    dir: PathBuf,
}

impl Site {
    async fn new(name: &str) -> Self {
        Self::with_tmdb(name, tmdb().await).await
    }

    /// The website asking the TMDB at `tmdb`, on a new folder.
    async fn with_tmdb(name: &str, tmdb: SocketAddr) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "movie-match-test-web-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Self::start(dir, tmdb).await
    }

    /// The website on `dir`'s files, as after a restart.
    async fn open(dir: PathBuf) -> Self {
        Self::start(dir, tmdb().await).await
    }

    async fn start(dir: PathBuf, tmdb: SocketAddr) -> Self {
        let web = Web::new(
            TmdbClient::with_base_url(http(), "key".into(), format!("http://{tmdb}")),
            LetterboxdClient::with_base_url(http(), format!("http://{}", letterboxd().await)),
            Store::new(dir.join("data")),
            Some(dir.join("cache/web")),
        );
        let server = Server::new("key".into(), format!("http://{tmdb}"), None).expect("server");
        let allowed = vec!["movies.example.org".to_string()];
        let addr = serve(app(Arc::new(server), Arc::clone(&web), allowed)).await;
        Self {
            web,
            url: format!("http://{addr}"),
            dir,
        }
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        let answer = http().get(format!("{}/api/{path}", self.url)).send().await;
        read(answer.expect("request")).await
    }

    async fn post(&self, path: &str, body: impl Into<reqwest::Body>) -> (StatusCode, Value) {
        let answer = http()
            .post(format!("{}/api/{path}", self.url))
            .header("x-movie-match", "1")
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await;
        read(answer.expect("request")).await
    }

    async fn import(&self, csv: &str) -> String {
        let (status, answer) = self
            .post("import?name=ratings.csv&region=gb", csv.to_string())
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer["message"].as_str().expect("message").to_string()
    }

    /// The state once nothing is running in the background.
    async fn settled(&self) -> Value {
        for _ in 0..500 {
            let (_, state) = self.get("state").await;
            if state["job"].is_null() && state["syncing"] == false {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("still ranking");
    }

    /// The titles in a list, as (place, title).
    async fn titles(&self, list: &str) -> Vec<(u64, String)> {
        let (status, answer) = self.get(&format!("lists/{list}")).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer["films"]
            .as_array()
            .expect("films")
            .iter()
            .map(|card| {
                let title = card["film"]["title"].as_str().expect("title");
                (card["place"].as_u64().expect("place"), title.to_string())
            })
            .collect()
    }

    fn saved(&self, file: &str) -> Value {
        let text = std::fs::read_to_string(self.dir.join("data").join(file)).expect("saved file");
        serde_json::from_str(&text).expect("JSON")
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn read(answer: reqwest::Response) -> (StatusCode, Value) {
    let status = StatusCode::from_u16(answer.status().as_u16()).expect("status");
    let text = answer.text().await.expect("body");
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

fn listed(titles: &[(u64, &str)]) -> Vec<(u64, String)> {
    titles.iter().map(|(p, t)| (*p, t.to_string())).collect()
}

#[tokio::test]
async fn importing_ratings_ranks_both_lists() {
    let site = Site::new("import").await;
    assert_eq!(site.get("lists/upcoming").await.1, Value::Null);

    assert_eq!(
        site.import(CSV).await,
        "Imported 2 ratings from ratings.csv."
    );
    let state = site.settled().await;

    assert_eq!(state["error"], Value::Null);
    assert_eq!(state["ranking"]["upcoming"], 2);
    assert_eq!(
        (&state["ratings"]["liked"], &state["ratings"]["disliked"]),
        (&json!(1), &json!(1))
    );
    // Arrival is a 10 and Cats a 2, so the drama comes first.
    assert_eq!(
        site.titles("upcoming").await,
        listed(&[(1, "Soon a Drama"), (2, "Soon a Comedy")])
    );
    assert_eq!(site.titles("recent").await, listed(&[(1, "Just Out")]));
    // The ids found are kept, and the browser's country starts the settings off.
    assert_eq!(site.saved("ratings.json")["movies"][0]["tmdb_id"], 1);
    assert_eq!(state["settings"]["upcoming_region"], "GB");
    assert_eq!(site.get("lists/other").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn lists_are_filtered_and_hidden_films_stay_hidden_after_a_restart() {
    let site = Site::new("filter").await;
    site.import(CSV).await;
    site.settled().await;

    assert_eq!(
        site.titles("upcoming?genre=35").await,
        listed(&[(2, "Soon a Comedy")]),
        "keeps its place in the whole list"
    );
    assert_eq!(
        site.titles("upcoming?sort=latest_release&limit=1").await,
        listed(&[(1, "Soon a Drama")])
    );

    let (status, _) = site
        .post("interest", r#"{"id":10,"interested":false}"#)
        .await;
    assert_eq!(status, StatusCode::OK);
    let dir = site.dir.clone();
    std::mem::forget(site);
    let site = Site::open(dir).await;
    site.web.rank_if_stale();
    site.settled().await;

    assert_eq!(
        site.titles("upcoming").await,
        listed(&[(1, "Soon a Comedy")])
    );
    assert_eq!(
        site.titles("upcoming?not_interested=true").await,
        listed(&[(1, "Soon a Drama")])
    );
    assert_eq!(site.get("lists/upcoming").await.1["hidden"], 1);
}

#[tokio::test]
async fn a_resync_shows_what_changed() {
    let site = Site::new("resync").await;
    site.import(CSV).await;
    site.settled().await;

    assert!(site.import(CSV).await.starts_with("Already up to date"));
    assert_eq!(site.settled().await["resync"], Value::Null);

    let message = site
        .import("Name,Year,Rating\nArrival,2016,1\nHeat,1995,5\n")
        .await;
    assert_eq!(message, "Re-synced: 1 new rating, 1 re-rated, 1 removed.");
    let resync = &site.settled().await["resync"];
    assert_eq!(resync["changes"].as_array().expect("changes").len(), 3);
    assert_eq!(resync["waiting"], false);
    assert!(!resync["upcoming"].as_array().expect("moves").is_empty());

    site.post("resync/dismiss", "{}").await;
    assert_eq!(site.settled().await["resync"], Value::Null);
}

#[tokio::test]
async fn letterboxd_is_synced_after_the_days_ranking() {
    let site = Site::new("sync").await;
    site.import(CSV).await;
    site.settled().await;
    assert_eq!(site.post("sync", "{}").await.0, StatusCode::BAD_REQUEST);

    let settings = json!({ "letterboxd_username": "@me", "upcoming_region": "us" });
    let (status, answer) = site.post("settings", settings.to_string()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    site.settled().await;
    // Already ranked today: nothing to do until tomorrow, or a restart.
    site.web.rank_if_stale();
    assert_eq!(site.settled().await["ratings"]["total"], 2);

    let dir = site.dir.clone();
    std::mem::forget(site);
    let site = Site::open(dir).await;
    site.web.rank_if_stale();
    for _ in 0..500 {
        if site.settled().await["ratings"]["total"] == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let state = site.settled().await;
    assert_eq!(state["ratings"]["total"], 3);
    assert_eq!(state["resync"]["summary"], "1 new rating");
    assert_eq!(site.saved("ratings.json")["movies"][2]["tmdb_id"], 3);
    let (_, answer) = site.post("sync", "{}").await;
    assert_eq!(
        answer["message"],
        "Already up to date: no new ratings on Letterboxd."
    );
}

#[tokio::test]
async fn a_match_is_fixed_only_with_a_real_film_and_the_expected_row() {
    let site = Site::new("match").await;
    site.import(CSV).await;
    site.settled().await;
    let fix = |title: &str, link: Value| {
        let body = json!({ "row": 1, "title": title, "year": 2019, "link": link });
        site.post("match", body.to_string())
    };

    let (status, _) = fix("Cats", json!("https://www.themoviedb.org/tv/3")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a TV link");
    let (status, answer) = fix("Cats", json!("404")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"]
        .as_str()
        .expect("error")
        .contains("no movie with id 404"));
    let (status, _) = fix("Dogs", json!("3")).await;
    assert_eq!(status, StatusCode::CONFLICT, "another rating's row");
    assert_eq!(site.saved("ratings.json")["movies"][1]["tmdb_id"], 2);

    let (status, answer) = fix("Cats", json!("https://www.themoviedb.org/movie/3-heat")).await;
    assert_eq!(
        (status, &answer["message"]),
        (StatusCode::OK, &json!("Matched to Heat."))
    );
    site.settled().await;
    let (_, rows) = site.get("ratings?sort=lowest").await;
    assert_eq!(rows[0]["title"], "Cats");
    assert_eq!(rows[0]["matched"][0], "Heat");
}

#[tokio::test]
async fn films_can_be_searched_explained_and_found_on_services() {
    let site = Site::new("explain").await;
    let (status, _) = site.get("explain/1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no ratings yet");
    site.import(CSV).await;
    site.settled().await;

    let (_, found) = site.get("search?q=heat").await;
    assert_eq!(found[0]["id"], 3);
    let (_, explained) = site.get("explain/1").await;
    assert_eq!(explained["your_rating"], 10.0);
    assert!(explained["explanation"]["breakdown"]["rating"].is_number());
    assert_eq!(site.get("explain/404").await.0, StatusCode::NOT_FOUND);

    let (_, watch) = site.get("watch/3?title=Heat&release_date=1995-12-15").await;
    assert_eq!(watch["services"], json!([["Stream", ["BBC iPlayer"]]]));
    assert!(watch["trailer_search"]
        .as_str()
        .expect("search")
        .contains("Heat+1995+trailer"));
}

#[tokio::test]
async fn bad_settings_and_files_change_nothing() {
    let site = Site::new("bad").await;
    for bad in [
        json!({ "upcoming_region": "USA" }),
        json!({ "upcoming_pages": 0 }),
        json!({ "recent_months": 1000 }),
        json!({ "letterboxd_username": "not a name" }),
    ] {
        let (status, answer) = site.post("settings", bad.to_string()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert!(answer["error"].is_string());
    }
    for bad in ["", "Title,Stars\nArrival,5\n", "Name,Rating\nArrival,9\n"] {
        let (status, _) = site.post("import?name=ratings.csv", bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert!(!site.dir.join("data").exists());
}

#[tokio::test]
async fn the_apps_own_ratings_file_brings_its_matches_along() {
    let site = Site::new("json").await;
    // Matched by hand to another film than a search for the title would find.
    let saved = r#"{"source":"ratings.csv","movies":[
        {"tmdb_id":3,"title":"Arrival","year":2016,"rating":10.0}]}"#;
    let (status, answer) = site.post("import?name=ratings.json", saved).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    site.settled().await;
    assert_eq!(site.saved("ratings.json")["movies"][0]["tmdb_id"], 3);
}

#[tokio::test]
async fn other_websites_cant_change_anything() {
    let site = Site::new("foreign").await;
    site.import(CSV).await;
    site.settled().await;
    // What a form or script on another site can send without this server's consent.
    for path in ["interest", "import?name=ratings.csv", "clear", "sync"] {
        let answer = http()
            .post(format!("{}/api/{path}", site.url))
            .header("content-type", "text/plain")
            .body("Name,Rating\nCats,5\n")
            .send()
            .await
            .expect("request");
        assert_eq!(answer.status().as_u16(), 403, "{path}");
        assert!(answer
            .headers()
            .get("access-control-allow-origin")
            .is_none());
    }
    assert_eq!(site.settled().await["ratings"]["total"], 2);
}

#[tokio::test]
async fn clearing_downloads_leaves_everything_else() {
    let site = Site::new("clear").await;
    site.import(CSV).await;
    site.settled().await;
    let desktop = site.dir.join("cache/tmdb-v2");
    std::fs::create_dir_all(&desktop).expect("create");
    assert!(site.dir.join("cache/web").exists());

    assert_eq!(site.post("clear", "{}").await.0, StatusCode::OK);

    assert!(!site.dir.join("cache/web").exists());
    assert!(desktop.exists(), "the desktop app's answers");
    assert_eq!(site.settled().await["ratings"]["total"], 2);
}

#[tokio::test]
async fn pages_run_only_their_own_scripts() {
    let site = Site::new("pages").await;
    for (path, kind) in [
        ("/", "text/html"),
        ("/app.js", "text/javascript"),
        ("/style.css", "text/css"),
    ] {
        let answer = http()
            .get(format!("{}{path}", site.url))
            .send()
            .await
            .expect("request");
        let header = |name: &str| -> String {
            let value = answer.headers().get(name).expect(name);
            value.to_str().expect("text").to_string()
        };
        assert!(header("content-type").starts_with(kind), "{path}");
        let policy = header("content-security-policy");
        assert!(policy.contains("default-src 'self'") && !policy.contains("unsafe"));
    }
}

#[tokio::test]
async fn a_failed_ranking_is_tried_again_at_the_next_check() {
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&asked);
    let down = serve(Router::new().fallback(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        async { StatusCode::INTERNAL_SERVER_ERROR }
    }))
    .await;
    let site = Site::with_tmdb("retry", down).await;
    site.import(CSV).await;
    assert!(site.settled().await["error"].is_string());
    let before = asked.load(Ordering::SeqCst);

    site.web.rank_if_stale();
    site.settled().await;

    assert!(asked.load(Ordering::SeqCst) > before);
}

#[tokio::test]
async fn a_website_pointing_its_domain_here_is_refused() {
    let site = Site::new("rebinding").await;
    site.import(CSV).await;
    site.settled().await;
    let ask = |method: reqwest::Method, path: &str, host: &str| {
        http()
            .request(method, format!("{}{path}", site.url))
            .header("host", host)
            // What its script could add, the browser taking both for one site.
            .header("x-movie-match", "1")
            .header("content-type", "application/json")
            .body("{}")
            .send()
    };
    let status =
        |answer: reqwest::Result<reqwest::Response>| answer.expect("request").status().as_u16();

    for host in [
        "evil.example",
        "evil.example:8765",
        "EVIL.example.",
        "192.168.1.5.evil.example",
        "localhost.evil.example",
        "minipc.lan.evil.example",
        "localhost@evil.example",
        "evil.example/.local",
        "movies.example.org.evil.example",
        "",
    ] {
        for (method, path) in [
            (reqwest::Method::GET, "/"),
            (reqwest::Method::GET, "/api/state"),
            (reqwest::Method::POST, "/api/clear"),
        ] {
            let answer = status(ask(method, path, host).await);
            // The web server itself answers 400 to a host that isn't one at all.
            assert!(matches!(answer, 400 | 403), "{host} {path}: {answer}");
        }
    }
    assert!(site.dir.join("cache/web").exists(), "nothing was cleared");

    for host in [
        "127.0.0.1:8765",
        "192.168.1.5:8765",
        "[::1]:8765",
        "[fd00::5]",
        "localhost:8765",
        // Another container, or the home network's own names.
        "movie-match-server:8765",
        "minipc.local",
        "minipc.lan:8765",
        "minipc.lan.",
        "minipc.home.arpa",
        "minipc.internal",
        "MiniPC.home",
        "Movies.example.org:443",
    ] {
        for path in ["/", "/api/state"] {
            let answer = status(ask(reqwest::Method::GET, path, host).await);
            assert_eq!(answer, 200, "{host} {path}");
        }
    }
}

#[tokio::test]
async fn the_desktop_app_works_whatever_the_server_is_called() {
    let site = Site::new("names").await;
    let addr: SocketAddr = site.url["http://".len()..].parse().expect("address");
    // A name like a Tailscale one, which the website needs --allowed-host for.
    let name = "minipc.tail1234.ts.net";
    let http = reqwest::Client::builder()
        .no_proxy()
        .resolve(name, addr)
        .build()
        .expect("HTTP client");
    let url = format!("http://{name}:{}", addr.port());

    let client = TmdbClient::via_server_using(http.clone(), &url);
    let film = client.movie_details(1).await.expect("details");
    assert_eq!(film.title, "Arrival");
    let health = http.get(format!("{url}/health")).send().await;
    assert_eq!(health.expect("health").status().as_u16(), 200);

    let page = http.get(&url).send().await.expect("page");
    assert_eq!(page.status().as_u16(), 403);
    let why = page.text().await.expect("text");
    assert!(why.contains(&format!("--allowed-host {name}")), "{why}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_saved_at_once_leave_the_file_as_the_server_has_them() {
    let site = Site::new("settings-race").await;
    for round in 0..20 {
        let saves = (1..=8).map(|pages| {
            let body = json!({ "upcoming_pages": pages, "recent_months": round + 1 });
            site.post("settings", body.to_string())
        });
        for (status, answer) in futures::future::join_all(saves).await {
            assert_eq!(status, StatusCode::OK, "{answer}");
        }
        let (_, state) = site.get("state").await;
        assert_eq!(state["settings"], site.saved("settings.json"));
    }
}
