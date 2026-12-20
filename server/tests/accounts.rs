//! Signing up and in, and what each person and stranger can get at.

mod common;

use axum::http::StatusCode;
use common::{cookie, from_internet, http, read, Site, CSV, PASSWORD, PUBLIC};
use serde_json::{json, Value};

fn credentials(name: &str, password: &str) -> Value {
    json!({ "name": name, "password": password })
}

fn accounts_file(site: &Site) -> std::path::PathBuf {
    site.dir.join("data/accounts.json")
}

#[tokio::test]
async fn nothing_is_shown_or_changed_without_signing_in() {
    let site = Site::new("signed-out").await;
    site.import(CSV).await;
    site.settled().await;

    for cookie in ["", "movie_match_session=", "movie_match_session=00ff"] {
        for path in [
            "state",
            "lists/upcoming",
            "ratings",
            "search?q=heat",
            "explain/1",
            "watch/1",
            "accounts",
        ] {
            let (status, answer) = site.get_as(cookie, path).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
            assert_eq!(answer, json!({ "error": "Sign in first." }));
        }
        for path in [
            "rank",
            "import?name=ratings.csv",
            "sync",
            "interest",
            "match",
            "settings",
            "resync/dismiss",
            "clear",
            "account/password",
            "account/email",
            "account/delete",
            "accounts/1/reset",
            "accounts/1/delete",
        ] {
            let answer = site.send(path, &json!({}), &[("cookie", cookie)]).await;
            assert_eq!(answer.status().as_u16(), 401, "{path}");
        }
    }
    assert_eq!(site.settled().await["ratings"]["total"], 2);
}

