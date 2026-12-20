//! Who can use the website: accounts, their passwords, addresses and sessions, in one
//! `accounts.json`. Passwords are kept only as Argon2 hashes, and session and reset codes
//! only as SHA-256 ones, so the file alone lets nobody in.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use argon2::password_hash::rand_core::{OsRng, RngCore};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::http::StatusCode;
use movie_match::store::write_json;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::failure::Failure;

const FILE: &str = "accounts.json";

const DAY: u64 = 24 * 60 * 60;

/// How long a sign-in lasts.
pub const SESSION_SECS: u64 = 60 * DAY;

/// How long a password reset link works.
const RESET_SECS: u64 = DAY;

/// Sessions one account may have; the oldest goes when there's another.
const MOST_SESSIONS: usize = 20;

/// Password checks at once. Each takes about 20 MB of memory by design.
const HASHES_AT_ONCE: usize = 2;

const NAME_LENGTH: std::ops::RangeInclusive<usize> = 3..=30;
const PASSWORD_LENGTH: std::ops::RangeInclusive<usize> = 10..=128;

/// Who is signed in.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Member {
    pub id: u64,
    pub name: String,
    /// The first account: it looks after the others.
    pub owner: bool,
}

impl Member {
    pub fn must_be_owner(&self) -> Result<(), Failure> {
        if self.owner {
            return Ok(());
        }
        Err(Failure(
            StatusCode::FORBIDDEN,
            "Only this site's owner can do that.".into(),
        ))
    }
}

