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
use lettre::Address;
use movie_match::letterboxd::parse_username;
use movie_match::store::{Store, FILES};
use serde::{Deserialize, Serialize};

use crate::accounts::{new_setup_code, Accounts, Listed, Member, Proven, SESSION_SECS};
use crate::codes::{Codes, Purpose};
use crate::failure::Failure;
use crate::limit::Limiter;
use crate::mail::Mailer;
use crate::web::{self, done, Answer, CinemaFilm, Done, Preview, Services, Web};
use crate::{Names, Visitor};

/// How often the server checks whether today's lists still need ranking.
const FRESHNESS_CHECK: Duration = Duration::from_secs(60 * 60);

/// Days an account is still ranked every day after it was last used. Later, its lists are
/// ranked when its owner is back.
const KEEP_RANKING_DAYS: u64 = 14;

/// Wrong passwords allowed per address, and per account from the internet as a whole.
const TRIES_PER_ADDRESS: (u32, Duration) = (10, Duration::from_secs(15 * 60));
const TRIES_PER_ACCOUNT: (u32, Duration) = (50, Duration::from_secs(60 * 60));

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// New accounts allowed per address, counting ones whose email address was mistyped.
const SIGN_UPS_PER_ADDRESS: (u32, Duration) = (10, DAY);

/// Codes sent per account to people who knew its password.
const CODES_PER_ACCOUNT: (u32, Duration) = (10, Duration::from_secs(60 * 60));

/// Emails sent to an address nobody has shown is theirs, so strangers' inboxes aren't
/// filled, and addresses an account may try out.
const UNPROVEN_PER_EMAIL: (u32, Duration) = (5, DAY);
const NEW_EMAILS_PER_ACCOUNT: (u32, Duration) = (5, DAY);

/// Emails sent for sign-ups in all, to stay within the mail server's own limit. Nothing
/// that people with an account do counts, so they're never stopped by it.
const SIGN_UP_EMAILS: (u32, Duration) = (200, DAY);

/// Codes for a forgotten password, per account: for one visitor, and from the internet as
/// a whole. One stranger can't use up the second.
const FORGOTTEN_PER_VISITOR: (u32, Duration) = (5, DAY);
const FORGOTTEN_PER_ACCOUNT: (u32, Duration) = (20, DAY);

/// Visitors' looks at their scores from Letterboxd, per address. Scores found lately don't
/// count. For the limit on everyone, see `Services::preview`.
const PREVIEWS_PER_ADDRESS: (u32, Duration) = (10, Duration::from_secs(60 * 60));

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
    /// Sends sign-in codes. Without one, a password is enough.
    mailer: Option<Arc<Mailer>>,
    codes: Codes,
    codes_by_account: Limiter<u64>,
    unproven_by_email: Limiter<String>,
    new_emails_by_account: Limiter<u64>,
    sign_up_emails: Limiter<()>,
    forgotten_by_visitor: Limiter<(Option<IpAddr>, u64)>,
    forgotten_by_account: Limiter<u64>,
    previews_by_address: Limiter<Option<IpAddr>>,
}

/// What comes after a name and password, or a code.
enum Step {
    /// With the new session's code.
    SignedIn(String),
    /// Typing in the code just sent, with what [`Codes::start`] gave.
    Code { token: String, sent_to: String },
    /// Giving an email address, as this account has none yet.
    Email,
}

