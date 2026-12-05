//! Multi-project daemon configuration and quota/complexity-aware dispatch scheduling.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::labels::Priority;
use crate::ports::{IssueId, RepoId};
use crate::triage::issue_rules::IssueType;

/// Daytime vs. nighttime concurrency schedule window (local hours `0..24`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct ScheduleConfig {
    #[serde(default = "default_daytime_start")]
    pub daytime_start_hour: u8,
    #[serde(default = "default_daytime_end")]
    pub daytime_end_hour: u8,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self { daytime_start_hour: 8, daytime_end_hour: 22 }
    }
}

impl ScheduleConfig {
    /// Returns whether `hour` (`0..24`) falls within daytime interactive hours.
    #[must_use]
    pub fn is_daytime(self, hour: u8) -> bool {
        if self.daytime_start_hour <= self.daytime_end_hour {
            hour >= self.daytime_start_hour && hour < self.daytime_end_hour
        } else {
            hour >= self.daytime_start_hour || hour < self.daytime_end_hour
        }
    }
}

/// Registered repository managed by `egregore run`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProjectEntry {
    pub repo: String,
    pub path: PathBuf,
    pub max_concurrent: Option<NonZeroUsize>,
}

/// Harness pool configuration with daytime and nighttime slot caps.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HarnessPoolEntry {
    pub name: String,
    pub daytime_slots: usize,
    pub nighttime_slots: usize,
    pub default_model: String,
    pub default_effort: String,
}

impl HarnessPoolEntry {
    /// Returns the slot capacity allowed at `hour`.
    #[must_use]
    pub fn slot_limit(&self, schedule: ScheduleConfig, hour: u8) -> usize {
        if schedule.is_daytime(hour) { self.daytime_slots } else { self.nighttime_slots }
    }
}

/// Complexity-tiered model/effort routing rule.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RoutingRule {
    pub repo: Option<String>,
    pub issue_type: Option<String>,
    pub label: Option<String>,
    pub harness: String,
    pub model: String,
    pub effort: String,
}

/// Daemon configuration parsed from `~/.config/egregore/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DaemonConfig {
    #[serde(default)]
    pub projects: Vec<ProjectEntry>,
    #[serde(default)]
    pub harnesses: Vec<HarnessPoolEntry>,
    #[serde(default)]
    pub routing: Vec<RoutingRule>,
    #[serde(default)]
    pub schedule: ScheduleConfig,
    #[serde(default = "default_cooldown_minutes")]
    pub default_cooldown_minutes: u64,
    pub worktree_base_dir: Option<PathBuf>,
}

impl DaemonConfig {
    /// Loads and validates daemon configuration from `path`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if the file cannot be read or fails validation.
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .map_err(|err| Error::Config(format!("failed to read {}: {err}", path.display())))?;
        Self::parse(&raw)
    }

    /// Parses and validates TOML daemon configuration.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if TOML syntax or validation checks fail.
    pub fn parse(toml_str: &str) -> Result<Self> {
        let config: Self =
            toml::from_str(toml_str).map_err(|err| Error::Config(format!("invalid daemon config: {err}")))?;
        for project in &config.projects {
            let _repo = RepoId::parse(&project.repo)?;
        }
        for harness in &config.harnesses {
            if harness.name.trim().is_empty() {
                return Err(Error::Config("harness name must not be empty".to_owned()));
            }
        }
        Ok(config)
    }

    /// Returns the default XDG config path (`~/.config/egregore/config.toml`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `XDG_CONFIG_HOME` and `HOME` are both unset.
    pub fn default_path() -> Result<PathBuf> {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Ok(PathBuf::from(xdg).join("egregore").join("config.toml"));
        }
        let home = std::env::var("HOME").map_err(|err| {
            Error::Config(format!("neither XDG_CONFIG_HOME nor HOME is set for daemon config: {err}"))
        })?;
        Ok(PathBuf::from(home).join(".config").join("egregore").join("config.toml"))
    }
}

