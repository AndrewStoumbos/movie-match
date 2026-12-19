//! The website on a folder of its own, with a stand-in TMDB and Letterboxd.

// Each test file uses its own part of this.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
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
use movie_match::tmdb::TmdbClient;
use movie_match_server::web::Services;
use movie_match_server::{app, site, Names, Server};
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

pub const CSV: &str = "Name,Year,Rating\nArrival,2016,5\nCats,2019,1\n";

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

pub async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("address");
    let app = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

pub fn http() -> reqwest::Client {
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

/// The name the website has on the internet in these tests.
pub const PUBLIC: &str = "movies.example.com";

pub const PASSWORD: &str = "correct horse battery";

/// The website on a folder of its own, used by one person. Their requests come straight
/// from home unless sent with [`Site::send`]'s headers.
pub struct Site {
    pub site: Arc<site::Site>,
    pub url: String,
    pub dir: PathBuf,
    /// The signed-in session, if any.
    pub cookie: String,
}

impl Site {
    /// With its owner signed in.
    pub async fn new(name: &str) -> Self {
        Self::with_tmdb(name, tmdb().await).await
    }

    /// Before anyone has an account.
    pub async fn unused(name: &str) -> Self {
        Self::start(Self::folder(name), tmdb().await).await
    }

    /// The website asking the TMDB at `tmdb`, on a new folder.
    pub async fn with_tmdb(name: &str, tmdb: SocketAddr) -> Self {
        let mut site = Self::start(Self::folder(name), tmdb).await;
        site.cookie = site.sign_up("owner").await;
        site
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "movie-match-test-web-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// The website after a restart, with the same files and session.
    pub async fn restarted(mut self) -> Self {
        let (dir, cookie) = (self.dir.clone(), std::mem::take(&mut self.cookie));
        // Its files are still needed.
        std::mem::forget(self);
        let mut site = Self::start(dir, tmdb().await).await;
        site.cookie = cookie;
        site
    }

    async fn start(dir: PathBuf, tmdb: SocketAddr) -> Self {
        let services = Services::new(
            TmdbClient::with_base_url(http(), "key".into(), format!("http://{tmdb}")),
            LetterboxdClient::with_base_url(http(), format!("http://{}", letterboxd().await)),
            Some(dir.join("cache/web")),
        );
        let site = site::Site::new(services, dir.join("data"), 4).expect("accounts");
        let server = Server::new("key".into(), format!("http://{tmdb}"), None).expect("server");
        let names = Names {
            allowed: vec!["movies.example.org".into()],
            public: Some(PUBLIC.into()),
        };
        let addr = serve(app(Arc::new(server), Arc::clone(&site), names)).await;
        Self {
            site,
            url: format!("http://{addr}"),
            dir,
            cookie: String::new(),
        }
    }

    /// Makes an account from home, returning its session's cookie.
    pub async fn sign_up(&self, name: &str) -> String {
        let setup = self.site.setup_code().unwrap_or_default();
        let body = json!({ "name": name, "password": PASSWORD, "setup": setup });
        let answer = self.send("sign-up", &body, &[]).await;
        assert_eq!(answer.status().as_u16(), 200, "{name}");
        cookie(&answer)
    }

    /// A change sent with `headers`, such as another person's cookie.
    pub async fn send(
        &self,
        path: &str,
        body: &Value,
        headers: &[(&str, &str)],
    ) -> reqwest::Response {
        let mut request = http()
            .post(format!("{}/api/{path}", self.url))
            .header("x-movie-match", "1")
            .header("content-type", "application/json")
            .body(body.to_string());
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.send().await.expect("request")
    }

    pub async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.get_as(&self.cookie, path).await
    }

    /// What the person with this session's cookie gets.
    pub async fn get_as(&self, cookie: &str, path: &str) -> (StatusCode, Value) {
        let request = http()
            .get(format!("{}/api/{path}", self.url))
            .header("cookie", cookie);
        read(request.send().await.expect("request")).await
    }

    pub async fn post(&self, path: &str, body: impl Into<reqwest::Body>) -> (StatusCode, Value) {
        let answer = http()
            .post(format!("{}/api/{path}", self.url))
            .header("cookie", &self.cookie)
            .header("x-movie-match", "1")
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await;
        read(answer.expect("request")).await
    }

    pub async fn import(&self, csv: &str) -> String {
        let (status, answer) = self
            .post("import?name=ratings.csv&region=gb", csv.to_string())
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer["message"].as_str().expect("message").to_string()
    }

    /// The state once nothing is running in the background.
    pub async fn settled(&self) -> Value {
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
    pub async fn titles(&self, list: &str) -> Vec<(u64, String)> {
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

    /// One of the owner's files.
    pub fn saved(&self, file: &str) -> Value {
        let path = self.dir.join("data/users/1").join(file);
        let text = std::fs::read_to_string(path).expect("saved file");
        serde_json::from_str(&text).expect("JSON")
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub async fn read(answer: reqwest::Response) -> (StatusCode, Value) {
    let status = StatusCode::from_u16(answer.status().as_u16()).expect("status");
    let text = answer.text().await.expect("body");
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// The session cookie an answer sets, as it's sent back.
pub fn cookie(answer: &reqwest::Response) -> String {
    let set = answer.headers().get("set-cookie").expect("a cookie");
    let set = set.to_str().expect("text");
    set.split(';').next().expect("a value").to_string()
}

pub fn listed(titles: &[(u64, &str)]) -> Vec<(u64, String)> {
    titles.iter().map(|(p, t)| (*p, t.to_string())).collect()
}
