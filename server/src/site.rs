//! The website: its pages, signing up and in, and whose library each request is for. The
//! libraries themselves are in [`crate::web`].

use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::Context;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use movie_match::store::{Store, FILES};
use serde::{Deserialize, Serialize};

use crate::accounts::{new_setup_code, Accounts, Listed, Member, SESSION_SECS};
use crate::failure::Failure;
use crate::limit::Limiter;
use crate::web::{self, done, Answer, Done, Services, Web};
use crate::{Names, Visitor};

/// How often the server checks whether today's lists still need ranking.
const FRESHNESS_CHECK: Duration = Duration::from_secs(60 * 60);

/// Days an account is still ranked every day after it was last used. Later, its lists are
/// ranked when its owner is back.
const KEEP_RANKING_DAYS: u64 = 14;

/// Wrong passwords allowed per address, and per account from the internet as a whole.
const TRIES_PER_ADDRESS: (u32, Duration) = (10, Duration::from_secs(15 * 60));
const TRIES_PER_ACCOUNT: (u32, Duration) = (50, Duration::from_secs(60 * 60));

/// New accounts allowed per address.
const SIGN_UPS_PER_ADDRESS: (u32, Duration) = (5, Duration::from_secs(24 * 60 * 60));

/// The largest body of a request from someone not signed in.
const MAX_FORM: usize = 4 * 1024;

const SESSION_COOKIE: &str = "movie_match_session";

/// The header the pages send with every change. Another website's page can't add it to
/// a request without the browser asking this server first, which it never allows, so
/// no other site can change anything here through the user's browser. That holds only
/// because [`crate::app`] refuses sites posing as this one.
const CHANGE_HEADER: HeaderName = HeaderName::from_static("x-movie-match");

pub struct Site {
    services: Arc<Services>,
    accounts: Accounts,
    /// Holds `accounts.json`, and each account's files under `users/<id>`.
    dir: PathBuf,
    most_accounts: usize,
    /// Asked for with the first account (see [`Site::setup_code`]).
    setup_code: String,
    /// The libraries in use, by account.
    open: Mutex<HashMap<u64, Arc<Web>>>,
    tries_by_address: Limiter<Option<IpAddr>>,
    tries_by_account: Limiter<String>,
    sign_ups: Limiter<Option<IpAddr>>,
}

