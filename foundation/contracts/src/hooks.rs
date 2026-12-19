//! Shared hook verdict and secret-scanner failure types across Egregore pillars.

/// Result of evaluating a hook rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookVerdict {
    Allow,
    /// Allows the action and shows the agent a message it should read, such as advisory lint results.
    AllowWithNotice(String),
    Refuse(String),
}

/// Why a secret scanner produced no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanFailure {
    /// The scanner is not installed, so nothing can be checked.
    NotInstalled,
    /// The scanner ran and failed, so its answer cannot be trusted.
    Failed(String),
}

/// Says why text bound for a forge cannot be checked, and how to fix that. `egregore diagnose` fails with it too.
pub const BETTERLEAKS_MISSING: &str = "betterleaks is not installed, so text bound for a forge or tracker cannot be \
     checked for secrets. Install it with `brew install betterleaks`.";
