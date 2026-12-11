#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Classifier backends for Jev, local decision models via `chorus-decide`, and CLI harness voting.

pub mod chorus;
pub mod harness_vote;
pub mod jev;

use std::path::PathBuf;

use egregore_domain::error::{Error, Result};

/// Resolves `$<env_var>/egregore/<leaf>`, falling back to `$HOME/<fallback_under_home...>/egregore/<leaf>`.
pub(crate) fn xdg_path(env_var: &str, fallback_under_home: &[&str], leaf: &str, purpose: &str) -> Result<PathBuf> {
    if let Ok(xdg) = std::env::var(env_var)
        && !xdg.is_empty()
    {
        return Ok(PathBuf::from(xdg).join("egregore").join(leaf));
    }
    let home = std::env::var("HOME")
        .map_err(|err| Error::Config(format!("neither {env_var} nor HOME is set for {purpose}: {err}")))?;
    let mut path = PathBuf::from(home);
    for segment in fallback_under_home {
        path.push(segment);
    }
    Ok(path.join("egregore").join(leaf))
}
