//! Per-project `.agents/egregore.toml` configuration parsing and validation.

use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;

use serde::Deserialize;

use crate::error::{Error, Result};

const DEFAULT_BRANCH: &str = "main";
const DEFAULT_MAX_DIFF_LINES: usize = 500;
const DEFAULT_MIN_PROBABILITY: f64 = 0.8;
const DEFAULT_JEV_MODEL: &str = "jev-1.14.0";

/// Validated probability floor in the half-open interval `(0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProbabilityFloor(f64);

impl ProbabilityFloor {
    /// Constructs a validated probability floor in `(0.0, 1.0]`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `value` is non-finite, `<= 0.0`, or `> 1.0`.
    pub fn new(value: f64) -> Result<Self> {
        if !value.is_finite() || value <= 0.0 || value > 1.0 {
            return Err(Error::Config(format!("min_probability must be finite and in (0.0, 1.0], got {value}")));
        }
        Ok(Self(value))
    }

    /// Returns the underlying probability threshold.
    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }
}

impl Default for ProbabilityFloor {
    fn default() -> Self {
        Self(DEFAULT_MIN_PROBABILITY)
    }
}

/// Strategy used when enabling GitHub auto-merge on a passing pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoMergeMode {
    #[default]
    Off,
    Merge,
    Squash,
    Rebase,
}

impl AutoMergeMode {
    /// Returns the GitHub GraphQL `PullRequestMergeMethod` enum value, or `None` when disabled.
    #[must_use]
    pub const fn graphql_method(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Merge => Some("MERGE"),
            Self::Squash => Some("SQUASH"),
            Self::Rebase => Some("REBASE"),
        }
    }
}

/// Review triage configuration from `[review]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewConfig {
    pub max_diff_lines: NonZeroUsize,
    pub min_probability: ProbabilityFloor,
    pub jev_model: String,
    pub auto_merge: AutoMergeMode,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            max_diff_lines: NonZeroUsize::MIN.saturating_add(DEFAULT_MAX_DIFF_LINES - 1),
            min_probability: ProbabilityFloor::default(),
            jev_model: DEFAULT_JEV_MODEL.to_owned(),
            auto_merge: AutoMergeMode::Off,
        }
    }
}

/// Worktree configuration from `[worktree]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorktreeConfig {
    pub shared_target_dir: bool,
}

impl Default for WorktreeConfig {
    fn default() -> Self {
        Self { shared_target_dir: true }
    }
}

