//! Runs the Movie Match server. The TMDB key comes from `TMDB_API_KEY` (or `.env`), and how
//! to send sign-in codes from the variables in [`Mailer::from_env`].

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use movie_match::cache::DiskCache;
use movie_match::config::Config;
use movie_match::letterboxd::LetterboxdClient;
use movie_match::tmdb::TmdbClient;
use movie_match_server::accounts::Accounts;
use movie_match_server::mail::Mailer;
use movie_match_server::site::Site;
use movie_match_server::web::Services;
use movie_match_server::{app, Names, Server, TMDB_URL};

/// Serve the Movie Match website, and answer the desktop app's TMDB requests with this
/// server's API key.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Address to listen on. The default only accepts connections from this computer.
    #[arg(long, default_value = "127.0.0.1:8765")]
    listen: SocketAddr,

    /// Where TMDB answers are cached between runs.
    #[arg(long, default_value = "data/server-cache")]
    cache_dir: PathBuf,

    /// Where the website keeps its accounts, and their ratings and settings. Back this up.
    #[arg(long, default_value = "data/web")]
    data_dir: PathBuf,

    /// Another name the website is opened by, such as a domain of yours (repeatable). IP
    /// addresses, single-word names and home ones like .local or .lan always work; others
    /// are refused, so websites can't get in by pointing their own domain here. Doesn't
    /// affect the desktop app.
    #[arg(long = "allowed-host", value_name = "NAME")]
    allowed_hosts: Vec<String>,

    /// The website's name on the internet, such as movies.example.com, when it's behind a
    /// proxy or tunnel that handles HTTPS and adds X-Forwarded-For. The desktop app's TMDB
    /// requests are then answered only on the home network.
    #[arg(long, value_name = "NAME")]
    public_host: Option<String>,

    /// The most accounts the website takes on.
    #[arg(long, default_value_t = 100)]
    max_accounts: usize,

    /// Print a link that sets a new password for this account and forgets its email address,
    /// then stop. For an owner who can't sign in. Stop the server first.
    #[arg(long, value_name = "USERNAME")]
    reset_password: Option<String>,

    /// Don't cache TMDB answers.
    #[arg(long)]
    no_cache: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(name) = &cli.reset_password {
        let code = Accounts::open(&cli.data_dir)?.start_reset_for(name)?;
        println!("Start the server, then open this page on it within a day: /#reset/{code}");
        return Ok(());
    }
    let config = Config::from_env()?;
    let cache = (!cli.no_cache).then(|| DiskCache::new(&cli.cache_dir));
    if let Err(err) = std::fs::create_dir_all(&cli.data_dir) {
        // The desktop app's requests still work, so it's no reason to stop.
        eprintln!(
            "warning: the website can't save ratings: could not create {}: {err}. Give \
             --data-dir a folder this server can write to.",
            cli.data_dir.display()
        );
    }
    let services = Services::new(
        TmdbClient::new(config.tmdb_api_key.clone()),
        LetterboxdClient::default(),
        (!cli.no_cache).then(|| cli.cache_dir.join("web")),
    );
    // After `Config`, which reads `.env`.
    let mailer = Mailer::from_env()?;
    if mailer.is_none() && cli.public_host.is_some() {
        eprintln!(
            "warning: the website is on the internet with only passwords. Set SMTP_HOST, \
             SMTP_USERNAME and SMTP_PASSWORD to also ask for a code sent by email."
        );
    }
    let site = Site::new(services, cli.data_dir, cli.max_accounts, mailer)?;
    tokio::spawn(Arc::clone(&site).keep_fresh());
    let server = Server::new(config.tmdb_api_key, TMDB_URL.to_string(), cache)?;
    let listener = tokio::net::TcpListener::bind(cli.listen)
        .await
        .with_context(|| format!("could not listen on {}", cli.listen))?;
    if !cli.listen.ip().is_loopback() {
        eprintln!(
            "warning: listening beyond this computer. Anyone who can reach {} directly can use \
             this server's TMDB key, so never open that port to the internet: put a proxy or \
             tunnel in front, and start with --public-host.",
            cli.listen
        );
    }
    eprintln!(
        "Movie Match server on http://{} (open it in a browser, or set it as the server \
         in the app)",
        cli.listen
    );
    if let Some(code) = site.setup_code() {
        eprintln!(
            "The website has no accounts yet. The first is the owner's, and asks for this setup \
             code: {code}"
        );
    }
    let names = Names {
        allowed: cli.allowed_hosts,
        public: cli.public_host,
    };
    let app = app(Arc::new(server), site, names);
    let app = app.into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app).await.context("server stopped")
}
