//! The keys that egregore uses, on the Config page, and the request that takes over the window to unlock a password
//! manager. Both are native, so that what is typed in them reaches no mod, no shared state, and no log. The daemon holds
//! the keys: the window sends it what is typed and never gets a value back.
mod place;

#[cfg(unix)]
mod desk;
#[cfg(unix)]
mod request;
#[cfg(unix)]
mod rows;
#[cfg(unix)]
mod state;
#[cfg(unix)]
mod undo;
#[cfg(not(unix))]
mod unsupported;
#[cfg(unix)]
mod widgets;
#[cfg(unix)]
mod words;

pub(crate) use place::{components, left, reserve, spot};
#[cfg(unix)]
pub(crate) use state::ConfigKeys;
#[cfg(not(unix))]
pub(crate) use unsupported::ConfigKeys;
