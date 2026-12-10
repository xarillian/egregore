//! Configuration, model fallback chain, and terminal identification for the demiurge agent.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::daemon::effect::EffectKey;
use crate::error::{Error, Result};
use crate::labels::Priority;
use crate::ports::TerminalInfo;

/// Fixed terminal name for the long-lived demiurge agent.
pub const DEMIURGE_TERMINAL_NAME: &str = "egregore-demiurge";

/// Fixed terminal name for the daemon that `egregore` starts under the demiurge.
pub const DAEMON_TERMINAL_NAME: &str = "egregore";

/// Terminal label key marking the demiurge role without claiming a harness slot.
pub const DEMIURGE_ROLE_LABEL: &str = "egregore.role";

/// Terminal label value marking the demiurge role.
pub const DEMIURGE_ROLE_VALUE: &str = "demiurge";

/// Default wait window in minutes before spec hand-over proceeds without a demiurge review.
pub const DEFAULT_SPEC_REVIEW_MINUTES: u64 = 15;

/// Default interval in minutes between demiurge factory watch passes.
pub const DEFAULT_WATCH_MINUTES: u64 = 15;

/// Effect kind recording when a demiurge terminal launched, or when the daemon first saw it.
pub const DEMIURGE_LAUNCH: &str = "demiurge-launch";

/// Effect kind recording a watch prompt the daemon sent the demiurge.
const DEMIURGE_WATCH: &str = "demiurge-watch";

/// Single model entry in `[demiurge.models.<harness>]`, either a bare model name or `{ model, mode }`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum DemiurgeModelEntry {
    Name(String),
    Detailed {
        model: String,
        #[serde(default)]
        mode: Option<String>,
    },
}

impl DemiurgeModelEntry {
    /// Returns the configured model identifier.
    #[must_use]
    pub fn model(&self) -> &str {
        match self {
            Self::Name(model) | Self::Detailed { model, .. } => model,
        }
    }

    /// Returns the optional harness-specific agent mode.
    #[must_use]
    pub fn mode(&self) -> Option<&str> {
        match self {
            Self::Name(_) => None,
            Self::Detailed { mode, .. } => mode.as_deref(),
        }
    }
}

/// Concrete `(harness, model, mode)` candidate considered when launching the demiurge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemiurgeModelCandidate {
    pub harness: String,
    pub model: String,
    pub mode: Option<String>,
}

/// Machine-level configuration for `[demiurge]` in `~/.config/egregore/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DemiurgeConfig {
    pub harness: Option<String>,
    #[serde(default)]
    pub effort: String,
    #[serde(default)]
    pub models: BTreeMap<String, Vec<DemiurgeModelEntry>>,
    #[serde(default = "default_review_passes")]
    pub review_passes: Vec<String>,
    #[serde(default = "default_thorough_priorities")]
    pub thorough_priorities: Vec<String>,
    #[serde(default = "default_spec_review_minutes")]
    pub spec_review_minutes: u64,
    #[serde(default = "default_watch_minutes")]
    pub watch_minutes: u64,
}

impl Default for DemiurgeConfig {
    fn default() -> Self {
        Self {
            harness: None,
            effort: String::new(),
            models: BTreeMap::new(),
            review_passes: default_review_passes(),
            thorough_priorities: default_thorough_priorities(),
            spec_review_minutes: DEFAULT_SPEC_REVIEW_MINUTES,
            watch_minutes: DEFAULT_WATCH_MINUTES,
        }
    }
}

impl DemiurgeConfig {
    /// Validates numeric bounds and model entry syntax without failing missing per-harness defaults.
    ///
    /// Missing model lists for custom harnesses are reported by [`Self::candidates`] so `egregore diagnose` can emit
    /// a dedicated `[FAIL] demiurge` check.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `spec_review_minutes` or `watch_minutes` is zero, or any model entry is blank.
    pub fn validate_bounds(&self) -> Result<()> {
        if self.spec_review_minutes == 0 {
            return Err(Error::Config("demiurge.spec_review_minutes must be greater than zero".to_owned()));
        }
        if self.watch_minutes == 0 {
            return Err(Error::Config("demiurge.watch_minutes must be greater than zero".to_owned()));
        }
        for (harness, entries) in &self.models {
            if harness.trim().is_empty() {
                return Err(Error::Config("demiurge.models key must not be empty".to_owned()));
            }
            for entry in entries {
                if entry.model().trim().is_empty() {
                    return Err(Error::Config(format!("demiurge.models.{harness} contains an empty model entry")));
                }
            }
        }
        Ok(())
    }

