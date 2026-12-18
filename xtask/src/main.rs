//! `cargo dev`: builds the desktop app (release) and opens it. The app uses the
//! Movie Match server saved in its Settings (e.g. one on a home server), so no local
//! server is started; run one with `cargo run -p movie-match-server` if needed.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    match dev() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn dev() -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("xtask isn't inside the workspace")?;
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let built = Command::new(&cargo)
        .current_dir(root)
        .args(["build", "--release", "-p", "movie-match-app"])
        .status()
        .map_err(|err| format!("could not run cargo: {err}"))?;
    if !built.success() {
        return Err("the build failed (is the app still open? close it and retry)".into());
    }

    let app = env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| root.join("target"), PathBuf::from)
        .join("release")
        .join(format!("movie-match{}", env::consts::EXE_SUFFIX));
    eprintln!("Opening the app.");
    Command::new(app)
        .current_dir(root)
        .status()
        .map(|status| eprintln!("The app closed ({status})."))
        .map_err(|err| format!("could not start the app: {err}"))
}
