//! Codes sent by email: signing up and in, forgotten passwords and changed addresses.

mod common;

use axum::http::StatusCode;
use common::{cookie, from_internet, read, Inbox, Site, PASSWORD};
use serde_json::{json, Value};

const EMAIL: &str = "owner@example.com";

impl Site {
    /// With its owner signed in, and codes sent to `inbox`.
    async fn with_codes(name: &str, inbox: &Inbox) -> Self {
        let mut site = Self::unused(name).await.restarted_with(Some(inbox)).await;
        let (_, next) = site.step("sign-up", sign_up(&site, "owner", EMAIL)).await;
        site.cookie = site.type_in(&next, &inbox.code(EMAIL)).await;
        site
    }

    async fn step(&self, path: &str, body: Value) -> (StatusCode, Value) {
        read(self.send(path, &body, &[]).await).await
    }

    async fn sign_in(&self, password: &str) -> (StatusCode, Value) {
        let body = json!({ "name": "owner", "password": password });
        self.step("sign-in", body).await
    }

    /// Types in a right code, returning the new session's cookie.
    async fn type_in(&self, next: &Value, code: &str) -> String {
        assert_eq!(next["next"], "code", "{next}");
        let body = json!({ "token": next["token"], "code": code });
        let answer = self.send("code", &body, &[]).await;
        assert_eq!(answer.status().as_u16(), 200);
        cookie(&answer)
    }
}

fn sign_up(site: &Site, name: &str, email: &str) -> Value {
    let setup = site.site.setup_code().unwrap_or_default();
    json!({ "name": name, "password": PASSWORD, "email": email, "setup": setup })
}

/// A code that isn't `code`.
fn other_than(code: &str) -> &'static str {
    if code == "00000000" {
        "11111111"
    } else {
        "00000000"
    }
}