/// An account as the site's owner sees it.
#[derive(Serialize)]
pub struct Listed {
    #[serde(flatten)]
    member: Member,
    /// Days since it was last used.
    idle_days: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Account {
    id: u64,
    name: String,
    owner: bool,
    password: String,
    /// Where its sign-in codes go, once one sent there has been typed in.
    email: Option<String>,
    /// Unix seconds, to the day.
    last_seen: u64,
    reset: Option<Code>,
}

impl Account {
    fn member(&self) -> Member {
        Member {
            id: self.id,
            name: self.name.clone(),
            owner: self.owner,
        }
    }
}

/// An account whose password was just right.
pub struct Proven {
    pub id: u64,
    /// Its hash, to tell later whether it has changed since.
    pub password: String,
    pub email: Option<String>,
}

/// A secret code's hash, and the unix second it stops working.
#[derive(Clone, Serialize, Deserialize)]
struct Code {
    hash: String,
    until: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Session {
    account: u64,
    #[serde(flatten)]
    code: Code,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Saved {
    /// Ids given out so far, so a deleted account's is never used again.
    last_id: u64,
    accounts: Vec<Account>,
    sessions: Vec<Session>,
}

impl Saved {
    fn account(&mut self, id: u64) -> Result<&mut Account, Failure> {
        let found = self.accounts.iter_mut().find(|account| account.id == id);
        found.ok_or_else(|| Failure(StatusCode::NOT_FOUND, "There's no such account.".into()))
    }

    /// Signs `id` in, returning the session's code.
    fn start_session(&mut self, id: u64) -> String {
        let (code, kept) = new_code(SESSION_SECS);
        self.sessions.retain(|session| session.code.until > now());
        let mine = self.sessions.iter().filter(|s| s.account == id).count();
        if mine >= MOST_SESSIONS {
            if let Some(oldest) = self.sessions.iter().position(|s| s.account == id) {
                self.sessions.remove(oldest);
            }
        }
        self.sessions.push(Session {
            account: id,
            code: kept,
        });
        code
    }

    fn end_sessions(&mut self, id: u64) {
        self.sessions.retain(|session| session.account != id);
    }
}

pub struct Accounts {
    path: PathBuf,
    saved: Mutex<Saved>,
    hashing: Semaphore,
    /// Checked when a name doesn't exist, so that takes as long as a wrong password and
    /// the time tells nobody which names do.
    nobody: String,
}

impl Accounts {
    /// The accounts kept in `dir`. A file that can't be read is an error, never a fresh
    /// start: without it the next person to sign up would be the owner.
    pub fn open(dir: &Path) -> Result<Self> {
        let path = dir.join(FILE);
        let saved = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("could not understand {}", path.display()))?,
            Err(err) if err.kind() == ErrorKind::NotFound => Saved::default(),
            Err(err) => {
                return Err(err).with_context(|| format!("could not read {}", path.display()))
            }
        };
        Ok(Self {
            path,
            saved: Mutex::new(saved),
            hashing: Semaphore::new(HASHES_AT_ONCE),
            nobody: hash_password(&random_code())?,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.saved().accounts.is_empty()
    }

    /// Refuses a new account if there are `most` already.
    pub fn has_room(&self, most: usize) -> Result<(), Failure> {
        has_room(&self.saved(), most)
    }

    pub fn exists(&self, id: u64) -> bool {
        self.saved().accounts.iter().any(|account| account.id == id)
    }

    /// The accounts used in the last `days` days.
    pub fn active(&self, days: u64) -> Vec<u64> {
        let since = now().saturating_sub(days * DAY);
        let saved = self.saved();
        let active = saved.accounts.iter().filter(|a| a.last_seen >= since);
        active.map(|account| account.id).collect()
    }

    pub fn list(&self) -> Vec<Listed> {
        let listed = |account: &Account| Listed {
            member: account.member(),
            idle_days: now().saturating_sub(account.last_seen) / DAY,
        };
        self.saved().accounts.iter().map(listed).collect()
    }

    /// Account `id`'s email address.
    pub fn email(&self, id: u64) -> Option<String> {
        self.saved().account(id).ok()?.email.clone()
    }

    /// The account called `name`.
    pub fn id_of(&self, name: &str) -> Option<u64> {
        let saved = self.saved();
        let mut accounts = saved.accounts.iter();
        let found = accounts.find(|account| account.name.eq_ignore_ascii_case(name.trim()));
        found.map(|account| account.id)
    }

    /// Checks that [`Self::create`] could make this account, returning its hashed password.
    pub async fn check_new(
        &self,
        name: &str,
        password: &str,
        most: usize,
    ) -> Result<String, Failure> {
        check_name(name)?;
        check_password(name, password)?;
        check_room(&self.saved(), name, most)?;
        self.hash(password).await
    }

    /// Makes an account checked by [`Self::check_new`] and signs it in, returning the
    /// session's code. The first is the owner's; `before_first` runs with its id before
    /// it's saved, and stops it by failing.
    pub fn create(
        &self,
        name: &str,
        password: String,
        email: Option<String>,
        most: usize,
        before_first: impl FnOnce(u64) -> Result<()>,
    ) -> Result<String, Failure> {
        self.change(|saved| {
            // Someone else may have taken the name or the last place since.
            check_room(saved, name, most)?;
            let id = saved.last_id + 1;
            let owner = saved.accounts.is_empty() && saved.last_id == 0;
            if owner {
                before_first(id).map_err(Failure::unsaved)?;
            }
            saved.last_id = id;
            saved.accounts.push(Account {
                id,
                name: name.to_string(),
                owner,
                password,
                email,
                last_seen: now(),
                reset: None,
            });
            Ok(saved.start_session(id))
        })
    }

    /// The account called `name`, or `None` if that or the password is wrong.
    pub async fn prove_name(&self, name: &str, password: &str) -> Result<Option<Proven>, Failure> {
        match self.id_of(name) {
            Some(id) => self.prove(id, password).await,
            None => {
                self.matches(password, self.nobody.clone()).await?;
                Ok(None)
            }
        }
    }

    /// Account `id`, or `None` if the password is wrong.
    pub async fn prove(&self, id: u64, password: &str) -> Result<Option<Proven>, Failure> {
        let proven = {
            let mut saved = self.saved();
            let account = saved.account(id)?;
            Proven {
                id,
                password: account.password.clone(),
                email: account.email.clone(),
            }
        };
        let right = self.matches(password, proven.password.clone()).await?;
        Ok(right.then_some(proven))
    }

    /// Signs in to account `id`, whose hashed `password` was right, and saves its new
    /// address if there is one. Returns the new session's code.
    pub fn sign_in(
        &self,
        id: u64,
        password: &str,
        new_email: Option<String>,
    ) -> Result<String, Failure> {
        self.change(|saved| {
            let account = saved.account(id)?;
            // It may have changed since it was checked.
            if account.password != password {
                return Err(Failure::bad("The password has changed. Sign in again."));
            }
            if new_email.is_some() {
                account.email = new_email;
            }
            Ok(saved.start_session(id))
        })
    }

    /// Who the session with this code belongs to.
    pub fn signed_in(&self, code: &str) -> Option<Member> {
        let hash = hash_code(code);
        let mut guard = self.saved();
        let mut sessions = guard.sessions.iter();
        let id = sessions
            .find(|session| session.code.hash == hash && session.code.until > now())?
            .account;
        let account = guard.account(id).ok()?;
        let member = account.member();
        if now().saturating_sub(account.last_seen) >= DAY {
            account.last_seen = now();
            if let Err(err) = write_json(&self.path, &*guard) {
                eprintln!("warning: {err:#}");
            }
        }
        Some(member)
    }

    pub fn sign_out(&self, code: &str) -> Result<(), Failure> {
        let hash = hash_code(code);
        self.change(|saved| {
            saved.sessions.retain(|session| session.code.hash != hash);
            Ok(())
        })
    }

    /// Changes a password and signs the account out everywhere, returning the code of a
    /// new session.
    pub async fn set_password(&self, id: u64, password: &str) -> Result<String, Failure> {
        let password = self.new_password(id, password).await?;
        self.change(|saved| {
            let account = saved.account(id)?;
            account.password = password;
            account.reset = None;
            saved.end_sessions(id);
            Ok(saved.start_session(id))
        })
    }

    /// The hash of a new password for account `id`, if it will do.
    async fn new_password(&self, id: u64, password: &str) -> Result<String, Failure> {
        let name = self.saved().account(id)?.name.clone();
        check_password(&name, password)?;
        self.hash(password).await
    }

    /// A code that lets account `id` choose a new password, once, within a day.
    pub fn start_reset(&self, id: u64) -> Result<String, Failure> {
        let (code, kept) = new_code(RESET_SECS);
        self.change(|saved| {
            saved.account(id)?.reset = Some(kept);
            Ok(code)
        })
    }

    /// [`Self::start_reset`] by name, for an owner who can't sign in.
    pub fn start_reset_for(&self, name: &str) -> Result<String> {
        let id = self.id_of(name);
        let id = id.ok_or_else(|| anyhow!("there's no account called {name}"))?;
        self.start_reset(id).map_err(|Failure(_, why)| anyhow!(why))
    }

    /// Uses a reset code. It's for someone who may not get email at their old address any
    /// more, so that's forgotten too, and they give one when they next sign in.
    pub async fn finish_reset(&self, code: &str, password: &str) -> Result<(), Failure> {
        let hash = hash_code(code);
        let id = {
            let saved = self.saved();
            let mut accounts = saved.accounts.iter();
            let found = accounts.find(|account| {
                let reset = account.reset.as_ref();
                reset.is_some_and(|reset| reset.hash == hash && reset.until > now())
            });
            found.map(|account| account.id)
        };
        let id = id.ok_or_else(|| {
            Failure::bad("That link has been used or has run out. Ask for a new one.")
        })?;
        let password = self.new_password(id, password).await?;
        self.change(|saved| {
            let account = saved.account(id)?;
            // Only once, even if it was used twice at the same time.
            if account.reset.take().is_none_or(|reset| reset.hash != hash) {
                return Err(Failure::bad("That link has been used. Ask for a new one."));
            }
            account.password = password;
            account.email = None;
            saved.end_sessions(id);
            Ok(())
        })
    }

    /// Deletes an account and its sessions. The owner's can't be: nobody would be left to
    /// look after the others.
    pub fn delete(&self, id: u64) -> Result<(), Failure> {
        self.change(|saved| {
            if saved.account(id)?.owner {
                return Err(Failure::bad("The owner's account can't be deleted."));
            }
            saved.accounts.retain(|account| account.id != id);
            saved.end_sessions(id);
            Ok(())
        })
    }

    fn saved(&self) -> MutexGuard<'_, Saved> {
        // `change` only ever swaps in a whole new value, so it's still good after a panic.
        self.saved.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes a change and saves it, or leaves everything as it was.
    fn change<T>(
        &self,
        change: impl FnOnce(&mut Saved) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let mut guard = self.saved();
        let mut next = guard.clone();
        let result = change(&mut next)?;
        write_json(&self.path, &next).map_err(Failure::unsaved)?;
        *guard = next;
        Ok(result)
    }

    async fn hash(&self, password: &str) -> Result<String, Failure> {
        let password = password.to_string();
        self.slowly(move || hash_password(&password)).await
    }

    async fn matches(&self, password: &str, hash: String) -> Result<bool, Failure> {
        // Never a real password, and hashing an enormous one would take long.
        if password.len() > *PASSWORD_LENGTH.end() * 4 {
            return Ok(false);
        }
        let password = password.to_string();
        self.slowly(move || {
            let hash = PasswordHash::new(&hash).map_err(|err| anyhow!("bad hash: {err}"))?;
            let checked = Argon2::default().verify_password(password.as_bytes(), &hash);
            Ok(checked.is_ok())
        })
        .await
    }

    /// Runs password work off the threads that answer requests, a few at a time.
    async fn slowly<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T, Failure> {
        let _turn = self.hashing.acquire().await.map_err(anyhow::Error::new)?;
        let done = tokio::task::spawn_blocking(work).await;
        Ok(done.map_err(anyhow::Error::new)??)
    }
}

/// A code for making the first account: short enough to type, as guesses are limited.
pub fn new_setup_code() -> String {
    let mut bytes = [0; 6];
    OsRng.fill_bytes(&mut bytes);
    hex(&bytes)
}

fn check_name(name: &str) -> Result<(), Failure> {
    let letters = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if NAME_LENGTH.contains(&name.len()) && name.chars().all(letters) {
        return Ok(());
    }
    Err(Failure::bad(
        "Use a username of 3 to 30 letters, numbers, - and _.",
    ))
}

fn check_password(name: &str, password: &str) -> Result<(), Failure> {
    if !PASSWORD_LENGTH.contains(&password.chars().count()) {
        return Err(Failure::bad("Use a password of 10 to 128 characters."));
    }
    let first = password.chars().next();
    if password.eq_ignore_ascii_case(name) || password.chars().all(|c| Some(c) == first) {
        return Err(Failure::bad("That password is too easy to guess."));
    }
    Ok(())
}

fn check_room(saved: &Saved, name: &str, most: usize) -> Result<(), Failure> {
    let mut accounts = saved.accounts.iter();
    if accounts.any(|account| account.name.eq_ignore_ascii_case(name)) {
        return Err(Failure(
            StatusCode::CONFLICT,
            "That username is taken.".into(),
        ));
    }
    has_room(saved, most)
}

fn has_room(saved: &Saved, most: usize) -> Result<(), Failure> {
    if saved.accounts.len() >= most {
        return Err(Failure(
            StatusCode::FORBIDDEN,
            "This site isn't taking any more accounts.".into(),
        ));
    }
    Ok(())
}

fn hash_password(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|err| anyhow!("could not hash a password: {err}"))
}

/// A random code that works for `seconds`, and what's kept of it.
fn new_code(seconds: u64) -> (String, Code) {
    let code = random_code();
    let kept = Code {
        hash: hash_code(&code),
        until: now() + seconds,
    };
    (code, kept)
}

pub(crate) fn random_code() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    hex(&bytes)
}

/// Codes are long and random, so unlike passwords a fast hash is enough.
fn hash_code(code: &str) -> String {
    hex(&Sha256::digest(code))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}
