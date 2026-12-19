//! Runs the Movie Match server. The TMDB key comes from `TMDB_API_KEY` (or `.env`).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use movie_match::cache::DiskCache;
use movie_match::config::Config;
use movie_match::letterboxd::LetterboxdClient;
use movie_match::store::Store;
use movie_match::tmdb::TmdbClient;
use movie_match_server::web::Web;
use movie_match_server::{app, Server, TMDB_URL};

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

    /// Where the website keeps the user's ratings and settings. Back this up.
    #[arg(long, default_value = "data/web")]
    data_dir: PathBuf,

    /// Another name the website is opened by, such as a domain of yours (repeatable). IP
    /// addresses, single-word names and home ones like .local or .lan always work; others
    /// are refused, so websites can't get in by pointing their own domain here. Doesn't
    /// affect the desktop app.
    #[arg(long = "allowed-host", value_name = "NAME")]
    allowed_hosts: Vec<String>,

    /// Don't cache TMDB answers.
    #[arg(long)]
    no_cache: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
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
    let site = Web::new(
        TmdbClient::new(config.tmdb_api_key.clone()),
        LetterboxdClient::default(),
        Store::new(&cli.data_dir),
        (!cli.no_cache).then(|| cli.cache_dir.join("web")),
    );
    tokio::spawn(Arc::clone(&site).keep_fresh());
    let server = Server::new(config.tmdb_api_key, TMDB_URL.to_string(), cache)?;
    let listener = tokio::net::TcpListener::bind(cli.listen)
        .await
        .with_context(|| format!("could not listen on {}", cli.listen))?;
    if !cli.listen.ip().is_loopback() {
        eprintln!(
            "warning: listening beyond this computer. Anyone who can reach {} can use the \
             website and this server's TMDB key: there's no login or rate limiting yet.",
            cli.listen
        );
    }
    eprintln!(
        "Movie Match server on http://{} (open it in a browser, or set it as the server \
         in the app)",
        cli.listen
    );
    axum::serve(listener, app(Arc::new(server), site, cli.allowed_hosts))
        .await
        .context("server stopped")
}
