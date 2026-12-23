//! Shared hook verdict and secret-scanner failure types across Egregore subsystems.

/// Result of evaluating a hook rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookVerdict {
    Allow,
    /// Allows the action and shows the agent a message it should read, such as advisory lint results.
    AllowWithNotice(String),
    Refuse(String),
}

/// Where CI repeats a code quality check, so a change made without the hooks still meets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CiCheck {
    /// A CI step runs the `.githooks/` script itself.
    GitHook,
    /// A CI step runs `egregore verify`, which runs the manifest's `verify_cmd`.
    Verify,
    /// Review triage holds a pull request that changes a guardrailed path, and a CI step runs any `guard_cmd`.
    Guardrails,
}

/// What a hook is for, which decides whether CI must repeat it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    /// Checks code quality. `egregore diagnose` fails when CI does not repeat it.
    Quality(CiCheck),
    /// Stops an action that CI would see too late.
    Safety,
    /// Checks the text of a commit or a pull request.
    Authoring,
    /// Helps the agent work and checks nothing.
    Support,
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