impl Site {
    /// The website for the accounts in `dir`, taking on up to `most_accounts`.
    pub fn new(
        services: Arc<Services>,
        dir: PathBuf,
        most_accounts: usize,
        mailer: Option<Mailer>,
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
            mailer: mailer.map(Arc::new),
            codes: Codes::default(),
            codes_by_account: Limiter::new(CODES_PER_ACCOUNT.0, CODES_PER_ACCOUNT.1),
            unproven_by_email: Limiter::new(UNPROVEN_PER_EMAIL.0, UNPROVEN_PER_EMAIL.1),
            new_emails_by_account: Limiter::new(NEW_EMAILS_PER_ACCOUNT.0, NEW_EMAILS_PER_ACCOUNT.1),
            sign_up_emails: Limiter::new(SIGN_UP_EMAILS.0, SIGN_UP_EMAILS.1),
            forgotten_by_visitor: Limiter::new(FORGOTTEN_PER_VISITOR.0, FORGOTTEN_PER_VISITOR.1),
            forgotten_by_account: Limiter::new(FORGOTTEN_PER_ACCOUNT.0, FORGOTTEN_PER_ACCOUNT.1),
            previews_by_address: Limiter::new(PREVIEWS_PER_ADDRESS.0, PREVIEWS_PER_ADDRESS.1),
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

    /// Runs `act`, which counts as a try if it's refused in a way that tells a guesser
    /// something.
    async fn counted<T>(
        &self,
        visitor: &Visitor,
        act: impl Future<Output = Result<T, Failure>>,
    ) -> Result<T, Failure> {
        self.count_try(visitor)?;
        let result = act.await;
        let is_guess = |status| matches!(status, StatusCode::FORBIDDEN | StatusCode::CONFLICT);
        if !result.as_ref().is_err_and(|failure| is_guess(failure.0)) {
            self.tries_by_address.give_back(&visitor.address);
        }
        result
    }

    /// Counts an email to an address nobody has shown is theirs yet.
    fn count_unproven(&self, to: &Address) -> Result<(), Failure> {
        let to = to.to_string().to_ascii_lowercase();
        let allowed = self.unproven_by_email.allow(to);
        limited(
            allowed,
            "Too many codes were sent there. Try again tomorrow.",
        )
    }

    async fn send_code(&self, to: &Address, purpose: Purpose) -> Result<Step, Failure> {
        let unsent = |why: anyhow::Error| {
            eprintln!("warning: {why:#}");
            Failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "Couldn't send the email with your code. Try again later.".into(),
            )
        };
        // Never signed in without the code, even if the mail settings have gone.
        let mailer = self.mailer.as_ref().ok_or_else(|| {
            unsent(anyhow::anyhow!(
                "an account needs a code by email, but SMTP_HOST isn't set"
            ))
        })?;
        let (subject, warning) = words(&purpose);
        let (token, code) = self.codes.start(purpose);
        let text = letter(&code, warning);
        mailer.send(to, subject, text).await.map_err(unsent)?;
        Ok(Step::Code {
            token,
            sent_to: hidden(to),
        })
    }

    /// Starts making an account. The first needs the setup code.
    async fn sign_up(&self, visitor: &Visitor, body: &NewAccount) -> Result<Step, Failure> {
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
        let next = self.start_account(body).await;
        // An email that couldn't be sent still counts, as it does for the whole site.
        let unsent = StatusCode::SERVICE_UNAVAILABLE;
        if next.as_ref().is_err_and(|failure| failure.0 != unsent) {
            self.sign_ups.give_back(&visitor.address);
        }
        next
    }

    async fn start_account(&self, body: &NewAccount) -> Result<Step, Failure> {
        let name = body.name.trim().to_string();
        let most = self.most_accounts;
        let email = self.mailer.is_some().then(|| address(&body.email));
        let email = email.transpose()?;
        let password = self.accounts.check_new(&name, &body.password, most).await?;
        match email {
            Some(to) => {
                self.count_unproven(&to)?;
                limited(
                    self.sign_up_emails.allow(()),
                    "This site can't take on more accounts today. Try again tomorrow.",
                )?;
                let email = to.to_string();
                let purpose = Purpose::SignUp {
                    name,
                    password,
                    email,
                };
                self.send_code(&to, purpose).await
            }
            None => Ok(Step::SignedIn(self.create(&name, password, None)?)),
        }
    }