/// Ready, unblocked issue candidate collected from a project's tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedIssue {
    pub repo: RepoId,
    pub issue_id: IssueId,
    pub title: String,
    pub priority: Priority,
    pub issue_type: Option<IssueType>,
    pub labels: Vec<String>,
    pub created_at: String,
    pub branch_hint: Option<String>,
    pub open_blockers: Vec<String>,
}

/// Live slot usage and cooldown state for one harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveHarnessState {
    pub name: String,
    pub busy_slots: usize,
    pub cooldown_active: bool,
}

/// Chosen dispatch assignment produced by [`select_next_dispatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPlan {
    pub issue: QueuedIssue,
    pub harness: String,
    pub model: String,
    pub effort: String,
}

/// Selects the highest-priority eligible issue and best available `(harness, model, effort)`.
#[must_use]
pub fn select_next_dispatch(
    config: &DaemonConfig,
    active_harnesses: &[ActiveHarnessState],
    active_repo_counts: &BTreeMap<RepoId, usize>,
    green_repos: &BTreeSet<RepoId>,
    queued_issues: &[QueuedIssue],
    current_hour: u8,
) -> Option<DispatchPlan> {
    let mut eligible: Vec<&QueuedIssue> = queued_issues
        .iter()
        .filter(|issue| green_repos.contains(&issue.repo) && issue.open_blockers.is_empty())
        .filter(|issue| {
            let cap = config.projects.iter().find(|p| p.repo == issue.repo.to_string()).and_then(|p| p.max_concurrent);
            match cap {
                Some(limit) => active_repo_counts.get(&issue.repo).copied().unwrap_or(0) < limit.get(),
                None => true,
            }
        })
        .collect();

    eligible.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.created_at.cmp(&b.created_at)));

    for issue in eligible {
        if let Some((harness, model, effort)) = pick_harness_for_issue(config, active_harnesses, issue, current_hour) {
            return Some(DispatchPlan { issue: issue.clone(), harness, model, effort });
        }
    }

    None
}

fn pick_harness_for_issue(
    config: &DaemonConfig,
    active_harnesses: &[ActiveHarnessState],
    issue: &QueuedIssue,
    current_hour: u8,
) -> Option<(String, String, String)> {
    for rule in &config.routing {
        if rule_matches(rule, issue) && harness_has_capacity(config, active_harnesses, &rule.harness, current_hour) {
            return Some((rule.harness.clone(), rule.model.clone(), rule.effort.clone()));
        }
    }

    for pool in &config.harnesses {
        if harness_has_capacity(config, active_harnesses, &pool.name, current_hour) {
            return Some((pool.name.clone(), pool.default_model.clone(), pool.default_effort.clone()));
        }
    }

    None
}

fn rule_matches(rule: &RoutingRule, issue: &QueuedIssue) -> bool {
    if let Some(repo) = &rule.repo
        && repo != &issue.repo.to_string()
    {
        return false;
    }
    if let Some(target_type) = &rule.issue_type {
        let actual = issue.issue_type.as_ref().map(IssueType::as_str);
        if !actual.is_some_and(|t| t.eq_ignore_ascii_case(target_type)) {
            return false;
        }
    }
    if let Some(label) = &rule.label
        && !issue.labels.iter().any(|l| l == label)
    {
        return false;
    }
    true
}

fn harness_has_capacity(
    config: &DaemonConfig,
    active_harnesses: &[ActiveHarnessState],
    name: &str,
    current_hour: u8,
) -> bool {
    let Some(pool) = config.harnesses.iter().find(|h| h.name == name) else {
        return false;
    };
    let limit = pool.slot_limit(config.schedule, current_hour);
    let state = active_harnesses.iter().find(|s| s.name == name);
    match state {
        Some(s) => !s.cooldown_active && s.busy_slots < limit,
        None => limit > 0,
    }
}

const fn default_daytime_start() -> u8 {
    8
}

const fn default_daytime_end() -> u8 {
    22
}

