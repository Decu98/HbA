//! Self-update from GitHub Releases. CI publishes `hba-<target>.zip|tar.gz` with the binary at the
//! archive root; the release tag is `v<Cargo.toml version>`.

use anyhow::Result;
use self_update::backends::github::Update;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn updater() -> Result<Update> {
    Ok(Update::configure()
        .repo_owner("Decu98")
        .repo_name("HbA")
        .bin_name("hba")
        .current_version(VERSION)
        .show_output(false)
        .show_download_progress(false)
        .no_confirm(true)
        .build()?)
}

/// The newest released version if it is newer than this build.
pub fn check() -> Result<Option<String>> {
    Ok(updater()?
        .get_newer_releases()?
        .latest()
        .map(|r| r.version().to_string()))
}

/// Downloads the release for this platform, verifies it against GitHub's published digest,
/// and replaces the running binary. The caller restarts the app.
pub fn apply() -> Result<String> {
    Ok(updater()?.update()?.version().to_string())
}

/// Starts the (now updated) binary again; the caller exits.
pub fn restart() -> Result<()> {
    std::process::Command::new(std::env::current_exe()?).spawn()?;
    Ok(())
}
