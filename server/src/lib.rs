//! The Movie Match server: holds the TMDB API key and answers the app's TMDB
//! requests (see `TmdbClient::via_server`), so users never need a key of their own.
//!
//! It forwards only the requests the app makes, adds its key, passes TMDB's answer
//! and status through, and caches successful answers for everyone: the catalog and
//! track records are the same for every user, so one fetch serves them all.

pub mod accounts;
mod codes;
pub mod failure;
mod limit;
pub mod mail;
pub mod site;
pub mod web;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::uri::{Authority, Uri};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::Router;
use failure::Failure;
use movie_match::cache::DiskCache;
use movie_match::catalog::CATALOG_MAX_AGE;
use movie_match::fetch::{DETAILS_MAX_AGE, FILMOGRAPHY_MAX_AGE, WATCH_MAX_AGE};
use movie_match::tmdb::{Region, SERVER_REFUSAL, SERVER_TMDB_PATH};
use serde::{Deserialize, Serialize};

/// The real TMDB API.
pub const TMDB_URL: &str = "https://api.themoviedb.org/3";

/// How long the server waits for TMDB before answering 502.
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Server {
    http: reqwest::Client,
    tmdb_url: String,
    api_key: String,
    cache: Option<DiskCache>,
}

impl Server {
    /// A server that asks `tmdb_url` (normally [`TMDB_URL`]) with `api_key`, caching
    /// answers in `cache` if given.
    pub fn new(
        api_key: String,
        tmdb_url: String,
        cache: Option<DiskCache>,
    ) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(UPSTREAM_TIMEOUT)
            .build()?;
        Ok(Self {
            http,
            tmdb_url,
            api_key,
            cache,
        })
    }
}

/// The names this server goes by, besides those of [`is_known_host`].
#[derive(Debug, Clone, Default)]
pub struct Names {
    /// Other names the website answers to.
    pub allowed: Vec<String>,
    /// The name it has on the internet, behind a proxy that handles HTTPS and says who is
    /// asking in `X-Forwarded-For`.
    pub public: Option<String>,
}

const FORWARDED_FOR: &str = "x-forwarded-for";
const FORWARDED_PROTO: &str = "x-forwarded-proto";
/// The visitor's country, added by Cloudflare: a two-letter code, or `XX` and `T1` when
/// it can't say.
const CLOUDFLARE_COUNTRY: &str = "cf-ipcountry";

impl Names {
    fn is_public(&self, name: &str) -> bool {
        let public = self.public.as_deref();
        public.is_some_and(|public| public.eq_ignore_ascii_case(name))
    }

    /// Whether a request came in from the internet: straight from an address there, or
    /// through the proxy. That always adds the header, so nobody out there can leave it
    /// off, whatever name they ask for. ([`proxy_mistake`] looks for ones that don't.)
    fn is_from_outside(&self, request: &Request) -> bool {
        self.is_public(&host_name(request))
            || request.headers().contains_key(FORWARDED_FOR)
            || sender(request).is_some_and(|address| !is_home_address(address))
    }
}

/// The address a request came straight from: the proxy's, if it came through one.
fn sender(request: &Request) -> Option<IpAddr> {
    let direct = request.extensions().get::<ConnectInfo<SocketAddr>>();
    direct.map(|direct| direct.0.ip().to_canonical())
}

/// Whether an address is this computer's or one only a private network can have.
fn is_home_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => {
            // 100.64.0.0/10 is for networks such as Tailscale.
            let [a, b, ..] = v4.octets();
            let is_shared = a == 100 && b & 0xc0 == 64;
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || is_shared
        }
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

/// Who sent a request.
#[derive(Debug, Clone)]
pub struct Visitor {
    /// Whether they came from the internet, rather than straight from the home network.
    pub outside: bool,
    /// Whether their browser is on HTTPS, as far as the proxy says.
    pub https: bool,
    /// What to count their tries by: their address, or for IPv6 their part of the network,
    /// as one person has countless addresses there. `None` if it isn't known.
    pub address: Option<IpAddr>,
    /// Where they probably are, for showing films in their country's cinemas: as the proxy
    /// says, or else as their browser's language does (`en-GB`). `None` if neither says.
    /// Only ever picks which films to show, so it needn't be true.
    pub country: Option<Region>,
}