const fn default_cooldown_minutes() -> u64 {
    30
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::{ActiveHarnessState, DaemonConfig, QueuedIssue, select_next_dispatch};
    use crate::labels::Priority;
    use crate::ports::{IssueId, RepoId};
    use crate::triage::issue_rules::IssueType;

    fn sample_config() -> DaemonConfig {
        DaemonConfig::parse(
            r#"
[[projects]]
repo = "xarillian/chorus-rust"
path = "/tmp/chorus-rust"
max_concurrent = 2

[[harnesses]]
name = "claude"
daytime_slots = 1
nighttime_slots = 2
default_model = "claude-sonnet"
default_effort = "high"

[[harnesses]]
name = "antigravity"
daytime_slots = 2
nighttime_slots = 2
default_model = "gemini-4-neon"
default_effort = "high"

[[routing]]
issue_type = "Docs"
harness = "antigravity"
model = "gemini-flash"
effort = "low"
"#,
        )
        .expect("valid daemon config")
    }

    #[test]
    fn scheduler_respects_priority_red_master_blockers_schedule_and_cooldown_failover() {
        let cfg = sample_config();
        let chorus = RepoId::parse("xarillian/chorus-rust").expect("repo");
        let other = RepoId::parse("xarillian/other").expect("repo");

        let issues = vec![
            QueuedIssue {
                repo: other.clone(),
                issue_id: IssueId::GitHub(1),
                title: "Red master issue".into(),
                priority: Priority::P0,
                issue_type: Some(IssueType::Bug),
                labels: vec![],
                created_at: "2026-12-01T00:00:00Z".into(),
                branch_hint: None,
                open_blockers: vec![],
            },
            QueuedIssue {
                repo: chorus.clone(),
                issue_id: IssueId::GitHub(2),
                title: "Blocked p0".into(),
                priority: Priority::P0,
                issue_type: Some(IssueType::Feature),
                labels: vec![],
                created_at: "2026-12-01T00:00:00Z".into(),
                branch_hint: None,
                open_blockers: vec!["#99".into()],
            },
            QueuedIssue {
                repo: chorus.clone(),
                issue_id: IssueId::GitHub(3),
                title: "Docs task".into(),
                priority: Priority::P2,
                issue_type: Some(IssueType::Docs),
                labels: vec![],
                created_at: "2026-12-02T00:00:00Z".into(),
                branch_hint: None,
                open_blockers: vec![],
            },
            QueuedIssue {
                repo: chorus.clone(),
                issue_id: IssueId::GitHub(4),
                title: "High priority feature".into(),
                priority: Priority::P1,
                issue_type: Some(IssueType::Feature),
                labels: vec![],
                created_at: "2026-12-03T00:00:00Z".into(),
                branch_hint: None,
                open_blockers: vec![],
            },
        ];

        let green = BTreeSet::from([chorus]);
        let counts = BTreeMap::new();

        // Daytime (hour 14): claude has 1 slot free, picks P1 issue #4.
        let daytime_active = vec![ActiveHarnessState { name: "claude".into(), busy_slots: 0, cooldown_active: false }];
        let plan = select_next_dispatch(&cfg, &daytime_active, &counts, &green, &issues, 14).expect("plan");
        assert_eq!(plan.issue.issue_id, IssueId::GitHub(4));
        assert_eq!(plan.harness, "claude");

        // Claude in cooldown -> fails over to antigravity.
        let cooldown_active = vec![
            ActiveHarnessState { name: "claude".into(), busy_slots: 0, cooldown_active: true },
            ActiveHarnessState { name: "antigravity".into(), busy_slots: 0, cooldown_active: false },
        ];
        let failover = select_next_dispatch(&cfg, &cooldown_active, &counts, &green, &issues, 14).expect("failover");
        assert_eq!(failover.harness, "antigravity");

        // Docs issue hits routing rule -> routes to antigravity/gemini-flash/low.
        let docs_only = vec![issues[2].clone()];
        let routed = select_next_dispatch(&cfg, &daytime_active, &counts, &green, &docs_only, 14).expect("routed");
        assert_eq!(routed.harness, "antigravity");
        assert_eq!(routed.model, "gemini-flash");
        assert_eq!(routed.effort, "low");
    }
}