#[tokio::test]
async fn signing_up_takes_the_code_sent_to_the_address() {
    let inbox = Inbox::open().await;
    let site = Site::with_codes("codes-sign-up", &inbox).await;
    let (_, me) = site.get("account").await;
    assert_eq!(
        (&me["email"], &me["codes"]),
        (&json!(EMAIL), &json!(true)),
        "{me}"
    );

    for email in ["", "friend", "friend@", "a@b.c\r\nBcc: d@e.f"] {
        let (status, _) = site.step("sign-up", sign_up(&site, "friend", email)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{email:?}");
    }
    let body = sign_up(&site, "friend", "friend@example.com");
    let (status, next) = site.step("sign-up", body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(next["sent_to"], "f…@example.com");
    let (_, accounts) = site.get("accounts").await;
    assert_eq!(accounts.as_array().expect("accounts").len(), 1, "not yet");
    assert!(
        !accounts.to_string().contains('@'),
        "not the owner's to see"
    );

    // With the space it has in the email.
    let code = inbox.code("friend@example.com");
    let typed = format!("{} {}", &code[..4], &code[4..]);
    let friend = site.type_in(&next, &typed).await;
    assert_eq!(site.get_as(&friend, "state").await.0, StatusCode::OK);

    let again = json!({ "token": next["token"], "code": code });
    let (status, _) = site.step("code", again).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "works once");
}

#[tokio::test]
async fn a_password_alone_doesnt_sign_in() {
    let inbox = Inbox::open().await;
    let site = Site::with_codes("codes-sign-in", &inbox).await;
    let sent = inbox.count();
    let (status, _) = site.sign_in("not the password").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(inbox.count(), sent, "nothing sent");

    let body = json!({ "name": "owner", "password": PASSWORD, "email": "thief@example.com" });
    let answer = site.send("sign-in", &body, &[]).await;
    assert!(!answer.headers().contains_key("set-cookie"));
    let (_, next) = read(answer).await;
    assert_eq!(next["sent_to"], "o…@example.com", "not where they say");
    let code = inbox.code(EMAIL);
    assert!(!next.to_string().contains(&code));

    // A code only works where it was asked for.
    let (_, elsewhere) = site.sign_in(PASSWORD).await;
    let body = json!({ "token": elsewhere["token"], "code": code });
    assert_eq!(site.step("code", body).await.0, StatusCode::FORBIDDEN);

    let wrong = json!({ "token": next["token"], "code": other_than(&code) });
    for _ in 0..5 {
        let (status, _) = site.step("code", wrong.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let right = json!({ "token": next["token"], "code": code });
    let (status, _) = site.step("code", right).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "guessed too often");

    let (_, next) = site.sign_in(PASSWORD).await;
    let session = site.type_in(&next, &inbox.code(EMAIL)).await;
    assert_eq!(site.get_as(&session, "state").await.0, StatusCode::OK);
}

#[tokio::test]
async fn an_account_from_before_codes_is_asked_for_an_address() {
    let inbox = Inbox::open().await;
    let site = Site::new("codes-older").await;
    let site = site.restarted_with(Some(&inbox)).await;
    assert_eq!(site.get("state").await.0, StatusCode::OK, "stays signed in");

    let (_, next) = site.sign_in(PASSWORD).await;
    assert_eq!(next, json!({ "next": "email" }));
    let body = json!({ "name": "owner", "password": PASSWORD, "email": EMAIL });
    let (_, next) = site.step("sign-in", body).await;
    assert_eq!(site.get("account").await.1["email"], Value::Null, "not yet");
    site.type_in(&next, &inbox.code(EMAIL)).await;
    assert_eq!(site.get("account").await.1["email"], EMAIL);

    // Losing the mail settings doesn't make the password enough again.
    let site = site.restarted_with(None).await;
    let (status, _) = site.sign_in(PASSWORD).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn a_forgotten_password_is_changed_with_a_code() {
    let inbox = Inbox::open().await;
    let site = Site::with_codes("codes-forgot", &inbox).await;
    let forgot = |name: &str| site.step("forgot", json!({ "name": name }));

    let sent = inbox.count();
    let (status, nobody) = forgot("nobody").await;
    let (same, next) = forgot("Owner").await;
    assert_eq!((status, same), (StatusCode::OK, StatusCode::OK));
    assert_eq!(
        nobody["sent_to"], next["sent_to"],
        "doesn't tell who exists"
    );
    inbox.wait_for(sent + 1).await;

    let code = inbox.code(EMAIL);
    let body = |code: &str, password: &str| json!({ "token": next["token"], "code": code, "password": password });
    let (status, _) = site
        .step("code", body(other_than(&code), "remembered now"))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = site.step("code", body(&code, "short")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "can be corrected");
    let answer = site.send("code", &body(&code, "remembered now"), &[]).await;
    assert_eq!(answer.status().as_u16(), 200);
    let session = cookie(&answer);
    assert_eq!(site.get_as(&session, "state").await.0, StatusCode::OK);
    assert_eq!(site.get("state").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(site.sign_in(PASSWORD).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn strangers_cant_use_up_someones_codes_or_fill_their_inbox() {
    let inbox = Inbox::open().await;
    let site = Site::with_codes("codes-flood", &inbox).await;
    let sent = inbox.count();
    let forgot = async |address: &str| {
        let body = json!({ "name": "owner" });
        site.send("forgot", &body, &from_internet(address)).await
    };
    for _ in 0..8 {
        let answer = forgot("203.0.113.1").await;
        assert_eq!(answer.status().as_u16(), 200, "doesn't tell");
    }
    inbox.settles_at(sent + 5).await;
    forgot("203.0.113.2").await;
    inbox.settles_at(sent + 6).await;

    // Many strangers together stop it only for the internet.
    for i in 10..30 {
        forgot(&format!("203.0.113.{i}")).await;
    }
    inbox.settles_at(sent + 20).await;
    site.step("forgot", json!({ "name": "owner" })).await;
    inbox.settles_at(sent + 21).await;

    // Nor do they stop the owner signing in, or new people signing up.
    let (_, next) = site.sign_in(PASSWORD).await;
    site.type_in(&next, &inbox.code(EMAIL)).await;
    let body = sign_up(&site, "friend", "friend@example.com");
    assert_eq!(site.step("sign-up", body).await.0, StatusCode::OK);
}

#[tokio::test]
async fn sign_in_codes_are_limited_per_account() {
    let inbox = Inbox::open().await;
    let site = Site::with_codes("codes-many", &inbox).await;
    let sent = inbox.count();
    for _ in 0..10 {
        assert_eq!(site.sign_in(PASSWORD).await.0, StatusCode::OK);
    }
    let (status, _) = site.sign_in(PASSWORD).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(inbox.count(), sent + 10);
}

#[tokio::test]
async fn one_account_can_try_only_a_few_addresses() {
    let inbox = Inbox::open().await;
    let site = Site::with_codes("codes-addresses", &inbox).await;
    let sent = inbox.count();
    let change = async |i: u32| {
        let body = json!({ "password": PASSWORD, "email": format!("stranger{i}@example.com") });
        site.post("account/email", body.to_string()).await.0
    };
    for i in 0..5 {
        assert_eq!(change(i).await, StatusCode::OK);
    }
    assert_eq!(change(5).await, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(inbox.count(), sent + 5);
}

#[tokio::test]
async fn sign_up_emails_are_limited_per_address_visitor_and_site() {
    let inbox = Inbox::open().await;
    let site = Site::with_codes("codes-sign-ups", &inbox).await;
    let sent = inbox.count();
    let sign_up = async |visitor: u32, email: String| {
        let visitor = format!("203.0.113.{visitor}");
        let body = sign_up(&site, "friend", &email);
        let answer = site.send("sign-up", &body, &from_internet(&visitor)).await;
        answer.status().as_u16()
    };
    for visitor in 0..5 {
        assert_eq!(sign_up(visitor, "victim@example.com".into()).await, 200);
    }
    let again = sign_up(5, "Victim@Example.com".into()).await;
    assert_eq!(again, 429, "one address, whatever the case");

    for i in 0..10 {
        assert_eq!(sign_up(9, format!("a{i}@example.com")).await, 200);
    }
    assert_eq!(sign_up(9, "a10@example.com".into()).await, 429);

    // The owner's own sign-up was the first of the site's 200.
    let left = 200 - (inbox.count() - sent) - 1;
    for i in 0..left {
        let visitor = 20 + i as u32 / 10;
        assert_eq!(sign_up(visitor, format!("b{i}@example.com")).await, 200);
    }
    assert_eq!(sign_up(99, "late@example.com".into()).await, 429);
    assert_eq!(inbox.count(), sent + 199);

    // People with an account carry on.
    let (_, next) = site.sign_in(PASSWORD).await;
    site.type_in(&next, &inbox.code(EMAIL)).await;
    let body = json!({ "password": PASSWORD, "email": "new@example.com" });
    let (status, _) = site.post("account/email", body.to_string()).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn sign_ups_whose_email_fails_still_count_for_the_visitor() {
    let inbox = Inbox::open().await;
    let site = Site::with_codes("codes-failing", &inbox).await;
    inbox.break_it();
    let away = from_internet("203.0.113.9");
    let mut answers = Vec::new();
    for i in 0..11 {
        let body = sign_up(&site, "friend", &format!("a{i}@example.com"));
        let answer = site.send("sign-up", &body, &away).await;
        answers.push(answer.status().as_u16());
    }
    assert_eq!(answers[..10], [503; 10]);
    assert_eq!(answers[10], 429);
}

#[tokio::test]
async fn changing_an_address_takes_the_password_and_a_code_sent_there() {
    let inbox = Inbox::open().await;
    let site = Site::with_codes("codes-change", &inbox).await;
    let change = |password: &str| json!({ "password": password, "email": "new@example.com" });
    let (status, _) = site
        .post("account/email", change("wrong password").to_string())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, next) = site
        .post("account/email", change(PASSWORD).to_string())
        .await;
    assert_eq!(status, StatusCode::OK, "{next}");
    assert_eq!(site.get("account").await.1["email"], EMAIL, "not yet");

    let body = json!({ "token": next["token"], "code": inbox.code("new@example.com") });
    let mine = [("cookie", site.cookie.as_str())];
    let session = cookie(&site.send("code", &body, &mine).await);
    let (_, me) = site.get_as(&session, "account").await;
    assert_eq!(me["email"], "new@example.com");
    assert_eq!(
        site.get("state").await.0,
        StatusCode::UNAUTHORIZED,
        "the new session replaces this one"
    );
}

#[tokio::test]
async fn the_owners_link_is_for_someone_without_their_email() {
    let inbox = Inbox::open().await;
    let site = Site::with_codes("codes-link", &inbox).await;
    let (_, reset) = site.post("accounts/1/reset", "{}").await;
    let code = reset["link"].as_str().expect("link").rsplit('/').next();
    let body = json!({ "code": code, "password": "remembered now" });
    let answer = site.send("reset", &body, &[]).await;
    assert_eq!(answer.status().as_u16(), 200);
    assert!(!answer.headers().contains_key("set-cookie"));
    let (_, next) = site.sign_in("remembered now").await;
    assert_eq!(next, json!({ "next": "email" }));
}

#[tokio::test]
async fn nobody_gets_in_when_the_email_cant_be_sent() {
    let inbox = Inbox::open().await;
    let site = Site::with_codes("codes-broken", &inbox).await;
    inbox.break_it();
    let (status, answer) = site.sign_in(PASSWORD).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let why = answer["error"].as_str().expect("error");
    assert!(why.contains("Couldn't send"), "{why}");
}