impl Visitor {
    fn of(request: &Request, names: &Names) -> Self {
        // The last address is the one the proxy added; anyone can send the others. Only the
        // proxy, at home, is believed: someone reaching the port some other way could
        // otherwise claim a new address with every request, and never be limited.
        let sender = sender(request);
        let forwarded = request.headers().get_all(FORWARDED_FOR).iter().next_back();
        let forwarded = forwarded
            .filter(|_| names.public.is_some() && sender.is_some_and(is_home_address))
            .and_then(|list| list.to_str().ok()?.rsplit(',').next()?.trim().parse().ok());
        let address = forwarded.or(sender);
        let scheme = request.headers().get(FORWARDED_PROTO);
        let header = |name| request.headers().get(name)?.to_str().ok();
        let from_proxy = header(CLOUDFLARE_COUNTRY)
            .filter(|_| names.public.is_some())
            .and_then(Region::parse)
            .filter(|country| country.as_str() != "XX");
        let from_browser = || {
            let first = header(header::ACCEPT_LANGUAGE.as_str())?
                .split([',', ';'])
                .next()?;
            Region::from_locale(first.trim())
        };
        Self {
            country: from_proxy.or_else(from_browser),
            outside: names.is_from_outside(request),
            https: names.is_public(&host_name(request))
                || scheme.is_some_and(|scheme| scheme == "https"),
            address: address.map(|address: IpAddr| match address.to_canonical() {
                IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) >> 64 << 64).into()),
                v4 => v4,
            }),
        }
    }
}

/// Everything the server answers: the desktop app's TMDB requests, and the website, that
/// only under a host from [`is_known_host`] or one of `names`.
pub fn app(server: Arc<Server>, site: Arc<site::Site>, names: Names) -> Router {
    let names = Arc::new(names);
    let site = site::router(site).layer(middleware::from_fn_with_state(
        Arc::clone(&names),
        only_known_hosts,
    ));
    router(server)
        .layer(middleware::from_fn_with_state(names, tmdb_only_from_home))
        .merge(site)
}

/// The name a request was sent to, without the port. Empty if it isn't one.
fn host_name(request: &Request) -> String {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .and_then(|host| host.parse::<Authority>().ok());
    host.map_or_else(String::new, |host| {
        host.host().trim_end_matches('.').to_string()
    })
}

/// Keeps the desktop app's TMDB requests off the internet once the website is on it: they
/// use this server's key, with no sign-in. At home any name will do, as they hold nothing
/// of anyone's and desktop apps may already use this server by any.
async fn tmdb_only_from_home(
    State(names): State<Arc<Names>>,
    request: Request,
    next: Next,
) -> Response {
    let is_tmdb = request.uri().path().starts_with(SERVER_TMDB_PATH);
    if is_tmdb && names.public.is_some() && names.is_from_outside(&request) {
        let why = "The desktop app can use this server only on its home network.";
        return (StatusCode::FORBIDDEN, why).into_response();
    }
    next.run(request).await
}

/// Refuses requests for a host this website isn't known as. Otherwise any other one could
/// point its own domain at this server (DNS rebinding), and browsers would then let its
/// scripts read and change the user's ratings as if they were this website's own. The
/// rest go on with their [`Visitor`].
async fn only_known_hosts(
    State(names): State<Arc<Names>>,
    mut request: Request,
    next: Next,
) -> Response {
    let name = host_name(&request);
    let is_public = names.is_public(&name);
    let is_allowed = || names.allowed.iter().any(|n| n.eq_ignore_ascii_case(&name));
    if !is_known_host(&name) && !is_public && !is_allowed() {
        let why = format!(
            "Movie Match doesn't answer to the name \"{name}\". Open it by its IP address, or \
             start the server with --allowed-host {name} if the name is yours."
        );
        return (StatusCode::FORBIDDEN, why).into_response();
    }
    let scheme = request.headers().get(FORWARDED_PROTO);
    if is_public && scheme.is_some_and(|scheme| scheme == "http") {
        // Never a password over a connection others can read.
        let path = request.uri().path_and_query().map_or("/", |p| p.as_str());
        return Redirect::permanent(&format!("https://{name}{path}")).into_response();
    }
    if let Some(why) = proxy_mistake(&request, &name, is_public) {
        return Failure(StatusCode::FORBIDDEN, why.into()).into_response();
    }
    let visitor = Visitor::of(&request, &names);
    request.extensions_mut().insert(visitor);
    request.extensions_mut().insert(Arc::clone(&names));
    let mut answer = next.run(request).await;
    if is_public {
        answer.headers_mut().insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    answer
}

/// What's wrong if a request came through a proxy that hides who is asking, as some do
/// unless told otherwise. Everyone on the internet would pass for someone at home, so the
/// website stays shut until it's put right.
fn proxy_mistake(request: &Request, name: &str, is_public: bool) -> Option<&'static str> {
    if is_public && !request.headers().contains_key(FORWARDED_FOR) {
        return Some(
            "The proxy in front of this site has to add the X-Forwarded-For header. See \
             \"On the internet\" in Movie Match's README.",
        );
    }
    // Browsers say which site a change comes from: the name in their address bar.
    let origin = request.headers().get(header::ORIGIN)?.to_str().ok()?;
    let origin = origin.parse::<Uri>().ok()?;
    let asked = origin.host()?.trim_end_matches('.');
    (!asked.eq_ignore_ascii_case(name)).then_some(
        "This came from another site, or through a proxy that has to pass on the Host \
         header. See \"On the internet\" in Movie Match's README.",
    )
}

