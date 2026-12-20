# movie-match

Predicts how much you'll like upcoming and recent films, out of 100, from your own
ratings, and explains every score.

Written in Rust. Movie data comes from [TMDB](https://www.themoviedb.org/).

- **Ranks** upcoming and recent releases by your predicted rating.
- **Explains** each score: the films you rated that it resembles, the cast and crew's
  track record, and how your taste differs from the audience's.
- **Scores any movie** you search for.
- **Syncs with Letterboxd:** import your CSV export once, then your username keeps it up
  to date, and it shows how new ratings moved your lists.

It runs as a website you host, a desktop app or a command-line tool.

On MovieLens, predicting each user's newest ratings from their older ones, it has a lower
average error than a baseline, item k-NN and SVD: 1.28 points on the 1–10 scale, against
1.36 for the best of those. That overall lead depends on the audience score; without it,
the lead holds only for films with few ratings. See [BENCHMARK.md](BENCHMARK.md) for the
method and caveats.

## Website

The same screens as the desktop app, on your phone or any browser. The server does the
ranking and keeps the ratings of everyone with an account.

```bash
cargo run --release -p movie-match-server
```

It needs a TMDB key in `.env` (see [Command line](#command-line)). Open
http://127.0.0.1:8765, make the first account with the setup code the server printed, and
import your Letterboxd `ratings.csv`, or the desktop app's `ratings.json` to bring its
TMDB matches along. To reach it from other devices, see
[Running a Movie Match server](#running-a-movie-match-server).

- It ranks your lists again every day, and picks up new Letterboxd ratings if you add
  your username under Settings.
- The homepage shows what Movie Match does, with films just out or coming soon. Visitors
  see ones in US cinemas, and once you're signed in they're your best matches, scored.
- Everyone who makes an account has their own ratings, settings and lists. Anyone who can
  open the site can make one, up to `--max-accounts` (100).
- The **first account is the owner's**, so it needs a setup code from the server's log (in
  Docker, `docker compose logs`). It can delete other accounts and make links for
  people who can't sign in, under Settings. If the website was used before it had
  accounts, the first one gets those ratings.
- With [sign-in codes](#sign-in-codes) set up, signing in on a new browser also takes a
  code sent by email.
- Accounts, ratings and settings are in `data/web/` (`--data-dir`). **Back up that
  folder**; everything else is downloaded again when needed. Passwords are stored only as
  Argon2 hashes.
- The owner can't sign in? Stop the server, run it once with `--reset-password <username>`
  and the same `--data-dir`, and open the link it prints after starting it again. It sets
  a new password and forgets the account's email address.

## Desktop app

A Windows/macOS/Linux app with posters, filters and Letterboxd sync on top of what the
CLI does.

1. Install [Rust](https://rustup.rs), then build and run it:

   ```bash
   cargo run --release -p movie-match-app
   ```

2. **Settings:** paste your free TMDB API key (https://www.themoviedb.org/settings/api),
   or enter the address of a [Movie Match server](#running-a-movie-match-server) and skip
   the key. A `TMDB_API_KEY` in `.env` works too.
3. **Import:** choose your Letterboxd `ratings.csv` (Letterboxd → Settings → Import &
   Export → Export your data), or drag it onto the window. Star ratings are doubled to
   the 1–10 scale. A movie-match `.toml` ratings file also works, and so does
   `movie-match.exe path\to\ratings.csv` (or "Open with").
4. **Stay in sync (optional):** add your Letterboxd username under Settings. Each time
   the app starts, after the first ranking, it reads your public Letterboxd feed (no
   password) and adds or updates your latest ratings. The feed holds only your most
   recent diary entries, so import the CSV once for your full history; ratings you
   delete on Letterboxd are only removed by a CSV re-sync.

Screens:
- **Upcoming:** upcoming releases ranked for you, with posters, scores, the closest
  movie you rated and why. Filter by title, genre, release month or score, hide films
  unlike anything you've rated, sort by match, release date or title, and show the top
  20/50/all. **Reload** (reuse downloads) or **Re-download** (fresh data from TMDB).
  **Why this score?** opens the full breakdown. **Not interested** hides a film from
  your lists; **Show not interested** brings it back. **Trailer & where to watch** links
  the trailer and lists the services that have the film in your country (from JustWatch,
  through TMDB).
- **Recent:** the same for films released in the last months, scored mostly from
  their audience score adjusted to your taste.
- **Search any movie:** search TMDB, pick a result, and see its predicted rating and
  how it was worked out (the CLI's `--explain`). For a movie you've rated, your rating
  is shown next to the prediction, which leaves it out as if you hadn't seen it.
- **My ratings:** what each rating matched on TMDB. Filter by title or group (liked, in
  between, disliked, not matched) and sort by rating, title or release date. **Fix** a
  wrong or missing match by pasting the TMDB link or id. **Re-sync from Letterboxd** with
  a newer `ratings.csv`: matches already found (or fixed) are kept, and it shows which
  ratings are new, re-rated or removed, then how scores moved on Upcoming and Recent.
  **Sync recent ratings** does the same from your Letterboxd feed (adds and updates
  only).
- **Settings:** a Movie Match server or an API key, your Letterboxd username, how many
  pages of upcoming, recent and popular movies to use, an optional country for cinema
  releases, whether to reuse downloads, and clearing downloaded data.

Everything is kept on your computer in the app-data folder (`%APPDATA%\movie-match\data`
on Windows): `settings.json` (including the API key), `ratings.json` (your imported
ratings, with the TMDB ids found so later starts skip the title searches) and `cache/`.

To make a downloadable build, `cargo build --release -p movie-match-app` produces a single
`target/release/movie-match.exe`. Pushing a tag like `v0.1.0` runs
`.github/workflows/release.yml`, which builds it on Windows and attaches it to a GitHub
release. The exe isn't code-signed, so Windows SmartScreen or Smart App Control may warn
before the first run.

## Running a Movie Match server

The server is the [website](#website), and also holds the TMDB API key for the desktop
app, so people using the app don't need their own. For the app it answers only the TMDB
requests the app makes, and caches the answers for everyone.

```bash
cargo run --release -p movie-match-server    # uses TMDB_API_KEY from .env; listens on 127.0.0.1:8765
```

Then set **Settings → Movie Match server** in the app to `http://127.0.0.1:8765`, or run
the CLI with `--server http://127.0.0.1:8765`.

**On another machine,** such as a home server, add `--listen 0.0.0.0:8765` to accept
connections from the network, and use that machine's address in the app or a browser.
Open the website by IP address, a one-word name or a home one such as `.local` or `.lan`.
Any other name needs `--allowed-host`, which keeps other websites from getting in by
pointing their own domain at it; the desktop app works by any name. `/health` answers
`ok`, for uptime monitors. In a container, give `--data-dir` a folder that's kept, such as
a mounted one.

**On the internet,** put it behind a tunnel or reverse proxy that handles HTTPS, such as
Cloudflare Tunnel or Caddy:

1. Set up [sign-in codes](#sign-in-codes) and make the owner's account.
2. Start the server with `--public-host movies.example.com`, the name people will open, and
   point the proxy at it. The proxy **must pass on the `Host` header and add the visitor's
   address to `X-Forwarded-For`**. Those two do it by themselves; nginx needs telling:

   ```nginx
   proxy_set_header Host $host;
   proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
   proxy_set_header X-Forwarded-Proto $scheme;
   ```

   Otherwise everyone on the internet looks like they're at home, and can use your TMDB
   key. Signing in through such a proxy is refused, with a message saying what's missing.
3. Never open port 8765 itself to the internet. The desktop app's requests use your TMDB
   key without a sign-in, and the server tells visitors from home ones by what the proxy
   adds.

With `--public-host` the desktop app's requests are answered only at home, sign-in cookies
are sent only over HTTPS, and wrong passwords and new accounts are limited per visitor.
Signing in to one account from the internet also stops for up to an hour after 50 wrong
passwords, but not at home or where you're already signed in.

### Sign-in codes

Add a mail server to `.env` and restart the server, and everyone needs a code sent by email
as well as their password:

```bash
SMTP_HOST=smtp.gmail.com
SMTP_USERNAME=you@gmail.com
SMTP_PASSWORD=your_app_password
```

Any mail server that takes TLS on port 465 works. For Gmail, turn on 2-Step Verification
and make an [app password](https://myaccount.google.com/apppasswords); your own password
won't work. Set `EMAIL_FROM` too if the username isn't an email address.

- Signing up confirms an email address. Accounts from before are asked for one the next
  time they sign in.
- Codes have 8 digits, work once, within 10 minutes and only in the browser that asked, and
  stop after 5 wrong tries. A sign-in lasts 60 days.
- "Forgot your password?" sends a code for choosing a new one, so whoever can read
  someone's email can get into their account.
- Accounts that have an email address always need a code: without a working mail server,
  nobody signs in to them on a new browser. If it can't be fixed, take the `SMTP_` lines
  out of `.env` and use `--reset-password` ([above](#website)).
- Addresses are kept in `accounts.json`. The owner's Settings don't show them.

**Updating it:** the website is part of the server, so it needs an update for anything
new. The desktop app does its own scoring, so for the app the server only needs one when the app starts making a new kind of TMDB request: until
then it refuses that request with a 403, and the app says the server needs updating.

## Command line

1. Install Rust: https://rustup.rs
2. Get a free TMDB API key: https://www.themoviedb.org/settings/api
3. Set up your local files:

   ```bash
   cp .env.example .env                                   # then paste your API key in
   cp data/liked_movies.example.toml data/liked_movies.toml   # then list your movies
   ```

   Each entry needs a `title` (plus `year` to pick the right one) or an exact `tmdb_id`,
   and an optional `rating` from 0.5 to 10. Unrated entries count as 10/10 favourites.
   Every rating counts: a release similar to movies you rated highly scores high, and
   one similar to movies you rated low scores low. The example file shows every option.

4. Run it:

   ```bash
   cargo run
   ```

   Options: `--recent` ranks recent releases instead, `--region US` keeps upcoming films
   with a cinema release in that country, `--pages 3` rates more upcoming releases (20
   per page), `--reference-pages 10` uses more popular movies to judge how rare each
   feature is, `-n 50` shows more results. Downloads are cached in `data/cache/` (movie
   lists for a day, movie details for 3 days, people's filmographies for 30);
   `--refresh` re-downloads and `--no-cache` skips the cache.

   `--explain "By Any Means"` shows how one movie's score was worked out: its 20 nearest
   rated movies with similarity, weight, your rating and shared features (any title TMDB
   can find works). See `cargo run -- --help`.

   Sample output:

   ```
     72  Some Upcoming Movie [2026-12-18]
          like Arrival (10/10): director Denis Villeneuve, keyword "alien contact"
          but resembles Some Movie, which you rated 3/10
   ```

## Development

```bash
cargo dev                                                  # build the app (release) and open it
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --all                                           # never touches the network
```

## How scoring works

1. **Features.** Each movie becomes a set of labeled tokens from TMDB: genres, keywords,
   directors, writers and the top 5 billed actors (`genre:878`, `kw:4379`, `dir:137427`, …).
2. **Field weights.** Each field has an importance: genre 2.0, keyword 1.5, director 3.0,
   writer 2.0, lead actor 2.0 (the n-th billed actor gets 2.0 / n). TMDB's mood tags
   ("aggressive", "farcical", …, see `TONE_KEYWORDS`) count only 0.4, since they describe
   feel rather than content. See `FieldWeights`.
3. **Rarity (IDF).** Each token is also weighted by how rare it is across the shared
   catalog (upcoming and recent releases plus a few pages of popular movies), using
   `ln((1 + N) / (1 + df)) + 1`. Sharing a director counts far more than sharing "Drama".
4. **Similarity rating.** Every rated movie is kept as its own vector. For each release
   separately, the 20 rated movies most similar to it are picked by similarity alone,
   whatever you rated them, so a sci-fi release is judged by your sci-fi-like ratings
   and a drama by your drama-like ones. Each neighbour's **weight** is its similarity
   divided by the closest one's, **squared**: the closest counts 1.0, one half as
   similar counts 0.25 (raw similarities between different films are tiny, often under
   0.1, so only their ratios matter). A low rating counts as much as an equally similar
   high one. Rated movies tied for the last of the 20 places (say 60 dramas a release
   shares only "Drama" with) are all kept and split the places left, so the order of
   your ratings file never matters.

   The similarity rating is the weighted average of those neighbours' ratings, blended
   with your overall average only by **how many** neighbours there are:
   `(n × weighted average + 5 × your overall average) / (n + 5)`. With the full 20
   neighbours your overall average is a fifth of it; with one stray overlap it's most
   of it, so one film can't decide a score; a release sharing nothing gets exactly
   your average.
5. **Track record.** A film's likely audience score is estimated from its directors',
   writers' and top 3 actors' **earlier** films (`quality.rs`), and the similarity
   rating is nudged by how far that sits from the typical film's:
   `+ 1.0 × (estimate − typical)`. This is the **unreleased** formula.
6. **Audience and your shift.** Once a film has TMDB audience votes, the **released**
   formula is its audience score plus your usual difference from the audience for films
   like it: your average difference plus a shift per genre, director, writer, actor and
   keyword, learned from your rated films by ridge regression (`shift.rs`). The raw
   audience score is never used alone: people rate on different scales.
7. **Blend.** The score is `share × released + (1 − share) × unreleased` with
   `share = votes / (votes + 100)`, so a festival film with 10 votes is mostly the
   unreleased formula and one with 5,000 almost all the released one. Tested by
   leave-one-out on MovieLens (610 users), this misses by 1.26 points on average
   against 1.36 for similarity alone, and orders each user's films about twice as well.
   Against standard recommenders (baseline, item k-NN, SVD) on a time split, see
   [BENCHMARK.md](BENCHMARK.md). `--explain` prints the breakdown. Constants live in
   `scoring.rs`.
8. **Explanation.** The output names the most similar liked movie and the three shared
   features that contributed most, plus the most similar disliked movie among the 20.

The movie lists and the rarity table are the same for every user, so
they're built once (`Catalog`) and only the rated movies are per user. Movies you've
rated are never recommended back to you.

A score is your predicted rating out of 100, so it's on the same scale as your own
ratings: if you rate most films 7+, most scores will be 70+ too. Read them as a
ranking against each other.

## Project layout

```
.
├── Cargo.toml                  # library + CLI crate, and the workspace
├── app/                        # desktop app crate (egui), builds movie-match.exe
│   ├── assets/                 # icon.png (window), icon.ico (exe), make-icon.ps1
│   ├── build.rs                # embeds icon.ico in the exe on Windows
│   └── src/
│       ├── main.rs             # window setup
│       ├── app.rs              # state and screens
│       ├── jobs.rs             # runs library calls in the background
│       └── store.rs            # the app's settings and app-data folder
├── server/                     # Movie Match server crate (axum): website and TMDB key
│   ├── src/lib.rs              # allowed requests, shared cache, TMDB pass-through
│   ├── src/web.rs              # one person's library: state, ranking and JSON API
│   ├── src/site.rs             # the website: pages, signing in, whose library to use
│   ├── src/accounts.rs         # accounts, passwords and sessions (accounts.json)
│   ├── src/codes.rs            # codes sent by email, and what each is for
│   ├── src/mail.rs             # sending email (SMTP)
│   ├── src/main.rs             # command line: --listen, --data-dir, --public-host, …
│   ├── web/                    # the pages: plain HTML, CSS and JavaScript
│   └── tests/                  # both, against local TMDB and Letterboxd stand-ins
├── xtask/                      # `cargo dev`: builds and opens the app
├── .cargo/config.toml          # the `cargo dev` alias
├── src/
│   ├── main.rs                 # CLI entry point
│   ├── lib.rs                  # library root (modules below)
│   ├── config.rs               # settings from env / .env
│   ├── import.rs               # Letterboxd ratings.csv import
│   ├── resync.rs               # re-sync: rating changes and how rankings moved (pure)
│   ├── letterboxd.rs           # recent ratings from a public Letterboxd RSS feed
│   ├── store.rs                # the user's saved files: ratings, settings, hidden films
│   ├── profile.rs              # ratings file + taste profile (liked / disliked)
│   ├── features.rs             # movie -> field-weighted feature tokens + labels
│   ├── tfidf.rs                # IDF table, vectors, cosine similarity
│   ├── scoring.rs              # scores, explanations and ranking (pure)
│   ├── filter.rs               # filtering and sorting the lists and ratings (pure)
│   ├── watch.rs                # picks the trailer and services to show (pure)
│   ├── shift.rs                # your per-feature difference from the audience (pure)
│   ├── quality.rs              # track records from cast and crew's earlier films (pure)
│   ├── dates.rs                # YYYY-MM-DD calendar maths (pure)
│   ├── evaluate.rs             # leave-one-out evaluation against your ratings (pure)
│   ├── movielens.rs            # MovieLens ratings for evaluating across users (pure)
│   ├── benchmark.rs            # vs baseline, item k-NN and SVD on MovieLens (pure)
│   ├── cache.rs                # JSON file cache with expiry
│   ├── fetch.rs                # TMDB client + cached movie details
│   ├── catalog.rs              # shared upcoming/recent/popular movies and rarity table
│   ├── recommend.rs            # per user: resolve ratings, rank, search, explain
│   └── tmdb/
│       ├── mod.rs              # TMDB API client
│       └── models.rs           # TMDB response types
├── tests/
│   ├── scoring.rs              # scoring, dislikes, explanations, ranking
│   ├── filter.rs               # list and ratings filters and sort orders
│   ├── watch.rs                # trailer and service picks, outdated-server message
│   ├── two_case.rs             # audience shift, track-record nudge, vote blend
│   ├── quality.rs              # track-record estimates
│   ├── evaluate.rs             # leave-one-out evaluation
│   ├── movielens.rs            # MovieLens file parsing
│   ├── benchmark.rs            # split, baseline, item k-NN, SVD, report
│   ├── features.rs             # feature extraction and TF-IDF
│   ├── profile.rs              # ratings file parsing and validation
│   ├── cache.rs                # disk cache behaviour
│   ├── import.rs               # Letterboxd CSV parsing
│   ├── resync.rs               # re-sync merge and ranking changes
│   ├── letterboxd.rs           # feed parsing, usernames, feed updates
│   ├── store.rs                # saving, loading and unreadable files
│   ├── movie_ids.rs            # TMDB links and ids
│   ├── dates.rs                # release windows and date maths
│   ├── catalog.rs              # loading the catalog when some ids are gone
│   ├── discover.rs             # country codes and the discover query
│   ├── recommend.rs            # search, explain, resolve and rank against a TMDB stand-in
│   ├── tmdb_errors.rs          # TMDB errors never reveal the API key
│   ├── tmdb_proxy.rs           # test clients bypass proxy env vars
│   ├── common/                 # test movie builders, local TMDB stand-in server
│   └── fixtures/               # sample TMDB response and Letterboxd feed
├── data/
│   └── liked_movies.example.toml
├── docs/                       # the benchmark chart
├── .github/workflows/ci.yml    # format, lint and test on every PR and push to master
├── .github/workflows/release.yml # Windows exe on every v* tag
├── .github/workflows/agent.yml # agent review on every PR
├── BENCHMARK.md                # Movie Match vs standard recommenders
├── CLAUDE.md                   # notes for AI coding agents
└── .env.example
```

## Roadmap

Done:

- [x] Scores from genres, keywords, cast and crew, with an explanation for each
- [x] Cast and crew track records for unreleased films
- [x] Audience scores adjusted to your taste for released ones
- [x] Desktop app, with search for any movie
- [x] Letterboxd import, re-sync and username sync, showing what changed
- [x] Server, so the app needs no TMDB key
- [x] Benchmark against standard recommenders
- [x] Filtering and sorting for the lists and your ratings, and hiding films
- [x] Trailers and where to watch
- [x] Website, with accounts and rate limiting so it can be used away from home

Next:

- [ ] News links
- [ ] Release alerts for high-scoring upcoming films

Maybe later:

- [ ] Track predicted against actual ratings over time
- [ ] General recommendations (released movies you haven't seen)
- [ ] Tune field weights against MovieLens ratings
- [ ] Import from Trakt
- [ ] Optional LLM pass for nuanced scores with a short explanation

Tried and left out: plot-summary similarity with text embeddings (MiniLM). Blended
into the similarity rating it improved MovieLens accuracy by only about 0.02 points,
too little for the extra model and download.