    /// Makes an account, for its first session's code.
    fn create(
        &self,
        name: &str,
        password: String,
        email: Option<String>,
    ) -> Result<String, Failure> {
        let adopt = |id| self.adopt_old_library(id);
        self.accounts
            .create(name, password, email, self.most_accounts, adopt)
    }

    /// What's left of signing in to an account whose password was right. `email` is the
    /// address to give it if it has none.
    async fn after_password(&self, proven: Proven, email: &str) -> Result<Step, Failure> {
        let Proven {
            id,
            password,
            email: known,
        } = proven;
        if let Some(known) = known {
            limited(
                self.codes_by_account.allow(id),
                "Too many codes were sent. Try again in an hour.",
            )?;
            let purpose = Purpose::SignIn {
                id,
                password,
                new_email: None,
            };
            return self.send_code(&address(&known)?, purpose).await;
        }
        if self.mailer.is_none() {
            let session = self.accounts.sign_in(id, &password, None)?;
            return Ok(Step::SignedIn(session));
        }
        if email.is_empty() {
            return Ok(Step::Email);
        }
        self.give_email(id, password, email).await
    }

    /// Sends a code to an account's new address, which it has once that's typed in.
    async fn give_email(&self, id: u64, password: String, email: &str) -> Result<Step, Failure> {
        let to = address(email)?;
        limited(
            self.new_emails_by_account.allow(id),
            "You've tried too many addresses. Try again tomorrow.",
        )?;
        self.count_unproven(&to)?;
        let purpose = Purpose::SignIn {
            id,
            password,
            new_email: Some(to.to_string()),
        };
        self.send_code(&to, purpose).await
    }

    /// Sends a code for choosing a new password to the account called `name`. The answer
    /// is the same, and as quick, if there's no such account or it can't be sent one.
    fn forgot(&self, visitor: &Visitor, name: &str) -> Step {
        let id = self.accounts.id_of(name);
        let to = id.and_then(|id| address(&self.accounts.email(id)?).ok());
        let id = id.filter(|_| to.is_some());
        let purpose = Purpose::Reset { id };
        let (subject, warning) = words(&purpose);
        let (token, code) = self.codes.start(purpose);
        if let (Some(mailer), Some(id), Some(to)) = (self.mailer.clone(), id, to) {
            let allowed = self.forgotten_by_visitor.allow((visitor.address, id))
                // Nobody on the internet can use it up for someone at home.
                && (!visitor.outside || self.forgotten_by_account.allow(id));
            if allowed {
                tokio::spawn(async move {
                    if let Err(err) = mailer.send(&to, subject, letter(&code, warning)).await {
                        eprintln!("warning: {err:#}");
                    }
                });
            }
        }
        Step::Code {
            token,
            sent_to: String::new(),
        }
    }

    /// Does what a code was sent for, for a new session's code.
    async fn finish_code(&self, body: &CodeBody) -> Result<String, Failure> {
        let session = match self.codes.check(&body.token, &body.code)? {
            Purpose::SignUp {
                name,
                password,
                email,
            } => self.create(&name, password, Some(email))?,
            Purpose::SignIn {
                id,
                password,
                new_email,
            } => self.accounts.sign_in(id, &password, new_email)?,
            Purpose::Reset { id } => {
                let id = id.ok_or_else(|| Failure::bad("There's no such account."))?;
                self.accounts.set_password(id, &body.password).await?
            }
        };
        self.codes.finish(&body.token);
        Ok(session)
    }