/// Endings that home networks use for their own devices and no website can have: the
/// first three are reserved for that, and the others don't exist on the internet.
const HOME_ENDINGS: [&str; 5] = [".local", ".home.arpa", ".internal", ".lan", ".home"];

/// Whether `host` (without a port) can't be another website's: an IP address, which no
/// DNS answer is involved in, a single word such as `localhost`, or a name with one of
/// [`HOME_ENDINGS`].
fn is_known_host(host: &str) -> bool {
    let address = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let name = host.to_ascii_lowercase();
    address.parse::<IpAddr>().is_ok()
        || (!name.is_empty() && !name.contains('.'))
        || HOME_ENDINGS.iter().any(|ending| name.ends_with(ending))
}

/// The desktop app's TMDB requests, and `/health`.
pub fn router(server: Arc<Server>) -> Router {
    Router::new()
        .route(&format!("{SERVER_TMDB_PATH}/{{*path}}"), get(tmdb))
        .route("/health", get(|| async { "ok" }))
        .with_state(server)
}

/// A query parameter the app sends: its name, and its value when that's always
/// the same.
type Param = (&'static str, Option<&'static str>);

const POPULAR: &[Param] = &[("page", None)];
const DISCOVER: &[Param] = &[
    ("sort_by", Some("popularity.desc")),
    ("include_adult", Some("false")),
    ("include_video", Some("false")),
    ("page", None),
    ("vote_count.gte", None),
    ("primary_release_date.gte", None),
    ("primary_release_date.lte", None),
    ("region", None),
    ("with_release_type", Some("2|3")),
    ("release_date.gte", None),
    ("release_date.lte", None),
];
const SEARCH: &[Param] = &[("query", None), ("primary_release_year", None)];
const DETAILS: &[Param] = &[("append_to_response", Some("keywords,credits"))];

/// How long TMDB's answer to `path` with `params` is reused, or `None` for a request
/// the app never makes: another path, a parameter `TmdbClient` doesn't send (an API
/// key included), a repeated one, or a fixed one with another value. Refusing those
/// keeps the server from serving the rest of TMDB's API on its key, and from caching
/// endless variants of one request.
pub fn allowed(path: &str, params: &[(String, String)]) -> Option<Duration> {
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (max_age, known) = match parts.as_slice() {
        ["movie", "popular"] => (CATALOG_MAX_AGE, POPULAR),
        ["discover", "movie"] => (CATALOG_MAX_AGE, DISCOVER),
        ["search", "movie"] => (CATALOG_MAX_AGE, SEARCH),
        ["movie", id] if number(id) => (DETAILS_MAX_AGE, DETAILS),
        ["movie", id, "videos"] | ["movie", id, "watch", "providers"] if number(id) => {
            (WATCH_MAX_AGE, &[][..])
        }
        ["person", id, "movie_credits"] if number(id) => (FILMOGRAPHY_MAX_AGE, &[][..]),
        _ => return None,
    };
    let all_known = params.iter().enumerate().all(|(i, (name, value))| {
        let once = !params[..i].iter().any(|(earlier, _)| earlier == name);
        let fits = known
            .iter()
            .any(|(k, fixed)| k == name && fixed.is_none_or(|f| f == value));
        once && fits
    });
    all_known.then_some(max_age)
}

/// A cached answer, with the exact request it answers, so a hash collision between
/// two requests is a miss rather than one user's answer served for another's.
#[derive(Serialize, Deserialize)]
struct Cached {
    path: String,
    params: Vec<(String, String)>,
    body: String,
}