    /// Resolves the ordered list of `(harness, model, mode)` candidates for launching the demiurge.
    ///
    /// When `harness` is omitted, defaults to `antigravity/gemini-pro-orchestrator-neon` followed by
    /// `claude/fable` and `claude/opus`, respecting any overrides under `[demiurge.models]`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `harness` is blank, selects a harness without defaults and has no
    /// `[demiurge.models.<harness>]` list, or resolves to an empty candidate list.
    pub fn candidates(&self) -> Result<Vec<DemiurgeModelCandidate>> {
        match self.harness.as_deref() {
            None => self.default_cross_harness_candidates(),
            Some(raw) => self.explicit_harness_candidates(raw),
        }
    }

    /// Returns the review slash commands for an implementing prompt, swapping `/code-review` level to `xhigh` when
    /// `priority` or any label in `labels` matches `thorough_priorities`.
    #[must_use]
    pub fn effective_review_passes(&self, priority: Priority, labels: &[String]) -> Vec<String> {
        let thorough = self.is_thorough(priority, labels);
        if !thorough {
            return self.review_passes.clone();
        }
        self.review_passes.iter().map(|pass| upgrade_review_pass(pass)).collect()
    }

    fn is_thorough(&self, priority: Priority, labels: &[String]) -> bool {
        let prio_name = priority.name();
        self.thorough_priorities.iter().any(|target| {
            let trimmed = target.trim();
            !trimmed.is_empty()
                && (prio_name.is_some_and(|p| p.eq_ignore_ascii_case(trimmed))
                    || labels.iter().any(|l| l.eq_ignore_ascii_case(trimmed)))
        })
    }

    fn default_cross_harness_candidates(&self) -> Result<Vec<DemiurgeModelCandidate>> {
        let agy_defaults = [DemiurgeModelEntry::Name("gemini-pro-orchestrator-neon".to_owned())];
        let claude_defaults =
            [DemiurgeModelEntry::Name("fable".to_owned()), DemiurgeModelEntry::Name("opus".to_owned())];

        let agy_entries = self.models.get("antigravity").map_or(&agy_defaults[..], Vec::as_slice);
        let claude_entries = self.models.get("claude").map_or(&claude_defaults[..], Vec::as_slice);

        let mut out = Vec::with_capacity(agy_entries.len() + claude_entries.len());
        out.extend(agy_entries.iter().map(|entry| candidate("antigravity", entry)));
        out.extend(claude_entries.iter().map(|entry| candidate("claude", entry)));
        if out.is_empty() {
            return Err(Error::Config("[demiurge] resolved to an empty model list".to_owned()));
        }
        Ok(out)
    }

    fn explicit_harness_candidates(&self, raw: &str) -> Result<Vec<DemiurgeModelCandidate>> {
        let harness = raw.trim();
        if harness.is_empty() {
            return Err(Error::Config("[demiurge].harness must not be empty".to_owned()));
        }
        if let Some(entries) = self.models.get(harness) {
            if entries.is_empty() {
                return Err(Error::Config(format!("[demiurge.models.{harness}] must not be empty")));
            }
            return Ok(entries.iter().map(|entry| candidate(harness, entry)).collect());
        }
        let defaults: &[&str] = match harness {
            "claude" => &["fable", "opus"],
            "antigravity" => &["gemini-pro-orchestrator-neon"],
            _ => {
                return Err(Error::Config(format!(
                    "[demiurge] selects harness `{harness}`, which has no default models; configure \
                     `[demiurge.models]` with `{harness} = [...]`"
                )));
            }
        };
        Ok(defaults
            .iter()
            .map(|model| DemiurgeModelCandidate { harness: harness.to_owned(), model: (*model).to_owned(), mode: None })
            .collect())
    }
}

fn candidate(harness: &str, entry: &DemiurgeModelEntry) -> DemiurgeModelCandidate {
    DemiurgeModelCandidate {
        harness: harness.to_owned(),
        model: entry.model().trim().to_owned(),
        mode: entry.mode().map(|m| m.trim().to_owned()).filter(|m| !m.is_empty()),
    }
}

