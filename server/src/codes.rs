//! Codes sent by email, and what typing one in does. Kept only in memory: after a restart
//! people start that sign-in again.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use argon2::password_hash::rand_core::{OsRng, RngCore};
use axum::http::StatusCode;

use crate::accounts::random_code;
use crate::failure::Failure;

/// How long a code works.
const LASTS: Duration = Duration::from_secs(10 * 60);

/// Wrong codes allowed before starting again.
const TRIES: u32 = 5;

/// What a code is for. Passwords here are already hashed.
#[derive(Clone)]
pub enum Purpose {
    SignUp {
        name: String,
        password: String,
        email: String,
    },
    /// Signing in to account `id`, whose `password` was right, and giving it a new address
    /// if there is one.
    SignIn {
        id: u64,
        password: String,
        new_email: Option<String>,
    },
    /// Choosing a new password. `None` if there's no such account, which no code matches:
    /// whoever asked isn't told.
    Reset { id: Option<u64> },
}

struct Waiting {
    purpose: Purpose,
    code: String,
    since: Instant,
    tries: u32,
}

/// The codes sent lately, by the token of the browser each was asked for in. A code is no
/// use in another browser.
#[derive(Default)]
pub struct Codes(Mutex<HashMap<String, Waiting>>);

impl Codes {
    /// A new token and code.
    pub fn start(&self, purpose: Purpose) -> (String, String) {
        let token = random_code();
        // Short enough to type, and too long to guess with the tries there are.
        let code = format!("{:08}", OsRng.next_u64() % 100_000_000);
        let waiting = Waiting {
            purpose,
            code: code.clone(),
            since: Instant::now(),
            tries: 0,
        };
        let mut all = self.waiting();
        all.retain(|_, waiting| waiting.since.elapsed() < LASTS);
        all.insert(token.clone(), waiting);
        (token, code)
    }

    /// What `code` is for, if it's the one sent for `token`. It works until
    /// [`Self::finish`], so a password that won't do can be corrected.
    pub fn check(&self, token: &str, code: &str) -> Result<Purpose, Failure> {
        let mut all = self.waiting();
        let found = all.get_mut(token);
        let Some(waiting) = found.filter(|waiting| waiting.since.elapsed() < LASTS) else {
            return Err(Failure::bad("That code has run out. Start again."));
        };
        let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        let nobody = matches!(waiting.purpose, Purpose::Reset { id: None });
        if waiting.code == code && !nobody {
            return Ok(waiting.purpose.clone());
        }
        waiting.tries += 1;
        let why = if waiting.tries < TRIES {
            "That's not the code. Use the one in the newest email."
        } else {
            all.remove(token);
            "Too many wrong codes. Start again."
        };
        Err(Failure(StatusCode::FORBIDDEN, why.into()))
    }

    pub fn finish(&self, token: &str) {
        self.waiting().remove(token);
    }

    fn waiting(&self) -> MutexGuard<'_, HashMap<String, Waiting>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