/// Parsed and validated `.agents/egregore.toml` manifest for a repository.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectConfig {
    pub default_branch: String,
    pub verify_cmd: Vec<String>,
    pub review_rules_cmd: Option<Vec<String>>,
    pub pre_edit_cmd: Option<Vec<String>>,
    pub review: ReviewConfig,
    pub worktree: WorktreeConfig,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProjectConfig {
    default_branch: Option<String>,
    verify_cmd: Option<Vec<String>>,
    review_rules_cmd: Option<Vec<String>>,
    pre_edit_cmd: Option<Vec<String>>,
    review: Option<RawReviewConfig>,
    worktree: Option<RawWorktreeConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReviewConfig {
    max_diff_lines: Option<usize>,
    min_probability: Option<f64>,
    jev_model: Option<String>,
    auto_merge: Option<AutoMergeMode>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorktreeConfig {
    shared_target_dir: Option<bool>,
}

impl ProjectConfig {
    /// Loads and validates `.agents/egregore.toml` from `repo_path`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the file cannot be read or [`Error::Config`] if invalid.
    pub fn load_from_repo(repo_path: &Path) -> Result<Self> {
        let path = repo_path.join(".agents").join("egregore.toml");
        let raw = fs::read_to_string(&path)
            .map_err(|err| Error::Config(format!("failed to read {}: {err}", path.display())))?;
        Self::parse(&raw)
    }

    /// Parses and validates TOML contents of `.agents/egregore.toml`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when TOML syntax or any domain constraint fails.
    pub fn parse(toml_str: &str) -> Result<Self> {
        let raw: RawProjectConfig =
            toml::from_str(toml_str).map_err(|err| Error::Config(format!("invalid egregore.toml: {err}")))?;

        let default_branch = raw.default_branch.unwrap_or_else(|| DEFAULT_BRANCH.to_owned());
        if default_branch.trim().is_empty() {
            return Err(Error::Config("default_branch must not be empty".to_owned()));
        }

        let verify_cmd = raw.verify_cmd.unwrap_or_default();
        validate_optional_cmd("review_rules_cmd", raw.review_rules_cmd.as_deref())?;
        validate_optional_cmd("pre_edit_cmd", raw.pre_edit_cmd.as_deref())?;

        let review = match raw.review {
            Some(r) => {
                let raw_lines = r.max_diff_lines.unwrap_or(DEFAULT_MAX_DIFF_LINES);
                let max_diff_lines = NonZeroUsize::new(raw_lines)
                    .ok_or_else(|| Error::Config("review.max_diff_lines must be greater than zero".to_owned()))?;
                let min_probability = match r.min_probability {
                    Some(v) => ProbabilityFloor::new(v)?,
                    None => ProbabilityFloor::default(),
                };
                let jev_model = r.jev_model.unwrap_or_else(|| DEFAULT_JEV_MODEL.to_owned());
                if jev_model.trim().is_empty() {
                    return Err(Error::Config("review.jev_model must not be empty".to_owned()));
                }
                ReviewConfig {
                    max_diff_lines,
                    min_probability,
                    jev_model,
                    auto_merge: r.auto_merge.unwrap_or(AutoMergeMode::Off),
                }
            }
            None => ReviewConfig::default(),
        };

        let worktree = match raw.worktree {
            Some(w) => WorktreeConfig { shared_target_dir: w.shared_target_dir.unwrap_or(true) },
            None => WorktreeConfig::default(),
        };

        Ok(Self {
            default_branch,
            verify_cmd,
            review_rules_cmd: raw.review_rules_cmd,
            pre_edit_cmd: raw.pre_edit_cmd,
            review,
            worktree,
        })
    }
}

fn validate_optional_cmd(field: &str, cmd: Option<&[String]>) -> Result<()> {
    if let Some(parts) = cmd
        && (parts.is_empty() || parts.iter().any(|part| part.trim().is_empty()))
    {
        return Err(Error::Config(format!("{field} must be a non-empty command array")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{AutoMergeMode, ProbabilityFloor, ProjectConfig};

    #[test]
    fn parses_full_manifest_with_custom_values() {
        let toml = r#"
default_branch = "master"
verify_cmd = ["cargo", "xtask"]
review_rules_cmd = ["cargo", "xtask", "review-rules"]
pre_edit_cmd = ["cargo", "xtask", "pre-edit"]

[review]
max_diff_lines = 400
min_probability = 0.85
jev_model = "jev-1.14.0"
auto_merge = "squash"

[worktree]
shared_target_dir = false
"#;

        let config = ProjectConfig::parse(toml).expect("valid config parses");
        assert_eq!(config.default_branch, "master");
        assert_eq!(config.verify_cmd, vec!["cargo", "xtask"]);
        assert_eq!(config.review_rules_cmd, Some(vec!["cargo".into(), "xtask".into(), "review-rules".into()]));
        assert_eq!(config.pre_edit_cmd, Some(vec!["cargo".into(), "xtask".into(), "pre-edit".into()]));
        assert_eq!(config.review.max_diff_lines.get(), 400);
        assert_eq!(config.review.min_probability.get(), 0.85);
        assert_eq!(config.review.auto_merge, AutoMergeMode::Squash);
        assert!(!config.worktree.shared_target_dir);
    }

    #[test]
    fn defaults_populate_omitted_sections() {
        let config = ProjectConfig::parse("").expect("empty config uses defaults");
        assert_eq!(config.default_branch, "main");
        assert_eq!(config.review.max_diff_lines.get(), 500);
        assert_eq!(config.review.min_probability.get(), 0.8);
        assert_eq!(config.review.jev_model, "jev-1.14.0");
        assert_eq!(config.review.auto_merge, AutoMergeMode::Off);
        assert!(config.worktree.shared_target_dir);
    }

    #[test]
    fn rejects_invalid_probabilities_zero_lines_and_empty_branch() {
        assert!(ProbabilityFloor::new(0.0).is_err());
        assert!(ProbabilityFloor::new(1.01).is_err());
        assert!(ProbabilityFloor::new(f64::NAN).is_err());
        assert!(ProbabilityFloor::new(1.0).is_ok());

        assert!(ProjectConfig::parse("default_branch = \"  \"").is_err());
        assert!(ProjectConfig::parse("[review]\nmax_diff_lines = 0").is_err());
        assert!(ProjectConfig::parse("[review]\nmin_probability = 0.0").is_err());
        assert!(ProjectConfig::parse("review_rules_cmd = []").is_err());
    }
}
