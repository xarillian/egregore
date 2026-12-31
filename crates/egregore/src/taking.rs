//! Whether the daemon takes the operator's actions on issues and pull requests now.

use egregore_factory_rules::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Taking {
    Starting,
    Open,
    Stopping,
}

impl Taking {
    /// Returns an error that says why no action is taken now.
    pub(crate) fn check_open(self) -> Result<()> {
        match self {
            Self::Open => Ok(()),
            Self::Starting => Err(Error::Validation("The daemon is starting.".to_owned())),
            Self::Stopping => Err(Error::Validation("The daemon is stopping.".to_owned())),
        }
    }
}
