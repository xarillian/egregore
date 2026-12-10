//! Roles and their slot pools: which kind of work an agent launches for, and the `(harness, model, effort)` entries
//! that work may run on.

use std::collections::BTreeSet;
use std::fmt;

use serde::Deserialize;

use crate::daemon::world::{HARNESS_LABEL, MODEL_LABEL, STAGE_LABEL};
use crate::daemon::{DaemonConfig, HarnessPoolEntry, ScheduleConfig};
use crate::demiurge::{DemiurgeModelCandidate, is_demiurge_terminal};
use crate::error::{Error, Result};
use crate::ports::{AgentStage, TerminalInfo};

/// Kind of work an agent launches for. Each role draws its slots from its own pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Spec,
    Implementation,
    Demiurge,
}

impl Role {
    /// Every role, in the order `egregore status` lists them.
    pub const ALL: [Self; 3] = [Self::Spec, Self::Implementation, Self::Demiurge];

    /// Roles whose agents hold slots. The demiurge holds none, so its pool only orders its model chain.
    pub const SLOT_HOLDING: [Self; 2] = [Self::Spec, Self::Implementation];

    /// Returns the role's name as `[[role_slots]]` spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Spec => "spec",
            Self::Implementation => "implementation",
            Self::Demiurge => "demiurge",
        }
    }

    /// Returns the role `terminal` launched with, read from its stage label, or `None` for a terminal the daemon did
    /// not launch.
    ///
    /// The stage label is set at launch and never changes, so a repair message to an implementing agent keeps it in
    /// the `implementation` pool.
    #[must_use]
    pub fn of_terminal(terminal: &TerminalInfo) -> Option<Self> {
        if is_demiurge_terminal(terminal) {
            return Some(Self::Demiurge);
        }
        AgentStage::from_label(terminal.labels.get(STAGE_LABEL)?).map(Self::of_stage)
    }

    /// Returns the role an agent working at `stage` launches in. Repairs launch as implementing agents.
    #[must_use]
    pub const fn of_stage(stage: AgentStage) -> Self {
        match stage {
            AgentStage::Spec => Self::Spec,
            AgentStage::Implement | AgentStage::Repair => Self::Implementation,
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One `[[role_slots]]` entry as written in `~/.config/egregore/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleSlotEntry {
    pub role: Role,
    pub harness: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Harness-specific agent mode; only `demiurge` entries take one.
    pub mode: Option<String>,
    pub daytime_slots: usize,
    pub nighttime_slots: usize,
}

/// A role pool entry with its model and effort resolved against the harness defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolEntry {
    pub role: Role,
    pub harness: String,
    pub model: String,
    pub effort: String,
    pub mode: Option<String>,
    pub daytime_slots: usize,
    pub nighttime_slots: usize,
    /// Whether the entry stands in for a `[[harnesses]]` entry because the role has no `[[role_slots]]` of its own.
    pub implicit: bool,
}

impl PoolEntry {
    fn configured(entry: &RoleSlotEntry, harness: &HarnessPoolEntry) -> Self {
        Self {
            role: entry.role,
            harness: entry.harness.clone(),
            model: or_default(entry.model.as_deref(), &harness.default_model),
            effort: or_default(entry.effort.as_deref(), &harness.default_effort),
            mode: entry.mode.clone(),
            daytime_slots: entry.daytime_slots,
            nighttime_slots: entry.nighttime_slots,
            implicit: false,
        }
    }

    fn implicit(role: Role, harness: &HarnessPoolEntry) -> Self {
        Self {
            role,
            harness: harness.name.clone(),
            model: harness.default_model.clone(),
            effort: harness.default_effort.clone(),
            mode: None,
            daytime_slots: harness.daytime_slots,
            nighttime_slots: harness.nighttime_slots,
            implicit: true,
        }
    }

    /// Returns the entry's slot capacity at `hour`.
    #[must_use]
    pub fn slot_limit(&self, schedule: ScheduleConfig, hour: u8) -> usize {
        schedule.slots_at(hour, self.daytime_slots, self.nighttime_slots)
    }

    /// Returns `harness/model`, or the harness alone when the model is blank.
    #[must_use]
    pub fn label(&self) -> String {
        if self.model.trim().is_empty() { self.harness.clone() } else { format!("{}/{}", self.harness, self.model) }
    }

    /// Returns whether `terminal` launched on this entry: same role, harness, and model.
    ///
    /// An implicit entry is the role's share of a whole harness, so it holds every agent of its role on that harness
    /// whatever its model, such as one launched before the harness changed its `default_model`.
    #[must_use]
    pub fn runs(&self, terminal: &TerminalInfo) -> bool {
        let label = |key: &str| terminal.labels.get(key).map_or("", String::as_str);
        Role::of_terminal(terminal) == Some(self.role)
            && label(HARNESS_LABEL) == self.harness
            && (self.implicit || label(MODEL_LABEL) == self.model)
    }

    /// Returns the demiurge launch candidate this entry describes.
    #[must_use]
    pub fn demiurge_candidate(&self) -> DemiurgeModelCandidate {
        DemiurgeModelCandidate { harness: self.harness.clone(), model: self.model.clone(), mode: self.mode.clone() }
    }
}

fn or_default(value: Option<&str>, default: &str) -> String {
    value.map(str::trim).filter(|value| !value.is_empty()).unwrap_or(default).to_owned()
}

impl DaemonConfig {
    /// Returns `role`'s pool in config order: its `[[role_slots]]` entries, or one implicit entry per
    /// `[[harnesses]]` entry when it has none.
    ///
    /// The demiurge has no implicit entries. Without `demiurge` entries it keeps the `[demiurge]` model chain.
    #[must_use]
    pub fn role_pool(&self, role: Role) -> Vec<PoolEntry> {
        let configured: Vec<PoolEntry> = self
            .role_slots
            .iter()
            .filter(|entry| entry.role == role)
            .filter_map(|entry| Some(PoolEntry::configured(entry, self.harness(&entry.harness)?)))
            .collect();
        if !configured.is_empty() || role == Role::Demiurge {
            return configured;
        }
        self.harnesses.iter().map(|harness| PoolEntry::implicit(role, harness)).collect()
    }

    /// Returns the demiurge's launch candidates in order: its pool entries open at `hour`, or the `[demiurge]` model
    /// chain when it has no `demiurge` entries. Without `[demiurge]` there are none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the `[demiurge]` chain cannot be resolved.
    pub fn demiurge_candidates(&self, hour: u8) -> Result<Vec<DemiurgeModelCandidate>> {
        self.demiurge_chain_where(|entry| entry.slot_limit(self.schedule, hour) > 0)
    }

    /// Returns the demiurge's whole model chain, whatever the hour: every `demiurge` entry, or the `[demiurge]` chain.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the `[demiurge]` chain cannot be resolved.
    pub fn demiurge_chain(&self) -> Result<Vec<DemiurgeModelCandidate>> {
        self.demiurge_chain_where(|_| true)
    }

    fn demiurge_chain_where(&self, open: impl Fn(&PoolEntry) -> bool) -> Result<Vec<DemiurgeModelCandidate>> {
        let Some(demiurge) = &self.demiurge else {
            return Ok(Vec::new());
        };
        let pool = self.role_pool(Role::Demiurge);
        if pool.is_empty() {
            return demiurge.candidates();
        }
        Ok(pool.iter().filter(|entry| open(entry)).map(PoolEntry::demiurge_candidate).collect())
    }

    /// Returns the `[[harnesses]]` entry named `name`.
    pub(crate) fn harness(&self, name: &str) -> Option<&HarnessPoolEntry> {
        self.harnesses.iter().find(|harness| harness.name == name)
    }
}

/// Rejects a config that still routes with `[[routing]]`, which serde would otherwise drop without a word.
pub(crate) fn reject_routing(table: &toml::Table) -> Result<()> {
    if table.contains_key("routing") {
        return Err(Error::Config(
            "[[routing]] was removed; give each role a slot pool with [[role_slots]] (role, harness, model, effort, \
             daytime_slots, nighttime_slots)"
                .to_owned(),
        ));
    }
    Ok(())
}

/// Checks every `[[role_slots]]` entry against the harnesses, the other entries, and `[demiurge]`.
pub(crate) fn validate_role_slots(config: &DaemonConfig) -> Result<()> {
    for entry in &config.role_slots {
        require_listed_harness(config, entry)?;
        require_role_options(entry)?;
    }
    for role in Role::ALL {
        let pool: Vec<&RoleSlotEntry> = config.role_slots.iter().filter(|entry| entry.role == role).collect();
        if pool.is_empty() {
            continue;
        }
        require_some_slots(role, &pool)?;
    }
    reject_duplicate_entries(config)?;
    require_single_demiurge_source(config)
}

fn require_listed_harness(config: &DaemonConfig, entry: &RoleSlotEntry) -> Result<()> {
    if config.harness(&entry.harness).is_some() {
        return Ok(());
    }
    Err(Error::Config(format!(
        "[[role_slots]] entry for role {} names harness {}, which no [[harnesses]] entry lists",
        entry.role, entry.harness
    )))
}

fn require_role_options(entry: &RoleSlotEntry) -> Result<()> {
    if entry.role == Role::Demiurge && entry.effort.is_some() {
        return Err(Error::Config(
            "[[role_slots]] entry for role demiurge sets effort; set it in [demiurge] instead".to_owned(),
        ));
    }
    if entry.role != Role::Demiurge && entry.mode.is_some() {
        return Err(Error::Config(format!(
            "[[role_slots]] entry for role {} sets mode, which only demiurge entries take",
            entry.role
        )));
    }
    Ok(())
}

fn require_some_slots(role: Role, pool: &[&RoleSlotEntry]) -> Result<()> {
    if pool.iter().any(|entry| entry.daytime_slots > 0 || entry.nighttime_slots > 0) {
        return Ok(());
    }
    Err(Error::Config(format!("role {role} has [[role_slots]] entries but zero slots in both windows")))
}

/// Rejects two entries with the same role, harness, and model, which would share their holders so neither limit holds.
fn reject_duplicate_entries(config: &DaemonConfig) -> Result<()> {
    let mut seen = BTreeSet::new();
    for role in Role::ALL {
        for entry in config.role_pool(role).into_iter().filter(|entry| !entry.implicit) {
            let label = entry.label();
            if !seen.insert((role, entry.harness, entry.model)) {
                return Err(Error::Config(format!("role {role} lists {label} in [[role_slots]] more than once")));
            }
        }
    }
    Ok(())
}

/// Requires `[demiurge]` beside `demiurge` entries, since it still turns the demiurge on, and rejects its harness and
/// models there, which would disagree with the entries.
fn require_single_demiurge_source(config: &DaemonConfig) -> Result<()> {
    if !config.role_slots.iter().any(|entry| entry.role == Role::Demiurge) {
        return Ok(());
    }
    let Some(demiurge) = &config.demiurge else {
        return Err(Error::Config(
            "[[role_slots]] has demiurge entries but no [demiurge] table turns the demiurge on".to_owned(),
        ));
    };
    if demiurge.harness.is_some() || !demiurge.models.is_empty() {
        return Err(Error::Config(
            "[[role_slots]] demiurge entries cannot sit beside [demiurge].harness or [demiurge.models]; keep one"
                .to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{PoolEntry, Role};
    use crate::daemon::DaemonConfig;
    use crate::daemon::world::{HARNESS_LABEL, MODEL_LABEL, STAGE_LABEL};
    use crate::demiurge::{DEMIURGE_ROLE_LABEL, DEMIURGE_ROLE_VALUE, DemiurgeModelCandidate};
    use crate::ports::{TerminalActivity, TerminalInfo};

    const HARNESSES: &str = r#"
[[harnesses]]
name = "claude"
daytime_slots = 2
nighttime_slots = 3
default_model = "sonnet"
default_effort = "high"

[[harnesses]]
name = "pi"
daytime_slots = 1
nighttime_slots = 2
default_model = "llama.cpp/qwen"
"#;

    const ROLE_SLOTS: &str = r#"
[[role_slots]]
role = "spec"
harness = "claude"
model = "fable"
daytime_slots = 1
nighttime_slots = 1

[[role_slots]]
role = "implementation"
harness = "pi"
daytime_slots = 1
nighttime_slots = 2
"#;

    fn parse(extra: &str) -> crate::error::Result<DaemonConfig> {
        DaemonConfig::parse(&format!("{HARNESSES}{extra}"))
    }

    fn rejection(extra: &str) -> String {
        parse(extra).expect_err("config should be rejected").to_string()
    }

    fn labels(entry: &PoolEntry) -> (String, String, String) {
        (entry.label(), entry.effort.clone(), entry.implicit.to_string())
    }

    #[test]
    fn spec_work_launches_as_spec_and_implementation_and_repair_as_implementation() {
        assert_eq!(Role::of_stage(crate::ports::AgentStage::Spec), Role::Spec);
        assert_eq!(Role::of_stage(crate::ports::AgentStage::Implement), Role::Implementation);
        assert_eq!(Role::of_stage(crate::ports::AgentStage::Repair), Role::Implementation);
    }

    #[test]
    fn an_entry_without_a_model_or_effort_takes_its_harness_defaults() {
        let config = parse(ROLE_SLOTS).expect("config");

        let implementation = config.role_pool(Role::Implementation);

        assert_eq!(
            implementation.iter().map(labels).collect::<Vec<_>>(),
            [("pi/llama.cpp/qwen".to_owned(), String::new(), "false".to_owned())]
        );
    }

    #[test]
    fn a_role_without_entries_draws_from_every_harness_pool_in_config_order() {
        let config = parse("").expect("config");

        let spec: Vec<_> = config.role_pool(Role::Spec).iter().map(labels).collect();
        let implementation: Vec<_> = config.role_pool(Role::Implementation).iter().map(labels).collect();

        let harness_pools = [
            ("claude/sonnet".to_owned(), "high".to_owned(), "true".to_owned()),
            ("pi/llama.cpp/qwen".to_owned(), String::new(), "true".to_owned()),
        ];
        assert_eq!(spec, harness_pools);
        assert_eq!(implementation, harness_pools);
        assert!(config.role_pool(Role::Demiurge).is_empty(), "the demiurge keeps its [demiurge] chain");
    }

    #[test]
    fn an_unknown_role_is_rejected_by_name() {
        let error = rejection(
            "[[role_slots]]\nrole = \"reviewer\"\nharness = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
        );

        assert!(error.contains("reviewer"), "{error}");
        assert!(error.contains("implementation"), "the error lists the roles: {error}");
        assert!(error.contains("line"), "the error names the line: {error}");
    }

    #[test]
    fn a_role_with_an_empty_pool_says_so_when_work_waits() {
        let reason = crate::daemon::WaitReason::NoFreeSlot { role: Role::Implementation, skipped: Vec::new() };

        let text = reason.to_string();

        assert_eq!(text, "no free implementation slot: its pool has no entries");
    }

    #[test]
    fn an_entry_on_an_unlisted_harness_is_rejected_by_name() {
        let error =
            rejection("[[role_slots]]\nrole = \"spec\"\nharness = \"codex\"\ndaytime_slots = 1\nnighttime_slots = 1\n");

        assert!(error.contains("harness codex, which no [[harnesses]] entry lists"), "{error}");
    }

    #[test]
    fn a_role_with_zero_slots_in_both_windows_is_rejected() {
        let error = rejection(
            "[[role_slots]]\nrole = \"spec\"\nharness = \"claude\"\ndaytime_slots = 0\nnighttime_slots = 0\n",
        );

        assert!(error.contains("role spec has [[role_slots]] entries but zero slots in both windows"), "{error}");
    }

    #[test]
    fn a_leftover_routing_table_is_rejected_with_a_pointer_to_role_pools() {
        let error = rejection("[[routing]]\nissue_type = \"Docs\"\nharness = \"claude\"\n");

        assert!(error.contains("[[routing]] was removed"), "{error}");
        assert!(error.contains("role a slot pool with [[role_slots]]"), "{error}");
    }

    #[test]
    fn two_entries_with_the_same_role_harness_and_resolved_model_are_rejected() {
        let entry = "[[role_slots]]\nrole = \"spec\"\nharness = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n";
        let error = rejection(&format!("{entry}\n{entry}model = \"sonnet\"\n"));

        assert!(error.contains("role spec lists claude/sonnet in [[role_slots]] more than once"), "{error}");
    }

    #[test]
    fn mode_belongs_to_demiurge_entries_and_effort_to_every_role_but_the_demiurge() {
        let spec_mode = rejection(
            "[[role_slots]]\nrole = \"spec\"\nharness = \"claude\"\nmode = \"plan\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
        );
        let demiurge_effort = rejection(
            "[demiurge]\n\n[[role_slots]]\nrole = \"demiurge\"\nharness = \"claude\"\neffort = \"high\"\n\
             daytime_slots = 1\nnighttime_slots = 1\n",
        );

        assert!(spec_mode.contains("role spec sets mode"), "{spec_mode}");
        assert!(demiurge_effort.contains("role demiurge sets effort"), "{demiurge_effort}");
    }

    #[test]
    fn demiurge_entries_need_a_demiurge_table_without_its_own_harness_or_models() {
        let entry =
            "[[role_slots]]\nrole = \"demiurge\"\nharness = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n";

        let without_table = rejection(entry);
        let beside_harness = rejection(&format!("[demiurge]\nharness = \"claude\"\n\n{entry}"));
        let beside_models = rejection(&format!("[demiurge.models]\nclaude = [\"opus\"]\n\n{entry}"));

        assert!(without_table.contains("no [demiurge] table"), "{without_table}");
        assert!(beside_harness.contains("cannot sit beside [demiurge].harness"), "{beside_harness}");
        assert!(beside_models.contains("cannot sit beside [demiurge].harness or [demiurge.models]"), "{beside_models}");
    }

    #[test]
    fn demiurge_entries_open_at_the_hour_are_its_candidates_in_order() {
        let config = parse(
            "[demiurge]\neffort = \"high\"\n\n\
             [[role_slots]]\nrole = \"demiurge\"\nharness = \"claude\"\nmodel = \"fable\"\nmode = \"orchestrator\"\n\
             daytime_slots = 0\nnighttime_slots = 1\n\n\
             [[role_slots]]\nrole = \"demiurge\"\nharness = \"pi\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
        )
        .expect("config");
        let candidate = |harness: &str, model: &str, mode: Option<&str>| DemiurgeModelCandidate {
            harness: harness.to_owned(),
            model: model.to_owned(),
            mode: mode.map(str::to_owned),
        };

        let night = config.demiurge_candidates(2).expect("night");
        let day = config.demiurge_candidates(14).expect("day");

        assert_eq!(
            night,
            [candidate("claude", "fable", Some("orchestrator")), candidate("pi", "llama.cpp/qwen", None)]
        );
        assert_eq!(day, [candidate("pi", "llama.cpp/qwen", None)], "an entry with no daytime slots is skipped by day");
        assert_eq!(config.demiurge_chain().expect("chain"), night, "the whole chain ignores the hour");
    }

    #[test]
    fn without_demiurge_entries_the_candidates_are_the_demiurge_table_chain() {
        let config = parse("[demiurge]\nharness = \"claude\"\n").expect("config");

        let candidates = config.demiurge_candidates(14).expect("candidates");

        assert_eq!(candidates, config.demiurge.as_ref().expect("[demiurge]").candidates().expect("chain"));
    }

    fn terminal(labels: &[(&str, &str)]) -> TerminalInfo {
        TerminalInfo {
            address: "t1".to_owned(),
            name: None,
            cwd: PathBuf::from("/repo"),
            status_state: "working".to_owned(),
            labels: labels
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect::<BTreeMap<_, _>>(),
            activity: TerminalActivity::default(),
        }
    }

    #[test]
    fn a_terminal_keeps_the_role_its_stage_label_launched_it_with() {
        let role = |stage: &str| Role::of_terminal(&terminal(&[(STAGE_LABEL, stage)]));

        assert_eq!(role("spec"), Some(Role::Spec));
        assert_eq!(role("implement"), Some(Role::Implementation));
        assert_eq!(role("repair"), Some(Role::Implementation));
        assert_eq!(Role::of_terminal(&terminal(&[(DEMIURGE_ROLE_LABEL, DEMIURGE_ROLE_VALUE)])), Some(Role::Demiurge));
        assert_eq!(Role::of_terminal(&terminal(&[])), None, "a terminal outside the daemon has no role");
    }

    #[test]
    fn an_entry_runs_the_agents_of_its_role_harness_and_model_only() {
        let config = parse(ROLE_SLOTS).expect("config");
        let spec = config.role_pool(Role::Spec).remove(0);
        let agent = |stage: &str, harness: &str, model: &str| {
            terminal(&[(STAGE_LABEL, stage), (HARNESS_LABEL, harness), (MODEL_LABEL, model)])
        };

        assert!(spec.runs(&agent("spec", "claude", "fable")));
        assert!(!spec.runs(&agent("implement", "claude", "fable")));
        assert!(!spec.runs(&agent("spec", "claude", "sonnet")));
        assert!(!spec.runs(&agent("spec", "pi", "fable")));
    }

    #[test]
    fn an_implicit_entry_runs_its_roles_agents_on_its_harness_whatever_their_model() {
        let config = parse("").expect("config");
        let claude = config.role_pool(Role::Implementation).remove(0);
        let agent = |stage: &str, harness: &str| {
            terminal(&[(STAGE_LABEL, stage), (HARNESS_LABEL, harness), (MODEL_LABEL, "claude-opus")])
        };

        assert!(claude.runs(&agent("implement", "claude")));
        assert!(!claude.runs(&agent("spec", "claude")));
        assert!(!claude.runs(&agent("implement", "pi")));
    }
}