#[tokio::test]
async fn each_person_has_their_own_library() {
    let mut site = Site::new("own-library").await;
    site.import(CSV).await;
    site.settled().await;
    let owner = site.cookie.clone();

    site.cookie = site.sign_up("friend").await;
    assert_eq!(site.settled().await["ratings"], Value::Null);
    site.import("Name,Year,Rating\nHeat,1995,4\n").await;
    site.post("interest", r#"{"id":10,"interested":false}"#)
        .await;
    site.post("settings", r#"{"upcoming_region":"FR"}"#).await;
    let friends = site.settled().await;
    assert_eq!(friends["ratings"]["total"], 1);

    let site = site.restarted().await;
    let (_, owners) = site.get_as(&owner, "state").await;
    assert_eq!(owners["ratings"]["total"], 2);
    assert_eq!(owners["settings"]["upcoming_region"], "GB");
    let (_, rows) = site.get_as(&owner, "ratings").await;
    assert_eq!(rows.as_array().expect("rows").len(), 2);
    assert_eq!(site.settled().await["settings"]["upcoming_region"], "FR");
}

#[tokio::test]
async fn the_first_account_needs_the_setup_code_and_gets_the_old_library() {
    let mut site = Site::unused("first").await;
    let old = site.dir.join("data");
    std::fs::create_dir_all(&old).expect("create");
    let ratings = r#"{"source":"mine.csv","movies":[{"tmdb_id":1,"rating":9.0}]}"#;
    std::fs::write(old.join("ratings.json"), ratings).expect("write");

    let mut stranger = credentials("stranger", PASSWORD);
    let away = from_internet("203.0.113.9");
    // The last is a proxy that hides where visitors come from, so they look like home.
    for headers in [&away[..], &[("host", "127.0.0.1")], &[]] {
        for guess in [None, Some(""), Some("0123456789ab")] {
            stranger["setup"] = json!(guess.unwrap_or_default());
            let answer = site.send("sign-up", &stranger, headers).await;
            assert_eq!(answer.status().as_u16(), 403, "{headers:?}");
        }
    }
    assert!(old.join("ratings.json").exists());

    site.cookie = site.sign_up("andrew").await;
    let state = site.settled().await;
    assert_eq!(state["ratings"]["source"], "mine.csv");
    assert!(!old.join("ratings.json").exists(), "moved");
    let (_, me) = site.get("account").await;
    assert_eq!(
        me["account"],
        json!({ "id": 1, "name": "andrew", "owner": true })
    );

    // From then on strangers are welcome without a code, with nothing of the owner's.
    assert_eq!(site.site.setup_code(), None);
    let answer = site.send("sign-up", &stranger, &away).await;
    assert_eq!(answer.status().as_u16(), 200);
    let cookie = cookie(&answer);
    let (_, me) = site.get_as(&cookie, "account").await;
    assert_eq!(me["account"]["owner"], false);
    let (_, state) = site.get_as(&cookie, "state").await;
    assert_eq!(state["ratings"], Value::Null);
}

#[tokio::test]
async fn bad_names_and_passwords_make_no_account() {
    let site = Site::new("bad-names").await;
    for (name, password, why) in [
        ("ab", PASSWORD, "short name"),
        ("../../etc", PASSWORD, "odd name"),
        ("a b c", PASSWORD, "spaces"),
        ("friend", "short", "short password"),
        ("friend", "aaaaaaaaaaaa", "one letter"),
        ("longfriend", "LongFriend", "the name"),
        ("OWNER", PASSWORD, "taken, whatever the case"),
    ] {
        let answer = site
            .send("sign-up", &credentials(name, password), &[])
            .await;
        assert!(answer.status().is_client_error(), "{why}");
    }
    let (_, accounts) = site.get("accounts").await;
    assert_eq!(accounts.as_array().expect("accounts").len(), 1);

    // This site takes four.
    for name in ["two", "three", "four"] {
        site.sign_up(name).await;
    }
    // However often people try, that isn't guessing, so signing in still works.
    for _ in 0..15 {
        let answer = site
            .send("sign-up", &credentials("five", PASSWORD), &[])
            .await;
        assert_eq!(answer.status().as_u16(), 403);
    }
    let answer = site
        .send("sign-in", &credentials("owner", PASSWORD), &[])
        .await;
    assert_eq!(answer.status().as_u16(), 200);
}

#[tokio::test]
async fn signing_in_and_out() {
    let site = Site::new("sign-in").await;
    let wrong = [
        credentials("owner", "not the password"),
        credentials("nobody", PASSWORD),
    ];
    let mut answers = Vec::new();
    for body in &wrong {
        answers.push(read(site.send("sign-in", body, &[]).await).await);
    }
    assert_eq!(answers[0].0, StatusCode::FORBIDDEN);
    assert_eq!(answers[0], answers[1], "doesn't tell which names exist");

    let answer = site
        .send("sign-in", &credentials(" Owner ", PASSWORD), &[])
        .await;
    assert_eq!(answer.status().as_u16(), 200);
    let second = cookie(&answer);
    assert_ne!(second, site.cookie);

    let out = site
        .send("sign-out", &json!({}), &[("cookie", &second)])
        .await;
    assert_eq!(out.status().as_u16(), 200);
    assert_eq!(
        site.get_as(&second, "state").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        site.get("state").await.0,
        StatusCode::OK,
        "the other device"
    );
}

#[tokio::test]
async fn sessions_end_and_secrets_arent_in_the_file() {
    let site = Site::new("expiry").await;
    let text = std::fs::read_to_string(accounts_file(&site)).expect("accounts");
    let code = site.cookie.split('=').nth(1).expect("code");
    assert!(!text.contains(code) && !text.contains(PASSWORD));
    assert!(text.contains("$argon2id$"));

    let mut saved: Value = serde_json::from_str(&text).expect("JSON");
    saved["sessions"][0]["until"] = json!(1);
    std::fs::write(accounts_file(&site), saved.to_string()).expect("write");
    let site = site.restarted().await;
    assert_eq!(site.get("state").await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_damaged_accounts_file_stops_the_site_rather_than_starting_over() {
    let site = Site::new("damaged").await;
    std::fs::write(accounts_file(&site), "{").expect("write");
    let opened = movie_match_server::accounts::Accounts::open(&site.dir.join("data"));
    assert!(opened.is_err());
    assert_eq!(
        std::fs::read_to_string(accounts_file(&site)).expect("kept"),
        "{"
    );
}

#[tokio::test]
async fn cookies_are_safe_from_scripts_and_other_sites() {
    let site = Site::new("cookies").await;
    let body = credentials("owner", PASSWORD);
    let home = site.send("sign-in", &body, &[]).await;
    let away = site
        .send("sign-in", &body, &from_internet("203.0.113.9"))
        .await;
    let set = |answer: &reqwest::Response| {
        let header = answer.headers().get("set-cookie").expect("cookie");
        header.to_str().expect("text").to_string()
    };
    for cookie in [set(&home), set(&away)] {
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    }
    // There's no HTTPS at home, where a secure cookie would never be sent back.
    assert!(!set(&home).contains("Secure") && set(&away).contains("Secure"));
    assert!(away.headers().contains_key("strict-transport-security"));
    assert_eq!(away.headers()["cache-control"], "no-store");

    // Signing someone in from another website's page.
    let answer = http()
        .post(format!("{}/api/sign-in", site.url))
        .header("content-type", "text/plain")
        .body(body.to_string())
        .send()
        .await
        .expect("request");
    assert_eq!(answer.status().as_u16(), 403);
}

#[tokio::test]
async fn guessing_passwords_is_stopped_per_visitor() {
    let site = Site::new("guessing").await;
    let guess = credentials("owner", "not the password");
    let right = credentials("owner", PASSWORD);
    // Visitors can claim to be anyone in this header; only the proxy's own entry, the
    // last, counts.
    let mut answers = Vec::new();
    for i in 0..12 {
        let claimed = format!("198.51.100.{i}, 203.0.113.9");
        let answer = site.send("sign-in", &guess, &from_internet(&claimed)).await;
        answers.push(answer.status().as_u16());
    }
    assert_eq!(answers[..10], [403; 10]);
    assert_eq!(answers[10..], [429; 2]);
    let answer = site
        .send("sign-in", &right, &from_internet("203.0.113.9"))
        .await;
    assert_eq!(answer.status().as_u16(), 429, "even with the right one");

    let answer = site
        .send("sign-in", &right, &from_internet("203.0.113.10"))
        .await;
    assert_eq!(answer.status().as_u16(), 200, "someone else");

    // One IPv6 visitor has a whole network of addresses.
    for i in 0..10 {
        let address = format!("2001:db8:1:2::{i}");
        site.send("sign-in", &guess, &from_internet(&address)).await;
    }
    let same = site
        .send("sign-in", &right, &from_internet("2001:db8:1:2:ffff::1"))
        .await;
    assert_eq!(same.status().as_u16(), 429);
}

#[tokio::test]
async fn signing_in_often_is_fine() {
    let site = Site::new("often").await;
    for _ in 0..12 {
        let answer = site
            .send("sign-in", &credentials("owner", PASSWORD), &[])
            .await;
        assert_eq!(answer.status().as_u16(), 200);
    }
}

#[tokio::test]
async fn one_person_cant_use_up_the_server() {
    let site = Site::new("too-much").await;
    let friend = site.sign_up("friend").await;
    let mut last = StatusCode::OK;
    for _ in 0..61 {
        last = site.get("search?q=heat").await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(site.get("state").await.0, StatusCode::OK, "still looks");
    assert_eq!(
        site.get_as(&friend, "search?q=heat").await.0,
        StatusCode::OK
    );

    let rows: String = (0..10_001).map(|i| format!("Film {i},5\n")).collect();
    let answer = http()
        .post(format!("{}/api/import?name=ratings.csv", site.url))
        .header("x-movie-match", "1")
        .header("cookie", &friend)
        .body(format!("Name,Rating\n{rows}"))
        .send()
        .await
        .expect("request");
    let (status, answer) = read(answer).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert!(answer["error"].as_str().expect("error").contains("10000"));
}

#[tokio::test]
async fn everything_is_downloaded_again_only_now_and_then() {
    let site = Site::new("refresh").await;
    site.import(CSV).await;
    site.settled().await;
    let refresh = || site.post("rank", r#"{"refresh":true}"#);
    assert_eq!(refresh().await.0, StatusCode::OK);
    assert_eq!(refresh().await.0, StatusCode::TOO_MANY_REQUESTS);
    let (status, _) = site.post("rank", r#"{"refresh":false}"#).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn changing_a_password_signs_other_devices_out() {
    let mut site = Site::new("password").await;
    let answer = site
        .send("sign-in", &credentials("owner", PASSWORD), &[])
        .await;
    let other = cookie(&answer);
    let change = |current: &str| json!({ "current": current, "new": "a whole new one" });

    let mine = site.cookie.clone();
    let answer = site
        .send(
            "account/password",
            &change("wrong one"),
            &[("cookie", &mine)],
        )
        .await;
    assert_eq!(answer.status().as_u16(), 403);
    let answer = site
        .send("account/password", &change(PASSWORD), &[("cookie", &mine)])
        .await;
    assert_eq!(answer.status().as_u16(), 200);

    assert_eq!(
        site.get_as(&other, "state").await.0,
        StatusCode::UNAUTHORIZED
    );
    site.cookie = cookie(&answer);
    assert_eq!(site.get("state").await.0, StatusCode::OK);
    for (password, status) in [(PASSWORD, 403), ("a whole new one", 200)] {
        let answer = site
            .send("sign-in", &credentials("owner", password), &[])
            .await;
        assert_eq!(answer.status().as_u16(), status);
    }
}

#[tokio::test]
async fn only_the_owner_looks_after_accounts() {
    let site = Site::new("owner").await;
    let friend = site.sign_up("friend").await;
    let as_friend = [("cookie", friend.as_str())];
    for path in ["accounts/1/reset", "accounts/1/delete", "clear"] {
        let answer = site.send(path, &json!({}), &as_friend).await;
        assert_eq!(answer.status().as_u16(), 403, "{path}");
    }
    assert_eq!(
        site.get_as(&friend, "accounts").await.0,
        StatusCode::FORBIDDEN
    );

    // A forgotten password: the link works once.
    let (_, reset) = site.post("accounts/2/reset", "{}").await;
    let link = reset["link"].as_str().expect("link");
    let code = link.strip_prefix(&format!("https://{PUBLIC}/#reset/"));
    let body = json!({ "code": code.expect("code"), "password": "remembered now" });
    let answer = site.send("reset", &body, &[]).await;
    assert_eq!(answer.status().as_u16(), 200);
    assert_eq!(
        site.get_as(&friend, "state").await.0,
        StatusCode::UNAUTHORIZED,
        "signed out where they were"
    );
    let new = credentials("friend", "remembered now");
    let answer = site.send("sign-in", &new, &[]).await;
    assert_eq!(answer.status().as_u16(), 200);
    let answer = site.send("reset", &body, &[]).await;
    assert_eq!(answer.status().as_u16(), 400);
    let guess = json!({ "code": "", "password": "remembered now" });
    let answer = site.send("reset", &guess, &[]).await;
    assert_eq!(answer.status().as_u16(), 400);

    let (status, _) = site.post("accounts/1/delete", "{}").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "the owner's own");
}

#[tokio::test]
async fn deleting_an_account_deletes_what_it_had() {
    let mut site = Site::new("delete").await;
    let owner = site.cookie.clone();
    site.cookie = site.sign_up("friend").await;
    site.import(CSV).await;
    let files = site.dir.join("data/users/2");
    assert!(files.exists());

    // Still ranking, which must not bring the files back.
    let (status, _) = site
        .post("account/delete", r#"{"password":"wrong password"}"#)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let body = json!({ "password": PASSWORD }).to_string();
    let (status, answer) = site.post("account/delete", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(site.get("state").await.0, StatusCode::UNAUTHORIZED);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!files.exists());

    // Someone new with the same name starts with nothing, not even the same id.
    let again = site.sign_up("friend").await;
    let (_, me) = site.get_as(&again, "account").await;
    assert_eq!(me["account"]["id"], 3);

    // The owner can delete one too, even if it's not in use.
    let mut site = site.restarted().await;
    site.cookie = owner;
    let (status, _) = site.post("accounts/3/delete", "{}").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        site.get_as(&again, "state").await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_internet_gets_the_website_but_not_the_desktop_apps_requests() {
    let site = Site::new("outside").await;
    let get = |path: &str, headers: &[(&str, &str)]| {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        let mut request = client
            .build()
            .expect("HTTP client")
            .get(format!("{}{path}", site.url));
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.send()
    };
    let away = from_internet("203.0.113.9");
    assert_eq!(get("/", &away).await.expect("page").status().as_u16(), 200);
    for headers in [
        &away[..],
        // Asking the proxy for the home address instead changes nothing.
        &[("host", "192.168.1.5"), ("x-forwarded-for", "203.0.113.9")],
        &[("host", PUBLIC)],
    ] {
        let answer = get("/tmdb/movie/1", headers).await.expect("answer");
        assert_eq!(answer.status().as_u16(), 403, "{headers:?}");
    }
    let home = get("/tmdb/movie/1?append_to_response=keywords,credits", &[]).await;
    assert_eq!(home.expect("answer").status().as_u16(), 200);

    let plain = [("host", PUBLIC), ("x-forwarded-proto", "http")];
    let answer = get("/?a=b", &plain).await.expect("answer");
    assert_eq!(answer.status().as_u16(), 308);
    let to = answer.headers()["location"].to_str().expect("text");
    assert_eq!(to, format!("https://{PUBLIC}/?a=b"));
}

#[tokio::test]
async fn a_proxy_that_hides_visitors_is_refused() {
    let site = Site::new("bad-proxy").await;
    let right = credentials("owner", PASSWORD);
    let origin = format!("https://{PUBLIC}");
    for (headers, missing) in [
        // As nginx does unless told otherwise.
        (
            vec![("host", "127.0.0.1:8765"), ("origin", &*origin)],
            "Host",
        ),
        (
            vec![("host", PUBLIC), ("origin", &*origin)],
            "X-Forwarded-For",
        ),
    ] {
        let (status, answer) = read(site.send("sign-in", &right, &headers).await).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let why = answer["error"].as_str().expect("error");
        assert!(why.contains(missing), "{why}");
    }

    let mut away = from_internet("203.0.113.9").to_vec();
    away.push(("origin", &origin));
    let home = site.url.clone();
    for headers in [away, vec![("origin", home.as_str())]] {
        let answer = site.send("sign-in", &right, &headers).await;
        assert_eq!(answer.status().as_u16(), 200, "{headers:?}");
    }
}

#[tokio::test]
async fn strangers_cant_lock_someone_out_at_home_or_signed_in() {
    let site = Site::new("lockout").await;
    let guess = credentials("owner", "not the password");
    for i in 0..52 {
        let address = format!("203.0.113.{i}");
        site.send("sign-in", &guess, &from_internet(&address)).await;
    }
    let right = credentials("owner", PASSWORD);
    let away = from_internet("198.51.100.7");
    let answer = site.send("sign-in", &right, &away).await;
    assert_eq!(answer.status().as_u16(), 429, "the guessing is stopped");
    let answer = site.send("sign-in", &right, &[]).await;
    assert_eq!(answer.status().as_u16(), 200, "at home");

    let cookie = site.cookie.clone();
    let mut signed_in = away.to_vec();
    signed_in.push(("cookie", &cookie));
    let change = json!({ "current": PASSWORD, "new": "a whole new one" });
    let answer = site.send("account/password", &change, &signed_in).await;
    assert_eq!(answer.status().as_u16(), 200, "signed in, away");
}

#[tokio::test]
async fn checking_which_usernames_exist_is_stopped() {
    let site = Site::new("usernames").await;
    let away = from_internet("203.0.113.9");
    // Mistakes don't count.
    for _ in 0..12 {
        let answer = site
            .send("sign-up", &credentials("friend", "short"), &away)
            .await;
        assert_eq!(answer.status().as_u16(), 400);
    }
    let taken = credentials("owner", PASSWORD);
    let mut answers = Vec::new();
    for _ in 0..12 {
        let answer = site.send("sign-up", &taken, &away).await;
        answers.push(answer.status().as_u16());
    }
    assert_eq!(answers[..10], [409; 10]);
    assert_eq!(answers[10..], [429; 2]);
}