fn upgrade_review_pass(pass: &str) -> String {
    let tokens: Vec<&str> = pass.split_whitespace().collect();
    match tokens.as_slice() {
        [cmd] if *cmd == "/code-review" => "/code-review xhigh".to_owned(),
        [cmd, level] if *cmd == "/code-review" || is_review_level(level) => format!("{cmd} xhigh"),
        _ => pass.to_owned(),
    }
}

fn is_review_level(token: &str) -> bool {
    matches!(token.to_ascii_lowercase().as_str(), "low" | "medium" | "high" | "xhigh" | "max")
}

/// Returns whether `terminal` is the factory's demiurge terminal.
#[must_use]
pub fn is_demiurge_terminal(terminal: &TerminalInfo) -> bool {
    terminal.name.as_deref() == Some(DEMIURGE_TERMINAL_NAME)
        || terminal.labels.get(DEMIURGE_ROLE_LABEL).map(String::as_str) == Some(DEMIURGE_ROLE_VALUE)
}

/// Returns the key recording that the demiurge at `address` launched at `launched_at`.
#[must_use]
pub fn launch_key(address: &str, launched_at: u64) -> EffectKey {
    EffectKey { kind: DEMIURGE_LAUNCH, subject: address.to_owned(), event: format!("launched at {launched_at}") }
}

/// Returns the key recording watch prompt `watch` to the demiurge at `address` launched at `launched_at`.
///
/// The launch time is part of the subject because Herdr may hand a later demiurge the same address, and an earlier
/// launch's watches must not count against it.
#[must_use]
pub fn watch_key(address: &str, launched_at: u64, watch: u64) -> EffectKey {
    EffectKey {
        kind: DEMIURGE_WATCH,
        subject: format!("{address} launched at {launched_at}"),
        event: format!("watch {watch}"),
    }
}

/// Returns the number of the latest watch boundary (`launched_at + k * watch_minutes * 60`, `k >= 1`) at or before
/// `now`, or `None` before the first one.
///
/// Missed boundaries collapse into the latest, so a daemon that was down sends one watch prompt instead of a burst.
#[must_use]
pub fn due_watch(launched_at: u64, now: u64, watch_minutes: u64) -> Option<u64> {
    let elapsed = now.checked_sub(launched_at)?;
    let watch = elapsed.checked_div(watch_minutes.saturating_mul(60))?;
    (watch > 0).then_some(watch)
}

fn default_review_passes() -> Vec<String> {
    vec!["/simplify".to_owned(), "/code-review medium".to_owned()]
}

fn default_thorough_priorities() -> Vec<String> {
    vec!["p0".to_owned()]
}

const fn default_spec_review_minutes() -> u64 {
    DEFAULT_SPEC_REVIEW_MINUTES
}

