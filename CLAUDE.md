# movie-match

Rust CLI that rates upcoming movie releases (from TMDB) by how well they match
movies the user likes, with a desktop app and a website on the same library. See
README.md for the roadmap.

## Layout
- `src/main.rs`   CLI entry point (clap). Keep it thin; logic lives in the library.
- `src/lib.rs`    library root
- `src/config.rs` settings from env / `.env` (`TMDB_API_KEY`)
- `src/import.rs` `parse_ratings` by file name: Letterboxd `ratings.csv` -> `RatedMovie`
  (stars x 2), movie-match `.toml`, or a saved `ratings.json` with its TMDB matches. Pure.
- `src/store.rs` `Store`: the user's `ratings.json`, `settings.json` (each front end's own
  type) and `not_interested.json` in one folder, the same files for the app and the
  website. Unreadable files are kept as `<name>.bad`.
- `src/resync.rs` re-sync: `merge` a fresh export into the saved ratings (keeps TMDB ids by
  title + year, ignoring case, same-titled films pairing by equal rating first; reports new / re-rated / removed as `RatingChange`s) and
  `ranking_changes` (films whose score changed, biggest first, then joined / left).
  `Resync` keeps the ranking from before a re-sync, compares once the new one finishes,
  and covers overlapping re-syncs. `update` applies a Letterboxd feed's recent ratings: adds and re-rates,
  never removes, keeps saved TMDB ids and rows in place. Pure.
- `src/letterboxd.rs` `LetterboxdClient::recent_ratings` reads a member's public RSS feed
  (`letterboxd.com/<username>/rss/`, no login; only the latest diary entries) via
  `parse_feed` (pure: rated films only, newest first, each with `tmdb:movieId`) and
  `parse_username` (name, `@name` or profile link). The app syncs after its first
  ranking (quietly) and from Settings / My ratings.
- `src/profile.rs` `RatedMovie` ratings file (title or `tmdb_id`, rating 0.5-10) and
  `TasteProfile` (every rated movie as a vector, plus the mean rating; liked >= 7 and
  disliked <= 4 only label explanations)
- `src/features.rs` `MovieDetails` -> field-weighted tokens (`FieldWeights`) and labels
- `src/tfidf.rs`  `Idf` table, unit-length `Vector`, cosine similarity
- `src/scoring.rs` scores (0-100) = predicted rating × 10, blended as `share × released +
  (1 − share) × unreleased`, `share = votes / (votes + 100)` (`blend`,
  `AUDIENCE_VOTES_HALF`). Released: audience score + `AudienceShift` prediction.
  Unreleased: the similarity rating + `TRACK_RECORD_NUDGE` × (track-record estimate −
  typical) (`nudged`). `Signals` carries the shift and `TrackRecords`;
  `score_detailed`, `explain` and `rank` take them (`Signals::default()` is similarity alone). `Breakdown::basis` labels a
  score Estimate / EarlyAudience / Audience by audience share (`ESTIMATE_BELOW`,
  `AUDIENCE_FROM`); `is_unusual` flags films whose closest rated movie is below
  `UNUSUAL_SIMILARITY` (chosen from real data) or with few neighbours. The similarity rating
  comes from the movie's 20 most similar rated movies (`predict`: weight = (similarity / closest)^2
  (`SIMILARITY_POWER`), whatever the rating; movies tied for the 20th place are all kept and
  split the places left, so file order never matters; the weighted average is blended with the overall
  average as (n x weighted + 5 x overall) / (n + 5) for n neighbours
  (`OVERALL_SHRINK`), so exactly the overall average with none). `score_detailed` (with
  reasons), `explain` (for `--explain`), `rank`. Pure.
