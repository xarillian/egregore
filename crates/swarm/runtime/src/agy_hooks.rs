//! Asks the installed `agy` which hooks it loads from an environment that egregore built.

use std::process::Output;

use egregore_harness_adapters::loaded_hooks::{AntigravityHooks, HookListing};

use crate::agy::{ANSWERS_WITHIN, output_within};
use crate::sandbox::on_path;

/// Returns whether `agy` is on `PATH`.
#[must_use]
pub fn agy_is_installed() -> bool {
    on_path("agy").is_some()
}

/// Returns the version that `agy --version` prints, or `None` when it fails or takes over 30 seconds.
#[must_use]
pub fn agy_version() -> Option<String> {
    let output = output_within(&["agy", "--version"], ANSWERS_WITHIN, || true).ok()??;
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !version.is_empty()).then_some(version)
}

/// Returns whether the installed `agy` loads `hooks`. An `agy` that does not run, prints no JSON, or takes over 30
/// seconds does not load them.
#[must_use]
pub fn agy_listing(hooks: &AntigravityHooks) -> HookListing {
    let argv: Vec<&str> = hooks.listing_command().iter().map(String::as_str).collect();
    match output_within(&argv, ANSWERS_WITHIN, || true) {
        Ok(Some(output)) => serde_json::from_slice(&output.stdout)
            .map_or_else(|_| HookListing::NotLoaded(without_json(&output)), |reply| hooks.read_listing(&reply)),
        Ok(None) => HookListing::NotLoaded("the listing was stopped".to_owned()),
        Err(err) => HookListing::NotLoaded(err.into_reason()),
    }
}

/// Says how `agy` ended without a JSON reply, with the first line of its errors. The rest is its usage text.
fn without_json(output: &Output) -> String {
    let errors = String::from_utf8_lossy(&output.stderr);
    let said = errors.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("nothing on stderr");
    format!("it printed no JSON and ended with {} ({said})", output.status)
}