impl Site {
    /// The website for the accounts in `dir`, taking on up to `most_accounts`.
    pub fn new(
        services: Arc<Services>,
        dir: PathBuf,
        most_accounts: usize,
    ) -> anyhow::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            services,
            accounts: Accounts::open(&dir)?,
            dir,
            most_accounts,
            setup_code: new_setup_code(),
            open: Mutex::default(),
            tries_by_address: Limiter::new(TRIES_PER_ADDRESS.0, TRIES_PER_ADDRESS.1),
            tries_by_account: Limiter::new(TRIES_PER_ACCOUNT.0, TRIES_PER_ACCOUNT.1),
            sign_ups: Limiter::new(SIGN_UPS_PER_ADDRESS.0, SIGN_UPS_PER_ADDRESS.1),
        }))
    }

    /// The code to make the first account with, until there is one. Only someone who can
    /// read the server's log gets it: otherwise a stranger could get here first, and own
    /// the site and the ratings already on it.
    pub fn setup_code(&self) -> Option<&str> {
        self.accounts.is_empty().then_some(&self.setup_code)
    }

    /// Ranks and syncs from Letterboxd at the start of every day, and when the server
    /// starts, so the lists are ready when the pages are opened. Never returns.
    pub async fn keep_fresh(self: Arc<Self>) {
        loop {
            self.rank_if_stale();
            tokio::time::sleep(FRESHNESS_CHECK).await;
        }
    }

    /// Ranks every library in use not ranked today, and lets go of the others.
    pub fn rank_if_stale(&self) {
        let active = self.accounts.active(KEEP_RANKING_DAYS);
        // Not ones a request or ranking still holds: opened again meanwhile, there'd be
        // two of the same library.
        self.open()
            .retain(|id, web| active.contains(id) || Arc::strong_count(web) > 1);
        for id in active {
            if let Some(web) = self.web(id) {
                web.rank_if_stale();
            }
        }
    }

    /// Account `id`'s library, or `None` if there's no such account (any more).
    fn web(&self, id: u64) -> Option<Arc<Web>> {
        let mut open = self.open();
        if let Some(web) = open.get(&id) {
            return Some(Arc::clone(web));
        }
        // Looked up while holding `open`, so a deleted account can't come back.
        if !self.accounts.exists(id) {
            return None;
        }
        let web = Web::new(Arc::clone(&self.services), Store::new(self.folder(id)));
        web.rank_if_stale();
        open.insert(id, Arc::clone(&web));
        Some(web)
    }

    fn open(&self) -> MutexGuard<'_, HashMap<u64, Arc<Web>>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn folder(&self, id: u64) -> PathBuf {
        self.dir.join("users").join(id.to_string())
    }

    /// Moves the library from before there were accounts to the owner's.
    fn adopt_old_library(&self, id: u64) -> anyhow::Result<()> {
        let folder = self.folder(id);
        for name in FILES {
            let old = self.dir.join(name);
            if old.exists() {
                std::fs::create_dir_all(&folder)
                    .with_context(|| format!("could not create {}", folder.display()))?;
                std::fs::rename(&old, folder.join(name))
                    .with_context(|| format!("could not move {}", old.display()))?;
            }
        }
        Ok(())
    }

    /// Runs `check`, a password check, unless `visitor` has had too many wrong ones, or
    /// `account` has, if given. A right one doesn't count.
    async fn guarded<T>(
        &self,
        visitor: &Visitor,
        account: Option<&str>,
        check: impl Future<Output = Result<Option<T>, Failure>>,
    ) -> Result<Option<T>, Failure> {
        let account = account.map(|name| name.trim().to_ascii_lowercase());
        // Counted before checking, so many at once can't all slip through.
        self.count_try(visitor)?;
        if let Some(account) = &account {
            if !self.tries_by_account.allow(account.clone()) {
                return Err(too_many_tries());
            }
        }
        let found = check.await?;
        if found.is_some() {
            self.tries_by_address.give_back(&visitor.address);
            if let Some(account) = &account {
                self.tries_by_account.give_back(account);
            }
        }
        Ok(found)
    }

    fn count_try(&self, visitor: &Visitor) -> Result<(), Failure> {
        let allowed = self.tries_by_address.allow(visitor.address);
        allowed.then_some(()).ok_or_else(too_many_tries)
    }

    /// Makes an account, for its first session's code.
    async fn sign_up(&self, visitor: &Visitor, body: &NewAccount) -> Result<String, Failure> {
        if self
            .setup_code()
            .is_some_and(|code| body.setup.trim() != code)
        {
            return Err(Failure(
                StatusCode::FORBIDDEN,
                "That's not the setup code. It's in the server's log.".into(),
            ));
        }
        if !self.sign_ups.allow(visitor.address) {
            return Err(Failure(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many new accounts from your network. Try again tomorrow.".into(),
            ));
        }
        let adopt = |id| self.adopt_old_library(id);
        let made = self
            .accounts
            .sign_up(&body.name, &body.password, self.most_accounts, adopt)
            .await;
        if made.is_err() {
            self.sign_ups.give_back(&visitor.address);
        }
        made
    }

    /// Checks the password of someone already signed in, before something final.
    async fn confirm(
        &self,
        visitor: &Visitor,
        member: &Member,
        password: &str,
    ) -> Result<(), Failure> {
        let check = async {
            let right = self.accounts.is_password(member.id, password).await?;
            Ok(right.then_some(()))
        };
        // Not counted for the account: strangers' tries mustn't stop someone signed in.
        self.guarded(visitor, None, check)
            .await?
            .ok_or_else(|| Failure(StatusCode::FORBIDDEN, "That's not your password.".into()))
    }

    fn delete(&self, id: u64) -> Result<(), Failure> {
        self.accounts.delete(id)?;
        let web = self.open().remove(&id);
        // Opened just to delete its files if it wasn't in use.
        let web = web
            .unwrap_or_else(|| Web::new(Arc::clone(&self.services), Store::new(self.folder(id))));
        web.delete().map_err(|err| {
            Failure::unsaved(err.context(format!("could not delete {}", self.folder(id).display())))
        })
    }
}

fn too_many_tries() -> Failure {
    Failure(
        StatusCode::TOO_MANY_REQUESTS,
        "Too many wrong tries. Try again later.".into(),
    )
}