const fn default_watch_minutes() -> u64 {
    DEFAULT_WATCH_MINUTES
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use crate::labels::Priority;
    use crate::ports::{TerminalActivity, TerminalInfo};

    use super::{
        DEMIURGE_ROLE_LABEL, DEMIURGE_ROLE_VALUE, DEMIURGE_TERMINAL_NAME, DemiurgeConfig, DemiurgeModelCandidate,
        due_watch, is_demiurge_terminal, watch_key,
    };

    #[test]
    fn no_watch_is_due_before_the_first_interval_after_launch() {
        assert_eq!(due_watch(1_000, 1_899, 15), None);
        assert_eq!(due_watch(1_000, 999, 15), None);
    }

    #[test]
    fn the_first_watch_falls_due_exactly_one_interval_after_launch() {
        assert_eq!(due_watch(1_000, 1_900, 15), Some(1));
    }

    #[test]
    fn missed_watches_collapse_into_the_latest_one() {
        assert_eq!(due_watch(1_000, 1_000 + 2_250, 15), Some(2));
    }

    #[test]
    fn a_zero_interval_never_falls_due() {
        assert_eq!(due_watch(1_000, 5_000, 0), None);
    }

    #[test]
    fn a_relaunch_at_the_same_address_starts_fresh_watch_keys() {
        assert_ne!(watch_key("t-demiurge", 1_000, 1), watch_key("t-demiurge", 2_000, 1));
    }

    fn parse(raw: &str) -> DemiurgeConfig {
        toml::from_str(raw).expect("valid demiurge config")
    }

    #[test]
    fn omitted_harness_uses_cross_harness_default_chain() {
        let cfg = parse("");
        assert_eq!(
            cfg.candidates().expect("defaults"),
            vec![
                DemiurgeModelCandidate {
                    harness: "antigravity".to_owned(),
                    model: "gemini-pro-orchestrator-neon".to_owned(),
                    mode: None,
                },
                DemiurgeModelCandidate { harness: "claude".to_owned(), model: "fable".to_owned(), mode: None },
                DemiurgeModelCandidate { harness: "claude".to_owned(), model: "opus".to_owned(), mode: None },
            ]
        );
    }

    #[test]
    fn explicit_harnesses_use_defaults_or_require_models() {
        let claude = parse(r#"harness = "claude""#);
        assert_eq!(
            claude.candidates().expect("claude"),
            vec![
                DemiurgeModelCandidate { harness: "claude".to_owned(), model: "fable".to_owned(), mode: None },
                DemiurgeModelCandidate { harness: "claude".to_owned(), model: "opus".to_owned(), mode: None },
            ]
        );

        let agy = parse(r#"harness = "antigravity""#);
        assert_eq!(
            agy.candidates().expect("agy"),
            vec![DemiurgeModelCandidate {
                harness: "antigravity".to_owned(),
                model: "gemini-pro-orchestrator-neon".to_owned(),
                mode: None,
            }]
        );

        let pi_missing = parse(r#"harness = "pi""#);
        let err = pi_missing.candidates().expect_err("pi without models fails");
        assert!(err.to_string().contains("has no default models"), "{err}");

        let pi_configured = parse(
            r#"
harness = "pi"
[models]
pi = ["qwen-32b"]
"#,
        );
        assert_eq!(
            pi_configured.candidates().expect("pi configured"),
            vec![DemiurgeModelCandidate { harness: "pi".to_owned(), model: "qwen-32b".to_owned(), mode: None }]
        );
    }

    #[test]
    fn detailed_model_entries_preserve_mode() {
        let cfg = parse(
            r#"
harness = "antigravity"
[models]
antigravity = [{ model = "gemini-neon", mode = "orchestrator" }]
"#,
        );
        assert_eq!(
            cfg.candidates().expect("candidates"),
            vec![DemiurgeModelCandidate {
                harness: "antigravity".to_owned(),
                model: "gemini-neon".to_owned(),
                mode: Some("orchestrator".to_owned()),
            }]
        );
    }

    #[test]
    fn effective_review_passes_swaps_level_to_xhigh_for_thorough_priorities() {
        let cfg = parse("");
        assert_eq!(
            cfg.effective_review_passes(Priority::P1, &[]),
            vec!["/simplify".to_owned(), "/code-review medium".to_owned()]
        );
        assert_eq!(
            cfg.effective_review_passes(Priority::P0, &[]),
            vec!["/simplify".to_owned(), "/code-review xhigh".to_owned()]
        );
        assert_eq!(
            cfg.effective_review_passes(Priority::Unset, &["p0".to_owned()]),
            vec!["/simplify".to_owned(), "/code-review xhigh".to_owned()]
        );
    }

    #[test]
    fn identifies_demiurge_terminal_by_name_or_role_label() {
        let by_name = TerminalInfo {
            address: "t1".to_owned(),
            name: Some(DEMIURGE_TERMINAL_NAME.to_owned()),
            cwd: PathBuf::from("/repo"),
            status_state: "working".to_owned(),
            labels: BTreeMap::new(),
            activity: TerminalActivity::default(),
        };
        let by_label = TerminalInfo {
            address: "t2".to_owned(),
            name: Some("other".to_owned()),
            cwd: PathBuf::from("/repo"),
            status_state: "idle".to_owned(),
            labels: BTreeMap::from([(DEMIURGE_ROLE_LABEL.to_owned(), DEMIURGE_ROLE_VALUE.to_owned())]),
            activity: TerminalActivity::default(),
        };
        let worker = TerminalInfo {
            address: "t3".to_owned(),
            name: Some("servitor".to_owned()),
            cwd: PathBuf::from("/repo"),
            status_state: "working".to_owned(),
            labels: BTreeMap::from([("egregore.harness".to_owned(), "claude".to_owned())]),
            activity: TerminalActivity::default(),
        };

        assert!(is_demiurge_terminal(&by_name));
        assert!(is_demiurge_terminal(&by_label));
        assert!(!is_demiurge_terminal(&worker));
    }
}