async fn tmdb(
    State(server): State<Arc<Server>>,
    Path(path): Path<String>,
    Query(query): Query<Vec<(String, String)>>,
) -> Response {
    let path = format!("/{path}");
    let mut params = query;
    // 403, not 404: the app reads a 404 as "TMDB has no such movie", which would
    // hide a client and server that disagree about what's allowed.
    let Some(max_age) = allowed(&path, &params) else {
        return (StatusCode::FORBIDDEN, SERVER_REFUSAL).into_response();
    };
    // In a fixed order so equal requests share one cache entry.
    params.sort();
    // Hashed from the JSON form, which escapes every name and value, so different
    // requests can't run together into the same text.
    let request = serde_json::to_string(&(&path, &params)).unwrap_or_default();
    let key = format!("tmdb-v2/{:016x}", fnv1a(&request));
    if let Some(cached) = server
        .cache
        .as_ref()
        .and_then(|c| c.get::<Cached>(&key, max_age))
        .filter(|c| c.path == path && c.params == params)
    {
        return json(cached.body);
    }

    let answer = server
        .http
        .get(format!("{}{path}", server.tmdb_url))
        .query(&[("api_key", server.api_key.as_str())])
        .query(&params)
        .send()
        .await
        .map_err(reqwest::Error::without_url);
    let answer = match answer {
        Ok(answer) => answer,
        Err(err) => {
            eprintln!("warning: TMDB request to {path} failed: {err}");
            return (StatusCode::BAD_GATEWAY, "TMDB request failed").into_response();
        }
    };
    let status = answer.status().as_u16();
    let body = match answer.text().await {
        Ok(body) => body,
        Err(err) => {
            eprintln!(
                "warning: TMDB answer from {path} failed: {}",
                err.without_url()
            );
            return (StatusCode::BAD_GATEWAY, "TMDB answer failed").into_response();
        }
    };
    if status != 200 {
        // Passed through unchanged, so the app sees TMDB's 404s and rate limits.
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
        return (status, body).into_response();
    }
    if let Some(cache) = &server.cache {
        cache.put_or_warn(
            &key,
            &Cached {
                path,
                params,
                body: body.clone(),
            },
        );
    }
    json(body)
}

fn json(body: String) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

/// 64-bit FNV-1a: a stable hash for cache file names (std's hasher may change
/// between Rust releases).
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visitor(from: &str) -> Visitor {
        let from: IpAddr = from.parse().expect("address");
        let request = Request::builder()
            .header("host", "192.168.1.5:8765")
            .extension(ConnectInfo(SocketAddr::new(from, 5000)))
            .body(axum::body::Body::empty())
            .expect("request");
        Visitor::of(&request, &Names::default())
    }

    #[test]
    fn only_private_addresses_are_home() {
        for home in [
            "127.0.0.1",
            "192.168.1.20",
            "172.18.0.1",
            "100.72.34.29",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:10.0.0.2",
        ] {
            assert!(!visitor(home).outside, "{home}");
        }
        // Such as through a port the router forwards.
        for outside in [
            "203.0.113.9",
            "100.128.0.1",
            "2001:db8::1",
            "::ffff:8.8.8.8",
        ] {
            assert!(visitor(outside).outside, "{outside}");
        }
    }

    #[test]
    fn only_a_proxy_at_home_says_who_a_visitor_is() {
        let address = |from: &str| {
            let from: IpAddr = from.parse().expect("address");
            let request = Request::builder()
                .header("host", "movies.example.org")
                .header(FORWARDED_FOR, "10.0.0.9, 198.51.100.7")
                .extension(ConnectInfo(SocketAddr::new(from, 5000)))
                .body(axum::body::Body::empty())
                .expect("request");
            let names = Names {
                allowed: vec![],
                public: Some("movies.example.org".into()),
            };
            Visitor::of(&request, &names).address.map(|a| a.to_string())
        };
        let the_visitor = Some("198.51.100.7".to_string());
        assert_eq!(address("172.18.0.1"), the_visitor, "the proxy, in Docker");
        assert_eq!(
            address("127.0.0.1"),
            the_visitor,
            "the proxy, on this computer"
        );
        assert_eq!(
            address("203.0.113.5"),
            Some("203.0.113.5".to_string()),
            "someone reaching the port without the proxy"
        );
    }

    #[test]
    fn a_visitors_country_comes_from_cloudflare_then_their_browser() {
        let country = |public: bool, headers: &[(&str, &str)]| {
            let mut request = Request::builder().header("host", "movies.example.org");
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            let request = request.body(axum::body::Body::empty()).expect("request");
            let names = Names {
                allowed: vec![],
                public: public.then(|| "movies.example.org".into()),
            };
            Visitor::of(&request, &names)
                .country
                .map(|c| c.as_str().to_string())
        };
        let browser = ("accept-language", "en-GB,en;q=0.9,fr;q=0.8");
        let some = |code: &str| Some(code.to_string());
        assert_eq!(
            country(true, &[("cf-ipcountry", "fr"), browser]),
            some("FR")
        );
        assert_eq!(
            country(true, &[("cf-ipcountry", "XX"), browser]),
            some("GB")
        );
        assert_eq!(
            country(true, &[("cf-ipcountry", "T1"), browser]),
            some("GB")
        );
        // Without a proxy, nobody adds the header, so it's whatever the sender likes.
        assert_eq!(
            country(false, &[("cf-ipcountry", "FR"), browser]),
            some("GB")
        );
        assert_eq!(country(true, &[("accept-language", "en;q=1, de-DE")]), None);
        assert_eq!(country(true, &[]), None);
    }
}