- `src/filter.rs` browsing only, never changes a score: `filter_list` (title, genre, month,
  minimum score, hide unusual; keeps each film's place in the whole ranking; the limit
  applies before sorting, so "top 20 by date" is the 20 best matches; films marked not
  interested are left out before places are counted, and don't affect scoring) and
  `filter_ratings` (gives rows, since ratings are edited by row). Pure.
- `src/watch.rs` `WatchInfo`: the trailer to offer (YouTube; trailer over teaser, official,
  newest) and the services per country. Fetched per film on demand by
  `Fetcher::watch_info` (cached `WATCH_MAX_AGE`), as its own requests so a server too old
  for them breaks only this. Showing services must credit JustWatch (TMDB's terms). Pure.
- `src/shift.rs`  `AudienceShift`: the user's average difference from the audience plus a
  ridge-fitted shift per feature (`RIDGE`, light), solved in feature space by conjugate
  gradient (milliseconds for thousands of ratings; never build the n×n movie matrix).
  The exact dual solver stays for `evaluate`'s leave-one-out. Pure.
- `src/benchmark.rs` `--benchmark-movielens`: Movie Match against `Collaborative` (baseline,
  item k-NN, SVD with Surprise's defaults; SVD trains on stars and is seeded, so runs
  repeat) on a time split (each user's newest `TEST_SHARE` hidden). Movie Match's
  predictions go through `scoring::predict` + `breakdown`, the app's own path. Report:
  MAE/RMSE, per-user Spearman and NDCG@10, MAE by film popularity. Results in
  BENCHMARK.md. Pure.
- `src/cache.rs`  `DiskCache`: JSON files with expiry under `data/cache/` (gitignored).
  Callers save with `put_or_warn`: a failed cache write is a warning, not an error
- `src/fetch.rs`  `Fetcher`: TMDB client + cached movie details, keyed by
  `details_cache_key` (use it in tests, never a literal key). `details` fails on any
  failed id; `available_details` (used by the catalog) skips only ids TMDB answers
  404 for (`tmdb::is_not_found`), with one summary warning, and fails on other errors;
  `details_if_found` gives `None` per 404 and also fails on other errors;
  `filmographies` fails on non-404 errors (evaluation tools), `filmographies_or_skip`
  (ranking's track records) gives `None` for any failure, warns once, and stops asking
  TMDB after `MAX_FILMOGRAPHY_FAILURES`
- `src/dates.rs`  `Date`: `YYYY-MM-DD` calendar maths (unix days, months earlier). Pure.
- `src/catalog.rs` `Catalog`: shared movies and IDF, same for every user. Upcoming is
  first released today (local date) or later, optionally only films with a cinema
  release in `upcoming_region`; recent is the last `recent_months`, fetched in
  3-month slices with at least `recent_min_votes` votes; reference is `/movie/popular`.
  The cache key (`catalog_cache_key`) holds the options; the day is stored with the
  ids, and a list from another day is a miss, so each option set keeps one file
- `src/recommend.rs` per-user steps: `resolve` ratings to TMDB (`Resolved::ids` per input,
  in order; a given id TMDB answers 404 for becomes unmatched with id `None`, so one
  stale id can't fail every run), `rank_upcoming` and `explain_movie` (both fit the
  `AudienceShift` and fetch the catalog's track records, cached a month;
  `rank_upcoming_reporting` also reports each `Stage` for the app's progress text).
  `search_movies` lists TMDB's matches and `explain_movie_id` explains the one picked
  (the app's "Search any movie" tab; `None` on a 404). Both explain functions give a
  `MovieExplanation`; a movie the user rated is left out of its own prediction (profile and
  shift), and `your_rating` carries their rating. Futures must stay `Send` (the app runs them
  on a multi-threaded runtime): stream over owned items, not references.
- I/O lives only in `tmdb/`, `cache.rs`, `store.rs`, `fetch.rs`, `catalog.rs`, `recommend.rs`,
  `letterboxd.rs`.
- `src/tmdb/`     TMDB API client (`mod.rs`) and response types (`models.rs`)
- `tests/`        integration tests; builders in `tests/common/`, JSON in `tests/fixtures/`
- `app/`          desktop app crate `movie-match-app` (eframe/egui), binary `movie-match`.
  `app.rs` screens, `jobs.rs` background tasks, `store.rs` its settings (incl. API key)
  and app-data folder. UI only: logic goes in the library. Icon: `app/assets/make-icon.ps1` draws `icon.png` (window) and `icon.ico`
  (embedded in the exe by `app/build.rs` via winresource); edit the script, not the images.

- `server/`       server crate `movie-match-server` (axum): holds `TMDB_API_KEY` and answers
  the app's TMDB requests under `/tmdb` (`TmdbClient::via_server`, which sends no key),
  so users need no key. Only the paths and query parameters `TmdbClient` sends pass
  (`allowed`; keep it in step with the client), anything else is 403 (never 404, which
  the app reads as "no such movie"; `TmdbClient` reports one with `SERVER_REFUSAL`
  as its body as a server that needs updating); TMDB statuses pass through; 200s are cached for every
  user in `data/server-cache/`, each entry holding its exact path and parameters. Listens on
  `127.0.0.1:8765` by default. Nothing under `/tmdb` is signed in or limited, so with
  `--public-host` it's refused to anyone outside; the port itself must never be open to
  the internet.

- `server/src/accounts.rs` `Accounts`: `accounts.json` with names, emails, Argon2 password
  hashes, and sessions and reset codes stored only as SHA-256. An unreadable file is an error,
  never a fresh start (everyone's account would be gone). The first account is the
  owner's. Ids are never reused.
- `server/src/site.rs` `Site`: the pages, `/api/account*`, signing up / in / out, and
  `only_signed_in`, which gives each request its `Member` and their `Web` as extensions.
  Each account's files are in `users/<id>/`; the first account adopts a library from
  before accounts, so it needs `setup_code`, printed by `main`. Never rely on where a
  request came from for that. Password checks go through `guarded` (limited per address,
  and per account from outside), and wrong setup codes and taken names count as tries.
  Ranks + syncs accounts used lately every day. Signing in is in steps (`Step`): with a
  `Mailer`, a right password only gets a code sent, and `finish_code` starts the session.
  An account with an email never signs in without one, even with no mailer. An email is
  saved only once a code sent there was typed in. Each kind of email has its own limit,
  so strangers can't use up anyone's sign-in or forgotten-password codes; only sign-ups
  count towards the site-wide one. `forgot` answers the same whether or not the account
  exists. A reset link also forgets the email, for people who lost it.
- `server/src/codes.rs` `Codes`: codes waiting to be typed in and their `Purpose`, in
  memory, by a token only the asking browser has.
- `server/src/mail.rs` `Mailer`: SMTP over TLS from `SMTP_*`. Never log its password.
  Tests use `Inbox` in `server/tests/common/`.
- `server/src/limit.rs` `Limiter`: so many per key per time window.
- `server/src/web.rs` `Web`: one person's library. Its state is behind a mutex (never held
  across an `.await`) with the `Store` inside it, so every save holds the lock and a
  deleted account can't write. Ranks in the background (`RankingJob` ids drop replaced
  jobs). Handlers take `Extension<Arc<Web>>`, so one missing the sign-in layer fails. JSON
  API under `/api`; changes need the `x-movie-match` header, so other sites can't make
  them. `version` goes up when pages should reload.
- `server/src/lib.rs` `app` (what `main` serves; test through it) answers for the website
  only to IPs, one-word and home names (`HOME_ENDINGS`), `--allowed-host` and
  `--public-host`, so a site can't point its own domain here (DNS rebinding). `Visitor`
  says whether a request came from outside (public name, any `X-Forwarded-For`, or a
  sender that isn't private) and which address to count it by (the proxy's
  own, last, entry, believed only when the proxy is at home). `proxy_mistake` refuses proxies that hide either header. `/health`
  stays open to any name, and so does `/tmdb` at home: desktop apps already use them.
- `server/web/` the pages: plain HTML/CSS/JS built
  into the binary, no build step: keep wording in step with `app.rs`, and put outside
  text in as text (`h()`), never HTML. The address with no `#` is
  `homePage` for everyone; signed out, anything else is `signInPage`. A visitor's films come
  from `/api/in-cinemas` (`Services::in_cinemas`), which is open to anyone, so it asks TMDB
  once every few hours per country however many visitors there are. The country is
  `Visitor::country` (Cloudflare's `CF-IPCountry` behind `--public-host`, else the browser's
  language), with America for none or too few films (`Services::country_for`). With a ranking they come from
  `/api/in-cinemas/scored`: the person's own lists, so every film has a score; the best,
  plus the lowest few among widely seen films (`pick_in_cinemas`), to show lows too. Visitors can
  try it with a Letterboxd username (`/api/preview`, `Services::preview`): their recent
  feed is ranked like a library, one visitor at a time so members keep a turn, kept an
  hour by username and country, limited per address when it isn't kept, and site-wide only once it reaches a ranking. A new feature goes in the
  library first, then both front ends.

- `xtask/`        `cargo dev` (alias in `.cargo/config.toml`): release-builds the app and
  opens it. No local server: the app uses the server saved in its Settings (the home
  server). Std only.

## Commands
- Build: `cargo build`
- Build and open the app (release): `cargo dev`
- Run the website and server: `cargo run -p movie-match-server` (key from `TMDB_API_KEY` /
  `.env`), then open http://127.0.0.1:8765; the
  app's Settings → "Movie Match server", or the CLI's `--server`, points at it
- Run the desktop app: `cargo run -p movie-match-app` (release exe:
  `cargo build --release -p movie-match-app`)
- Format: `cargo fmt --all` (CI checks `cargo fmt --all -- --check`)
- Lint: `cargo clippy --workspace --all-targets -- -D warnings`
- Test: `cargo test --all`

## Rules
- Never print, log, or include the TMDB API key in errors or test fixtures.
  Don't commit `.env` or `data/liked_movies.toml`.
- Tests must not hit the network. Build `MovieDetails` values with the builders in
  `tests/common/` or use JSON fixtures for TMDB responses (`tests/fixtures/`).
- Keep scoring functions pure: no I/O, no randomness.
- Use `anyhow::Result` with `.context(...)` for errors; no `unwrap()`/`expect()` on
  file, env or network data.
- Default branch is `master`.
