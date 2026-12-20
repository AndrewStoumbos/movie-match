//! One person's part of the website, with a stand-in TMDB and Letterboxd.

mod common;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::Query;
use axum::http::StatusCode;
use axum::routing::get;
use axum::Router;
use common::{from_internet, http, listed, read, serve, Site, CSV};
use movie_match::catalog::today;
use movie_match::dates::Date;
use movie_match::tmdb::TmdbClient;
use serde_json::{json, Value};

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
    let site = site.restarted().await;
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
    site.site.rank_if_stale();
    assert_eq!(site.settled().await["ratings"]["total"], 2);

    let site = site.restarted().await;
    site.site.rank_if_stale();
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
    assert!(!site.dir.join("data/users").exists());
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

    site.site.rank_if_stale();
    site.settled().await;

    assert!(asked.load(Ordering::SeqCst) > before);
}

/// A site whose TMDB gives `answer` to every list, and how often it was asked.
async fn site_listing(name: &str, status: StatusCode, answer: Value) -> (Site, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&asked);
    let tmdb = serve(Router::new().fallback(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        let answer = answer.clone();
        async move { (status, axum::Json(answer)) }
    }))
    .await;
    (Site::with_tmdb(name, tmdb).await, asked)
}

#[tokio::test]
async fn visitors_see_films_in_cinemas_from_a_single_lookup() {
    let films = json!({ "page": 1, "total_pages": 1, "results": [
        { "id": 1, "title": "Later", "release_date": "2030-02-01", "poster_path": "/b.jpg" },
        { "id": 2, "title": "No poster", "release_date": "2030-01-15", "poster_path": null },
        { "id": 3, "title": "Sooner", "release_date": "2030-01-01", "poster_path": "/a.jpg" },
    ] });
    let (site, asked) = site_listing("soon", StatusCode::OK, films).await;

    let visit = || site.get_as("", "in-cinemas");
    let (first, second, third) = tokio::join!(visit(), visit(), visit());

    let expected = json!([
        { "id": 3, "title": "Sooner", "release_date": "2030-01-01", "poster": "https://image.tmdb.org/t/p/w342/a.jpg", "score": null },
        { "id": 1, "title": "Later", "release_date": "2030-02-01", "poster": "https://image.tmdb.org/t/p/w342/b.jpg", "score": null },
    ]);
    assert_eq!(first, (StatusCode::OK, expected));
    assert_eq!(second, first);
    assert_eq!(third, first);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn visitors_arent_shown_films_that_are_out_but_nobody_has_seen() {
    let film = |title: &str, release_date: &str, votes: Value| json!({ "id": 1, "title": title, "release_date": release_date, "poster_path": "/a.jpg", "vote_count": votes });
    let today = Date::from_unix_days(today()).to_string();
    let films = json!({ "page": 1, "total_pages": 1, "results": [
        film("Unseen", "2020-01-01", json!(0)),
        film("Barely seen", "2020-01-01", json!(9)),
        film("No count", "2020-01-01", Value::Null),
        film("Unseen, out today", &today, json!(0)),
        film("Seen", "2020-01-01", json!(10)),
        film("Seen, out today", &today, json!(10)),
        film("Not out yet", "2030-01-01", json!(0)),
    ] });
    let (site, _) = site_listing("unseen", StatusCode::OK, films).await;

    let (_, films) = site.get_as("", "in-cinemas").await;
    let films = films.as_array().expect("films").iter();
    let titles: Vec<_> = films.filter_map(|film| film["title"].as_str()).collect();
    assert_eq!(titles, ["Seen", "Seen, out today", "Not out yet"]);
}

#[tokio::test]
async fn the_homepage_scores_the_films_for_whoever_is_signed_in() {
    let site = Site::new("scored").await;
    let path = "in-cinemas/scored";
    assert_eq!(
        site.get_as("", path).await.0,
        StatusCode::UNAUTHORIZED,
        "visitors have no scores"
    );
    assert_eq!(site.get(path).await, (StatusCode::OK, json!([])));
    site.import(CSV).await;
    site.settled().await;

    let (_, films) = site.get(path).await;
    let titles = |films: &Value| -> Vec<String> {
        let films = films.as_array().expect("films").iter();
        films.map(|film| film["title"].to_string()).collect()
    };
    assert_eq!(
        titles(&films),
        ["\"Just Out\"", "\"Soon a Drama\"", "\"Soon a Comedy\""]
    );
    let upcoming = site.get("lists/upcoming").await.1;
    assert_eq!(films[1]["score"], upcoming["films"][0]["score"]);

    site.post("interest", r#"{"id":10,"interested":false}"#)
        .await;
    let (_, films) = site.get(path).await;
    assert_eq!(titles(&films), ["\"Just Out\"", "\"Soon a Comedy\""]);
}

#[tokio::test]
async fn visitors_get_scores_from_their_letterboxd_without_an_account() {
    let site = Site::unused("preview").await;
    let site = &site;
    let preview = |name: &str| {
        let body = json!({ "username": name });
        async move { read(site.send("preview", &body, &[]).await).await }
    };

    let (status, found) = preview("@fan").await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["username"], "fan");
    assert_eq!(found["ratings"], 3);
    let films = found["films"].as_array().expect("films");
    let titles: Vec<_> = films
        .iter()
        .filter_map(|film| film["title"].as_str())
        .collect();
    assert_eq!(titles, ["Just Out", "Soon a Drama", "Soon a Comedy"]);
    assert!(films.iter().all(|film| film["score"].is_u64()), "{found}");
    assert!(
        site.site.setup_code().is_some(),
        "no account was made for them"
    );

    assert_eq!(preview("not a name").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(preview("nobody").await.0, StatusCode::BAD_GATEWAY);
    let (status, too_few) = preview("me").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(too_few["error"]
        .as_str()
        .is_some_and(|why| why.contains("and me has 1.")));

    // Scores found lately cost nothing, so they never run out.
    for _ in 0..20 {
        assert_eq!(preview("FAN").await, (StatusCode::OK, found.clone()));
    }
    // Every other look is a ranking, and only a few are allowed.
    for _ in 0..7 {
        assert_eq!(preview("me").await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(preview("me").await.0, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn names_that_cant_be_scored_dont_use_up_everyones_previews() {
    let site = Site::unused("preview-junk").await;
    let body = |name: &str| json!({ "username": name });
    // More than the site takes in a day, each with too few ratings to score.
    for visitor in 0..30 {
        let from = format!("198.51.100.{visitor}");
        for _ in 0..10 {
            let answer = site
                .send("preview", &body("me"), &from_internet(&from))
                .await;
            assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
        }
    }
    let answer = site
        .send("preview", &body("fan"), &from_internet("203.0.113.1"))
        .await;
    assert_eq!(answer.status(), StatusCode::OK);
}

#[tokio::test]
async fn visitors_see_films_in_their_own_countrys_cinemas() {
    // Six British films, one French one, and two American ones.
    let listed = |Query(query): Query<Vec<(String, String)>>| async move {
        let region = query.iter().find(|(name, _)| name == "region");
        let (prefix, count) = match region.map(|(_, value)| value.as_str()) {
            Some("GB") => ("British", 6),
            Some("FR") => ("French", 1),
            _ => ("American", 2),
        };
        let films: Vec<Value> = (1..=count)
            .map(|id| json!({ "id": id, "title": format!("{prefix} {id}"), "release_date": "2030-01-01", "poster_path": "/a.jpg" }))
            .collect();
        axum::Json(json!({ "page": 1, "total_pages": 1, "results": films }))
    };
    let tmdb = serve(Router::new().route("/discover/movie", get(listed))).await;
    let site = Site::with_tmdb("countries", tmdb).await;

    let first_title = |language: &'static str| {
        let request = http()
            .get(format!("{}/api/in-cinemas", site.url))
            .header("accept-language", language);
        async move {
            let (_, films) = read(request.send().await.expect("request")).await;
            films[0]["title"].as_str().unwrap_or_default().to_string()
        }
    };
    assert_eq!(first_title("en-GB,en;q=0.9").await, "British 1");
    assert_eq!(first_title("en").await, "American 1", "no country");
    assert_eq!(
        first_title("fr-FR").await,
        "American 1",
        "too few French films"
    );
}

#[tokio::test]
async fn visitors_dont_set_off_lookups_while_tmdb_is_failing() {
    let down = StatusCode::INTERNAL_SERVER_ERROR;
    let (site, asked) = site_listing("soon-down", down, Value::Null).await;
    let nothing = (StatusCode::OK, json!([]));
    assert_eq!(site.get_as("", "in-cinemas").await, nothing);
    let after_one = asked.load(Ordering::SeqCst);
    assert_eq!(site.get_as("", "in-cinemas").await, nothing);
    assert_eq!(asked.load(Ordering::SeqCst), after_one);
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
            .header("cookie", &site.cookie)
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
    // Within what one person may do in a minute.
    for round in 0..6 {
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
