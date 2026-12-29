#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Issue tracker and code forge adapters for GitHub, GitLab, and Linear.

mod feedback;
pub mod forgejo;
pub mod github;
pub mod gitlab;
pub mod http;
pub mod linear;
#[cfg(test)]
mod round_trip_tests;