/// The pages and their API.
pub fn router(site: Arc<Site>) -> Router {
    let signed_in = web::router()
        .route("/api/account/password", post(change_password))
        .route("/api/account/delete", post(delete_mine))
        .route("/api/accounts", get(accounts))
        .route("/api/accounts/{id}/reset", post(reset_link))
        .route("/api/accounts/{id}/delete", post(delete_account))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&site),
            only_signed_in,
        ));
    let open = Router::new()
        .route("/api/account", get(account))
        .route("/api/sign-up", post(sign_up))
        .route("/api/sign-in", post(sign_in))
        .route("/api/sign-out", post(sign_out))
        .route("/api/reset", post(finish_reset))
        .layer(DefaultBodyLimit::max(MAX_FORM));
    let api = open
        .merge(signed_in)
        .layer(middleware::from_fn(only_from_the_pages))
        .layer(middleware::from_fn(never_stored));
    Router::new()
        .route("/", get(|| page(HTML, include_str!("../web/index.html"))))
        .route("/app.js", get(|| page(JS, include_str!("../web/app.js"))))
        .route(
            "/style.css",
            get(|| page(CSS, include_str!("../web/style.css"))),
        )
        .route(
            "/icon.png",
            get(|| async {
                let icon: &[u8] = include_bytes!("../../app/assets/icon.png");
                ([(header::CONTENT_TYPE, "image/png")], icon)
            }),
        )
        .merge(api)
        .with_state(site)
}

/// Refuses changes not sent by the website's own pages (see [`CHANGE_HEADER`]).
async fn only_from_the_pages(request: Request, next: Next) -> Response {
    if request.method() == Method::POST && !request.headers().contains_key(CHANGE_HEADER) {
        return Failure(
            StatusCode::FORBIDDEN,
            "changes can only come from the website".into(),
        )
        .into_response();
    }
    next.run(request).await
}

/// Keeps one person's answers out of browser and proxy caches, where another could get
/// them.
async fn never_stored(request: Request, next: Next) -> Response {
    let mut answer = next.run(request).await;
    let no_store = HeaderValue::from_static("no-store");
    answer.headers_mut().insert(header::CACHE_CONTROL, no_store);
    answer
}

/// Lets only signed-in people through, with who they are and their library.
async fn only_signed_in(
    State(site): State<Arc<Site>>,
    mut request: Request,
    next: Next,
) -> Response {
    let found = session_code(request.headers())
        .and_then(|code| site.accounts.signed_in(code))
        .and_then(|member| Some((site.web(member.id)?, member)));
    let Some((web, member)) = found else {
        return Failure(StatusCode::UNAUTHORIZED, "Sign in first.".into()).into_response();
    };
    request.extensions_mut().insert(web);
    request.extensions_mut().insert(member);
    next.run(request).await
}

const HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";

/// One of the website's files. Only its own scripts and styles run, and only TMDB's
/// posters load from elsewhere, whatever a film's title or description holds.
async fn page(kind: &'static str, body: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, kind),
            // Checked again on every visit, so an updated server shows at once.
            (header::CACHE_CONTROL, "no-cache"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'self'; img-src 'self' https://image.tmdb.org; \
                 base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        body,
    )
}

fn session_code(headers: &HeaderMap) -> Option<&str> {
    let mut cookies = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(';'));
    cookies.find_map(|cookie| {
        let value = cookie.trim().strip_prefix(SESSION_COOKIE)?;
        value.strip_prefix('=')
    })
}

/// A cookie holding a session's code, for `seconds`. Scripts can't read it and other
/// sites can't send it.
fn session_cookie(visitor: &Visitor, code: &str, seconds: u64) -> [(HeaderName, String); 1] {
    // Only sent over HTTPS, which there isn't at home.
    let secure = if visitor.https { "; Secure" } else { "" };
    let cookie = format!(
        "{SESSION_COOKIE}={code}; Path=/; HttpOnly; SameSite=Strict; Max-Age={seconds}{secure}"
    );
    [(header::SET_COOKIE, cookie)]
}

fn signed_in_answer(visitor: &Visitor, code: &str, message: &str) -> Result<Response, Failure> {
    let cookie = session_cookie(visitor, code, SESSION_SECS);
    Ok((cookie, done(message)?).into_response())
}

/// What the pages need to know before anyone signs in.
#[derive(Serialize)]
struct AccountAnswer {
    account: Option<Member>,
    /// Whether nobody has an account yet, so the next one is the owner's and needs the
    /// setup code.
    first: bool,
}

async fn account(State(site): State<Arc<Site>>, headers: HeaderMap) -> Json<AccountAnswer> {
    let code = session_code(&headers);
    Json(AccountAnswer {
        account: code.and_then(|code| site.accounts.signed_in(code)),
        first: site.accounts.is_empty(),
    })
}