    /// Checks the password of someone already signed in, before something final.
    async fn confirm(
        &self,
        visitor: &Visitor,
        member: &Member,
        password: &str,
    ) -> Result<Proven, Failure> {
        let check = self.accounts.prove(member.id, password);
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

/// An email address someone typed.
fn address(text: &str) -> Result<Address, Failure> {
    let wrong = |_| Failure::bad("That doesn't look like an email address.");
    text.trim().parse().map_err(wrong)
}

/// Enough of an address to know which it is, for someone who only knows the password.
fn hidden(address: &Address) -> String {
    let first = address.user().chars().next();
    let first = first.map_or_else(String::new, String::from);
    format!("{first}…@{}", address.domain())
}

/// The subject of a code's email, and what to do if it's unexpected.
fn words(purpose: &Purpose) -> (&'static str, &'static str) {
    match purpose {
        Purpose::SignIn {
            new_email: None, ..
        } => (
            "Your Movie Match sign-in code",
            "someone knows your password: change it under Settings.",
        ),
        Purpose::SignUp { .. } | Purpose::SignIn { .. } => (
            "Confirm your email address for Movie Match",
            "someone typed in your address, perhaps by mistake. You can ignore this.",
        ),
        Purpose::Reset { .. } => (
            "Choose a new Movie Match password",
            "you can ignore this. Your password hasn't changed.",
        ),
    }
}

fn letter(code: &str, warning: &str) -> String {
    let (start, end) = code.split_at(code.len() / 2);
    format!(
        "Your Movie Match code is {start} {end}\n\n\
         Type it in where you asked for it, within 10 minutes. Never give it to anyone.\n\n\
         If you didn't ask for it, {warning}\n"
    )
}

/// Refuses something done too often, saying `why`.
fn limited(allowed: bool, why: &str) -> Result<(), Failure> {
    let refused = || Failure(StatusCode::TOO_MANY_REQUESTS, why.into());
    allowed.then_some(()).ok_or_else(refused)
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
        .route("/api/account/email", post(change_email))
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
        .route("/api/in-cinemas", get(in_cinemas))
        .route("/api/preview", post(preview))
        .route("/api/sign-up", post(sign_up))
        .route("/api/sign-in", post(sign_in))
        .route("/api/sign-out", post(sign_out))
        .route("/api/forgot", post(forgot))
        .route("/api/code", post(finish_code))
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

/// The answer to a step of signing in: signed in, or the next one.
fn next_answer(visitor: &Visitor, next: Step) -> Result<Response, Failure> {
    let next = match next {
        Step::SignedIn(code) => return signed_in_answer(visitor, &code, ""),
        Step::Code { token, sent_to } => {
            serde_json::json!({ "next": "code", "token": token, "sent_to": sent_to })
        }
        Step::Email => serde_json::json!({ "next": "email" }),
    };
    Ok(Json(next).into_response())
}

/// What the pages need to know before anyone signs in.
#[derive(Serialize)]
struct AccountAnswer {
    account: Option<Member>,
    /// The signed-in account's address, if it has one.
    email: Option<String>,
    /// Whether signing in takes a code sent by email.
    codes: bool,
    /// Whether nobody has an account yet, so the next one is the owner's and needs the
    /// setup code.
    first: bool,
}

async fn account(State(site): State<Arc<Site>>, headers: HeaderMap) -> Json<AccountAnswer> {
    let code = session_code(&headers);
    let account = code.and_then(|code| site.accounts.signed_in(code));
    Json(AccountAnswer {
        email: account.as_ref().and_then(|me| site.accounts.email(me.id)),
        account,
        codes: site.mailer.is_some(),
        first: site.accounts.is_empty(),
    })
}

/// For the homepage, so for anyone: films in their country's cinemas.
async fn in_cinemas(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
) -> Json<Vec<CinemaFilm>> {
    Json(site.services.in_cinemas(visitor.country).await)
}

#[derive(Deserialize)]
struct PreviewBody {
    username: String,
}

/// Scores the homepage's films from a Letterboxd member's recent ratings, for anyone.
async fn preview(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
    Json(body): Json<PreviewBody>,
) -> Answer<Preview> {
    let Some(username) = parse_username(&body.username) else {
        return Err(Failure::bad(
            "Type your Letterboxd username, or paste a link to your profile.",
        ));
    };
    let country = site.services.country_for(visitor.country).await;
    if let Some(found) = site.services.cached_preview(&username, country) {
        return Ok(Json(found));
    }
    let slow_down = "You've tried a few names already. Try again in an hour.";
    limited(site.previews_by_address.allow(visitor.address), slow_down)?;
    let found = site.services.preview(&username, country).await;
    // Turned away for everyone, which isn't this visitor's doing.
    if found
        .as_ref()
        .is_err_and(|failure| failure.0 == StatusCode::TOO_MANY_REQUESTS)
    {
        site.previews_by_address.give_back(&visitor.address);
    }
    Ok(Json(found?))
}

#[derive(Deserialize)]
struct Credentials {
    name: String,
    password: String,
    /// For an account that has none yet, once that's been asked for.
    #[serde(default)]
    email: String,
}

#[derive(Deserialize)]
struct NewAccount {
    name: String,
    password: String,
    /// Needed if this site sends codes.
    #[serde(default)]
    email: String,
    /// The setup code, for the first account.
    #[serde(default)]
    setup: String,
}

async fn sign_up(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
    Json(body): Json<NewAccount>,
) -> Result<Response, Failure> {
    // A full site is no guess, so it's said before anything is counted.
    site.accounts.has_room(site.most_accounts)?;
    // Counted like a password, so nobody can run through setup codes, or through
    // usernames to see which are taken.
    let next = site.counted(&visitor, site.sign_up(&visitor, &body));
    next_answer(&visitor, next.await?)
}

async fn sign_in(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
    Json(body): Json<Credentials>,
) -> Result<Response, Failure> {
    let check = site.accounts.prove_name(&body.name, &body.password);
    // Nobody on the internet can lock the account's owner out at home.
    let account = visitor.outside.then_some(body.name.as_str());
    match site.guarded(&visitor, account, check).await? {
        Some(proven) => {
            let next = site.after_password(proven, &body.email).await?;
            next_answer(&visitor, next)
        }
        None => Err(Failure(
            StatusCode::FORBIDDEN,
            "Wrong username or password.".into(),
        )),
    }
}

#[derive(Deserialize)]
struct CodeBody {
    token: String,
    code: String,
    /// The new one, if the code is for choosing it.
    #[serde(default)]
    password: String,
}

/// Types in a code sent by email.
async fn finish_code(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
    Json(body): Json<CodeBody>,
) -> Result<Response, Failure> {
    let session = site.counted(&visitor, site.finish_code(&body)).await?;
    // Changing an address happens signed in, and the new session replaces that one.
    if let Some(old) = session_code(&headers) {
        site.accounts.sign_out(old)?;
    }
    signed_in_answer(&visitor, &session, "")
}

#[derive(Deserialize)]
struct ForgotBody {
    name: String,
}

async fn forgot(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
    Json(body): Json<ForgotBody>,
) -> Result<Response, Failure> {
    site.count_try(&visitor)?;
    next_answer(&visitor, site.forgot(&visitor, &body.name))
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
async fn finish_reset(State(site): State<Arc<Site>>, Json(body): Json<ResetBody>) -> Answer<Done> {
    let accounts = &site.accounts;
    accounts.finish_reset(&body.code, &body.password).await?;
    done("Password changed. Sign in with it.")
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
struct EmailBody {
    password: String,
    email: String,
}

/// Starts changing the address codes go to.
async fn change_email(
    State(site): State<Arc<Site>>,
    Extension(visitor): Extension<Visitor>,
    Extension(member): Extension<Member>,
    Json(body): Json<EmailBody>,
) -> Result<Response, Failure> {
    let proven = site.confirm(&visitor, &member, &body.password).await?;
    let next = site.give_email(proven.id, proven.password, &body.email);
    next_answer(&visitor, next.await?)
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

/// A link for someone who can't sign in, for the owner to send them.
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