#[derive(Deserialize)]
struct Credentials {
    name: String,
    password: String,
}

#[derive(Deserialize)]
struct NewAccount {
    name: String,
    password: String,
    /// The setup code, for the first account.
    #[serde(default)]
    setup: String,
}

async fn sign_up(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
    Json(body): Json<NewAccount>,
) -> Result<Response, Failure> {
    // Counted like a password, so nobody can run through setup codes, or through
    // usernames to see which are taken.
    site.count_try(&visitor)?;
    let made = site.sign_up(&visitor, &body).await;
    let is_guess = |status| matches!(status, StatusCode::FORBIDDEN | StatusCode::CONFLICT);
    if !made.as_ref().is_err_and(|failure| is_guess(failure.0)) {
        site.tries_by_address.give_back(&visitor.address);
    }
    signed_in_answer(&visitor, &made?, "")
}

async fn sign_in(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
    Json(body): Json<Credentials>,
) -> Result<Response, Failure> {
    let check = site.accounts.sign_in(&body.name, &body.password);
    // Nobody on the internet can lock the account's owner out at home.
    let account = visitor.outside.then_some(body.name.as_str());
    match site.guarded(&visitor, account, check).await? {
        Some(code) => signed_in_answer(&visitor, &code, ""),
        None => Err(Failure(
            StatusCode::FORBIDDEN,
            "Wrong username or password.".into(),
        )),
    }
}

async fn sign_out(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    if let Some(code) = session_code(&headers) {
        site.accounts.sign_out(code)?;
    }
    Ok((session_cookie(&visitor, "", 0), done("")?).into_response())
}

#[derive(Deserialize)]
struct ResetBody {
    code: String,
    password: String,
}

/// Chooses a new password with a code from [`reset_link`].
async fn finish_reset(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
    Json(body): Json<ResetBody>,
) -> Result<Response, Failure> {
    let code = site
        .accounts
        .finish_reset(&body.code, &body.password)
        .await?;
    signed_in_answer(&visitor, &code, "")
}

#[derive(Deserialize)]
struct PasswordBody {
    current: String,
    new: String,
}

/// Changes the password, which signs every other device out.
async fn change_password(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
    Extension(member): Extension<Member>,
    Json(body): Json<PasswordBody>,
) -> Result<Response, Failure> {
    site.confirm(&visitor, &member, &body.current).await?;
    let code = site.accounts.set_password(member.id, &body.new).await?;
    let message = "Password changed. Your other devices are signed out.";
    signed_in_answer(&visitor, &code, message)
}

#[derive(Deserialize)]
struct DeleteBody {
    password: String,
}

/// Deletes the signed-in person's own account and everything they have here.
async fn delete_mine(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
    Extension(member): Extension<Member>,
    Json(body): Json<DeleteBody>,
) -> Result<Response, Failure> {
    site.confirm(&visitor, &member, &body.password).await?;
    site.delete(member.id)?;
    Ok((session_cookie(&visitor, "", 0), done("")?).into_response())
}

async fn accounts(
    State(site): State<Arc<Site>>,
    Extension(member): Extension<Member>,
) -> Answer<Vec<Listed>> {
    member.must_be_owner()?;
    Ok(Json(site.accounts.list()))
}

#[derive(Serialize)]
struct ResetAnswer {
    /// Without a site's name if this one has none on the internet. The code is after the
    /// `#`, so it never reaches a server's or proxy's log.
    link: String,
}

/// A link for someone who forgot their password, for the owner to send them.
async fn reset_link(
    State(site): State<Arc<Site>>,
    Extension(names): Extension<Arc<Names>>,
    Extension(member): Extension<Member>,
    Path(id): Path<u64>,
) -> Answer<ResetAnswer> {
    member.must_be_owner()?;
    let code = site.accounts.start_reset(id)?;
    let public = names.public.as_ref();
    let origin = public.map_or_else(String::new, |name| format!("https://{name}"));
    Ok(Json(ResetAnswer {
        link: format!("{origin}/#reset/{code}"),
    }))
}

async fn delete_account(
    State(site): State<Arc<Site>>,
    Extension(member): Extension<Member>,
    Path(id): Path<u64>,
) -> Answer<Done> {
    member.must_be_owner()?;
    site.delete(id)?;
    done("Account deleted.")
}
