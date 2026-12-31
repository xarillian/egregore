//! Roles and their slot pools: which kind of work an agent launches for, and the `(harness, model, effort)` entries
//! that work may run on.

use std::collections::BTreeSet;
use std::fmt;

use schemars::JsonSchema;
use serde::Deserialize;

use crate::aeon::{AeonConfig, AeonModelCandidate, is_aeon_terminal};
use crate::config::ReviewerPair;
use crate::context_limit::written_limit;
use crate::error::{Error, Result};
use crate::machine::{DaemonConfig, HarnessPoolEntry, ScheduleConfig};
use crate::persistent::{ArchonConfig, validate_project_archon_name};
use crate::project_archons::names_archon_of;
use crate::stage::AgentStage;
use egregore_contracts::{ContextLimit, HookProfile, TerminalInfo};
use egregore_contracts::{HARNESS_LABEL, MODEL_LABEL, STAGE_LABEL};

/// Kind of work an agent launches for. Each role draws its slots from its own pool.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Spec,
    Implementation,
    /// Reviews the changes of implementing agents. It has no pool, because `[adversarial_review]` names its harness and
    /// model.
    Reviewer,
    Aeon,
    Archon(String),
}

impl Role {
    /// Every built-in role, in the order `egregore status` lists them.
    pub const ALL: [Self; 4] = [Self::Spec, Self::Implementation, Self::Reviewer, Self::Aeon];

    /// Built-in roles that draw their slots from a pool. The aeon holds none, so its pool only orders its model chain. A
    /// reviewer holds a slot of its harness and has no pool.
    pub const SLOT_HOLDING: [Self; 2] = [Self::Spec, Self::Implementation];

    /// Parses a role name from configuration (`spec`, `implementation`, `reviewer`, `aeon`, or a valid persistent agent name).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `raw` is not a built-in role or a valid custom persistent agent name.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "spec" => Ok(Self::Spec),
            "implementation" => Ok(Self::Implementation),
            "reviewer" => Ok(Self::Reviewer),
            "aeon" => Ok(Self::Aeon),
            other => {
                validate_project_archon_name(other)?;
                Ok(Self::Archon(other.to_owned()))
            }
        }
    }

    /// Returns the role's name as `[[role_slots]]` and `[agents.<role>]` spell it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Spec => "spec",
            Self::Implementation => "implementation",
            Self::Reviewer => "reviewer",
            Self::Aeon => "aeon",
            Self::Archon(name) => name.as_str(),
        }
    }

    /// Returns whether this role is an archon (`aeon` or a configured `[archons.<name>]`).
    #[must_use]
    pub const fn is_archon(&self) -> bool {
        matches!(self, Self::Aeon | Self::Archon(_))
    }

    /// Returns which of egregore's hooks an agent of this role runs.
    #[must_use]
    pub const fn hook_profile(&self) -> HookProfile {
        match self {
            Self::Spec | Self::Implementation => HookProfile::TaskBranch,
            Self::Reviewer => HookProfile::Reviewer,
            Self::Aeon => HookProfile::Aeon,
            Self::Archon(_) => HookProfile::Archon,
        }
    }

    /// Returns the role `terminal` launched with, read from its stage label, or `None` for a terminal the daemon did
    /// not launch.
    ///
    /// The stage label is set at launch and never changes, so a repair message to an implementing agent keeps it in
    /// the `implementation` pool.
    #[must_use]
    pub fn of_terminal(terminal: &TerminalInfo) -> Option<Self> {
        if is_aeon_terminal(terminal) {
            return Some(Self::Aeon);
        }
        AgentStage::from_label(terminal.labels.get(STAGE_LABEL)?).map(Self::of_stage)
    }

    /// Returns the role an agent working at `stage` launches in. Repairs launch as implementing agents.
    #[must_use]
    pub const fn of_stage(stage: AgentStage) -> Self {
        match stage {
            AgentStage::Spec => Self::Spec,
            AgentStage::Implement | AgentStage::Repair => Self::Implementation,
            AgentStage::Review => Self::Reviewer,
        }
    }
}

impl<'de> Deserialize<'de> for Role {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Role {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("Role")
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "description": "Built-in role (`spec`, `implementation`, `reviewer`, `aeon`) or the name of a configured archon. A project's archon is named `<owner>__<repo>__<name>`."
        })
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One `[[role_slots]]` entry as written in `~/.config/egregore/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleSlotEntry {
    /// Role the entry serves.
    pub role: Role,
    /// Harness the role runs on. It needs a `[harnesses.<name>]` table.
    pub harness: String,
    /// Model the role runs. Without it, the harness's `default_model`.
    pub model: Option<String>,
    /// Reasoning effort the role runs at. Without it, the harness's `default_effort`.
    pub effort: Option<String>,
    /// Harness-specific agent mode. Only archon (`aeon` or `[archons.<name>]`) entries take one.
    pub mode: Option<String>,
    /// Context tokens the role is limited to on this entry. Without it, the archon's `context_limit`, then the
    /// harness's, then 400,000.
    pub context_limit: Option<u64>,
    /// Agents of the role this entry may run at once during the daytime window.
    pub daytime_slots: usize,
    /// Agents of the role this entry may run at once outside the daytime window.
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
    pub context_limit: ContextLimit,
    pub daytime_slots: usize,
    pub nighttime_slots: usize,
    /// Whether the entry stands in for a `[harnesses.<name>]` table because the role has no `[[role_slots]]` of its own.
    pub implicit: bool,
}

impl PoolEntry {
    /// Returns whether the entry has a slot by day or by night.
    #[must_use]
    pub(crate) const fn has_slots(&self) -> bool {
        has_slots(self.daytime_slots, self.nighttime_slots)
    }

    fn configured(entry: &RoleSlotEntry, archon: Option<&ArchonConfig>, harness: &HarnessPoolEntry) -> Self {
        Self {
            role: entry.role.clone(),
            harness: entry.harness.clone(),
            model: or_default(entry.model.as_deref(), &harness.default_model),
            effort: or_default(entry.effort.as_deref(), &harness.default_effort),
            mode: entry.mode.clone(),
            context_limit: written_limit(Some(entry), archon, Some(harness)),
            daytime_slots: entry.daytime_slots,
            nighttime_slots: entry.nighttime_slots,
            implicit: false,
        }
    }

    fn implicit(role: &Role, harness: &HarnessPoolEntry) -> Self {
        Self {
            role: role.clone(),
            harness: harness.name.clone(),
            model: harness.default_model.clone(),
            effort: harness.default_effort.clone(),
            mode: None,
            context_limit: written_limit(None, None, Some(harness)),
            daytime_slots: harness.daytime_slots,
            nighttime_slots: harness.nighttime_slots,
            implicit: true,
        }
    }

    /// Returns what a reviewer on `harness` runs: `model`, or the harness's `default_model` without one, at the harness's
    /// `default_effort`.
    fn of_reviewer(harness: &HarnessPoolEntry, model: Option<&str>) -> Self {
        Self { model: or_default(model, &harness.default_model), ..Self::implicit(&Role::Reviewer, harness) }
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
        Role::of_terminal(terminal).as_ref() == Some(&self.role)
            && label(HARNESS_LABEL) == self.harness
            && (self.implicit || label(MODEL_LABEL) == self.model)
    }

    /// Returns the aeon launch candidate this entry describes.
    #[must_use]
    pub fn aeon_candidate(&self) -> AeonModelCandidate {
        AeonModelCandidate {
            harness: self.harness.clone(),
            model: self.model.clone(),
            mode: self.mode.clone(),
            context_limit: self.context_limit.clone(),
        }
    }
}

fn or_default(value: Option<&str>, default: &str) -> String {
    value.map(str::trim).filter(|value| !value.is_empty()).unwrap_or(default).to_owned()
}

/// One resolved launch candidate for a configured archon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonModelCandidate {
    pub harness: String,
    pub model: String,
    pub effort: String,
    pub mode: Option<String>,
    pub context_limit: ContextLimit,
}

impl ArchonModelCandidate {
    fn of_entry(entry: &RoleSlotEntry, archon: &ArchonConfig, harness: &HarnessPoolEntry) -> Self {
        let effort = or_default(Some(&archon.effort), &harness.default_effort);
        Self {
            harness: entry.harness.clone(),
            model: or_default(entry.model.as_deref(), &harness.default_model),
            effort: or_default(entry.effort.as_deref(), &effort),
            mode: entry.mode.clone(),
            context_limit: written_limit(Some(entry), Some(archon), Some(harness)),
        }
    }

    fn of_harness(archon: &ArchonConfig, harness: &HarnessPoolEntry) -> Self {
        Self {
            harness: harness.name.clone(),
            model: or_default(archon.model.as_deref(), &harness.default_model),
            effort: or_default(Some(&archon.effort), &harness.default_effort),
            mode: None,
            context_limit: written_limit(None, Some(archon), Some(harness)),
        }
    }
}

impl DaemonConfig {
    /// Returns whether agents may start on `harness`. One whose `[harnesses.<name>]` table has no slot by day or by night
    /// is turned off, whatever slots its roles have on it. One without a table is not, since the aeon's
    /// [`AeonConfig::default_chain`] can run on it.
    fn may_start_agents_on(&self, harness: &str) -> bool {
        self.harness(harness).is_none_or(HarnessPoolEntry::has_slots)
    }

    /// Returns the roles and archons that may run on `harness` by day or by night. Empty for a harness that is turned off.
    #[must_use]
    pub fn roles_on(&self, harness: &str) -> Vec<Role> {
        if !self.may_start_agents_on(harness) {
            return Vec::new();
        }
        let runs = |role: &Role| match role {
            Role::Spec | Role::Implementation => {
                self.role_pool(role).iter().any(|entry| entry.has_slots() && entry.harness == harness)
            }
            // `[adversarial_review]` of each project decides where its reviewers run.
            Role::Reviewer => false,
            Role::Aeon => {
                self.aeon_chain_where(PoolEntry::has_slots).iter().any(|candidate| candidate.harness == harness)
            }
            Role::Archon(name) => {
                self.archon_chain_where(name, has_slots).iter().any(|candidate| candidate.harness == harness)
            }
        };
        all_known_roles(self).into_iter().filter(runs).collect()
    }

    /// Returns `role`'s pool in config order: its `[[role_slots]]` entries, or one implicit entry per
    /// `[harnesses.<name>]` table when it has none.
    ///
    /// Archon roles (`aeon` and `[archons.<name>]`) and the reviewer have no implicit entries. Without `aeon` entries,
    /// the aeon runs [`AeonConfig::default_chain`].
    #[must_use]
    pub fn role_pool(&self, role: &Role) -> Vec<PoolEntry> {
        let configured: Vec<PoolEntry> = self
            .role_slots
            .iter()
            .filter(|entry| &entry.role == role)
            .filter_map(|entry| Some(PoolEntry::configured(entry, self.archon(role), self.harness(&entry.harness)?)))
            .collect();
        if !configured.is_empty() || role.is_archon() || *role == Role::Reviewer {
            return configured;
        }
        self.harnesses.iter().map(|harness| PoolEntry::implicit(role, harness)).collect()
    }

    /// Returns the launch candidates of the custom archon `name` open at `hour`: its `[[role_slots]]` entries, else the
    /// `harness` that the archon sets, else every `[harnesses.<name>]` table.
    ///
    /// Effort precedence is `[[role_slots]].effort`, then the archon's `effort`, then the harness's `default_effort`.
    #[must_use]
    pub fn archon_candidates(&self, name: &str, hour: u8) -> Vec<ArchonModelCandidate> {
        self.archon_chain_where(name, |daytime, nighttime| self.schedule.slots_at(hour, daytime, nighttime) > 0)
    }

    /// Returns every launch candidate of the custom archon `name`, whatever the hour.
    #[must_use]
    pub fn archon_chain(&self, name: &str) -> Vec<ArchonModelCandidate> {
        self.archon_chain_where(name, |_, _| true)
    }

    fn archon_chain_where(&self, name: &str, open: impl Fn(usize, usize) -> bool) -> Vec<ArchonModelCandidate> {
        let Some(archon) = self.archons.iter().find(|archon| archon.name == name) else {
            return Vec::new();
        };
        let role = Role::Archon(name.to_owned());
        let configured: Vec<(&RoleSlotEntry, &HarnessPoolEntry)> = self
            .role_slots
            .iter()
            .filter(|entry| entry.role == role)
            .filter_map(|entry| Some((entry, self.harness(&entry.harness)?)))
            .collect();
        if !configured.is_empty() {
            return configured
                .into_iter()
                .filter(|(entry, _)| open(entry.daytime_slots, entry.nighttime_slots))
                .map(|(entry, harness)| ArchonModelCandidate::of_entry(entry, archon, harness))
                .collect();
        }
        self.harnesses
            .iter()
            .filter(|harness| archon.harness.as_ref().is_none_or(|chosen| *chosen == harness.name))
            .filter(|harness| open(harness.daytime_slots, harness.nighttime_slots))
            .map(|harness| ArchonModelCandidate::of_harness(archon, harness))
            .collect()
    }

    /// Returns the aeon's launch candidates in order: its pool entries open at `hour`, or
    /// [`AeonConfig::default_chain`] when it has no `aeon` entries. Without `[aeon]` there are none.
    #[must_use]
    pub fn aeon_candidates(&self, hour: u8) -> Vec<AeonModelCandidate> {
        self.aeon_chain_where(|entry| entry.slot_limit(self.schedule, hour) > 0)
    }

    /// Returns the aeon's whole model chain, whatever the hour: every `aeon` entry, or the default chain.
    #[must_use]
    pub fn aeon_chain(&self) -> Vec<AeonModelCandidate> {
        self.aeon_chain_where(|_| true)
    }

    fn aeon_chain_where(&self, open: impl Fn(&PoolEntry) -> bool) -> Vec<AeonModelCandidate> {
        if self.aeon.is_none() {
            return Vec::new();
        }
        let pool = self.role_pool(&Role::Aeon);
        if pool.is_empty() {
            let limited = |candidate: AeonModelCandidate| {
                let context_limit = written_limit(None, None, self.harness(&candidate.harness));
                AeonModelCandidate { context_limit, ..candidate }
            };
            return AeonConfig::default_chain().into_iter().map(limited).collect();
        }
        pool.iter().filter(|entry| open(entry)).map(PoolEntry::aeon_candidate).collect()
    }

    /// Returns the archon that `role` names, or `None` for a role that is not a configured archon.
    fn archon(&self, role: &Role) -> Option<&ArchonConfig> {
        self.archons.iter().find(|agent| agent.name == role.as_str())
    }

    /// Returns the `[harnesses.<name>]` table named `name`.
    pub fn harness(&self, name: &str) -> Option<&HarnessPoolEntry> {
        self.harnesses.iter().find(|harness| harness.name == name)
    }

    /// Returns what the reviewer that `pair` names runs, or `None` when its harness has no slot by day or by night.
    #[must_use]
    pub fn reviewer_entry(&self, pair: &ReviewerPair) -> Option<PoolEntry> {
        let harness = self.harness(&pair.harness).filter(|harness| harness.has_slots())?;
        Some(PoolEntry::of_reviewer(harness, pair.model.as_deref()))
    }
}

/// Checks every `[[role_slots]]` entry against the harnesses, the other entries, `[aeon]`, and `[archons]`.
pub(crate) fn validate_role_slots(config: &DaemonConfig) -> Result<()> {
    for entry in &config.role_slots {
        require_known_role(config, &entry.role)?;
        require_listed_harness(config, entry)?;
        require_role_options(entry)?;
    }
    for role in roles_with_entries(config) {
        let pool: Vec<&RoleSlotEntry> = config.role_slots.iter().filter(|entry| entry.role == *role).collect();
        require_some_slots(role, &pool)?;
    }
    for archon in &config.archons {
        require_listed_archon_harness(config, archon)?;
    }
    reject_duplicate_entries(config)?;
    require_aeon_table(config)
}

pub(crate) fn require_known_role(config: &DaemonConfig, role: &Role) -> Result<()> {
    let Role::Archon(name) = role else {
        return Ok(());
    };
    // A project's file can come and go with a branch, so its absence does not make the machine config invalid.
    let is_known = config.archons.iter().any(|archon| archon.name == *name)
        || config.projects.iter().any(|project| names_archon_of(project, name));
    if is_known {
        return Ok(());
    }
    Err(Error::Config(format!(
        "unknown role `{name}`: expected `spec`, `implementation`, `aeon`, a declared [archons.{name}] table, a file \
         {name}.toml in the archons folder beside the machine config, or an archon of a listed project, named \
         `<owner>__<repo>__<name>`"
    )))
}

/// Returns each role that has a `[[role_slots]]` entry, once. It can be a project's archon that has no file now.
fn roles_with_entries(config: &DaemonConfig) -> BTreeSet<&Role> {
    config.role_slots.iter().map(|entry| &entry.role).collect()
}

pub(crate) fn all_known_roles(config: &DaemonConfig) -> Vec<Role> {
    Role::ALL.into_iter().chain(config.archons.iter().map(|agent| Role::Archon(agent.name.clone()))).collect()
}

fn require_listed_harness(config: &DaemonConfig, entry: &RoleSlotEntry) -> Result<()> {
    if config.harness(&entry.harness).is_some() {
        return Ok(());
    }
    Err(Error::Config(format!(
        "[[role_slots]] entry for role {} names harness {}, which no [harnesses.{}] table lists",
        entry.role, entry.harness, entry.harness
    )))
}

fn require_listed_archon_harness(config: &DaemonConfig, archon: &ArchonConfig) -> Result<()> {
    match &archon.harness {
        Some(harness) if config.harness(harness).is_none() => {
            Err(archon.refusal("", &format!("names harness {harness}, which no [harnesses.{harness}] table lists")))
        }
        Some(_) | None => Ok(()),
    }
}

fn require_role_options(entry: &RoleSlotEntry) -> Result<()> {
    if entry.role == Role::Reviewer {
        return Err(Error::Config(
            "[[role_slots]] has an entry for role reviewer, which takes none: a reviewer uses a slot of its harness, and \
             [adversarial_review] names the harness and the model"
                .to_owned(),
        ));
    }
    if entry.role == Role::Aeon && entry.effort.is_some() {
        return Err(Error::Config(
            "[[role_slots]] entry for role aeon sets effort. Set it in [aeon] instead".to_owned(),
        ));
    }
    if !entry.role.is_archon() && entry.mode.is_some() {
        return Err(Error::Config(format!(
            "[[role_slots]] entry for role {} sets mode, which only archon entries take",
            entry.role
        )));
    }
    Ok(())
}

/// Returns whether either window has a slot.
pub(crate) const fn has_slots(daytime_slots: usize, nighttime_slots: usize) -> bool {
    daytime_slots > 0 || nighttime_slots > 0
}

fn require_some_slots(role: &Role, pool: &[&RoleSlotEntry]) -> Result<()> {
    if pool.iter().any(|entry| has_slots(entry.daytime_slots, entry.nighttime_slots)) {
        return Ok(());
    }
    Err(Error::Config(format!("role {role} has [[role_slots]] entries but zero slots in both windows")))
}

/// Rejects two entries with the same role, harness, and model, which would share their holders so neither limit holds.
fn reject_duplicate_entries(config: &DaemonConfig) -> Result<()> {
    let mut seen = BTreeSet::new();
    for role in roles_with_entries(config) {
        for entry in config.role_pool(role).into_iter().filter(|entry| !entry.implicit) {
            let label = entry.label();
            if !seen.insert((role.clone(), entry.harness, entry.model)) {
                return Err(Error::Config(format!("role {role} lists {label} in [[role_slots]] more than once")));
            }
        }
    }
    Ok(())
}

/// Requires `[aeon]` beside `aeon` entries, since the table turns the aeon on.
fn require_aeon_table(config: &DaemonConfig) -> Result<()> {
    if config.aeon.is_some() || !config.role_slots.iter().any(|entry| entry.role == Role::Aeon) {
        return Ok(());
    }
    Err(Error::Config("[[role_slots]] has aeon entries but no [aeon] table turns the aeon on".to_owned()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{PoolEntry, Role};
    use crate::aeon::{AEON_ROLE_LABEL, AEON_ROLE_VALUE, AeonConfig, AeonModelCandidate};
    use crate::machine::DaemonConfig;
    use egregore_contracts::{HARNESS_LABEL, MODEL_LABEL, STAGE_LABEL};
    use egregore_contracts::{TerminalActivity, TerminalInfo};

    const HARNESSES: &str = r#"
[harnesses.claude]
daytime_slots = 2
nighttime_slots = 3
default_model = "sonnet"
default_effort = "high"

[harnesses.pi]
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
    fn a_role_takes_the_name_of_a_projects_archon_and_no_malformed_or_longer_one() {
        // Setup
        let longest = "a".repeat(64);
        let names = ["acme__app__docs", &longest, "Not A Name", &"a".repeat(65)];

        // Execute
        let parsed = names.map(|name| Role::parse(name).ok());

        // Assert
        let archon = |name: &str| Some(Role::Archon(name.to_owned()));
        assert_eq!(parsed, [archon("acme__app__docs"), archon(&longest), None, None]);
    }

    #[test]
    fn spec_work_launches_as_spec_and_implementation_and_repair_as_implementation() {
        assert_eq!(Role::of_stage(crate::stage::AgentStage::Spec), Role::Spec);
        assert_eq!(Role::of_stage(crate::stage::AgentStage::Implement), Role::Implementation);
        assert_eq!(Role::of_stage(crate::stage::AgentStage::Repair), Role::Implementation);
    }

    #[test]
    fn a_harness_or_an_entry_without_slots_at_any_hour_runs_no_role() {
        // Setup
        let off = "[harnesses.antigravity]\ndaytime_slots = 0\nnighttime_slots = 0\ndefault_model = \"gemini\"\n";
        let entry = |daytime_slots: usize| {
            format!(
                "[[role_slots]]\nrole = \"spec\"\nharness = \"pi\"\ndaytime_slots = {daytime_slots}\nnighttime_slots = 0\n\
                 [[role_slots]]\nrole = \"spec\"\nharness = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n"
            )
        };
        let configs = [off.to_owned(), entry(0), entry(1)].map(|extra| parse(&extra).expect("config"));

        // Execute
        let roles = configs.map(|config| ["antigravity", "claude", "pi"].map(|harness| config.roles_on(harness)));

        // Assert
        let both = || vec![Role::Spec, Role::Implementation];
        assert_eq!(roles[0], [vec![], both(), both()]);
        assert_eq!(roles[1], [vec![], both(), vec![Role::Implementation]]);
        assert_eq!(roles[2], [vec![], both(), both()]);
    }

    #[test]
    fn a_harness_that_is_turned_off_runs_no_role_whatever_slots_its_entries_have_and_an_unlisted_one_is_not_off() {
        // Setup
        let entries = ["spec", "implementation", "aeon", "herald"].map(|role| {
            format!(
                "[[role_slots]]\nrole = \"{role}\"\nharness = \"antigravity\"\ndaytime_slots = 1\nnighttime_slots = 1\n"
            )
        });
        let with_slots = |nighttime_slots: usize| {
            parse(&format!(
                "[harnesses.antigravity]\ndaytime_slots = 0\nnighttime_slots = {nighttime_slots}\n\
                 default_model = \"gemini\"\n[aeon]\n[archons.herald]\n{}",
                entries.concat()
            ))
            .expect("config")
        };
        let (off, on) = (with_slots(0), with_slots(1));
        let unlisted = parse("[aeon]\n").expect("config");

        // Execute
        let roles = [&off, &on, &unlisted].map(|config| config.roles_on("antigravity"));

        // Assert
        let every_role = vec![Role::Spec, Role::Implementation, Role::Aeon, Role::Archon("herald".to_owned())];
        assert_eq!(roles, [vec![], every_role, vec![Role::Aeon]]);
    }

    #[test]
    fn a_harness_lists_the_roles_and_archons_with_slots_on_it_by_day_or_by_night_and_none_of_another_harness() {
        // Setup
        let slots = [("spec", "claude", 1, 0), ("aeon", "claude", 1, 0), ("aeon", "pi", 0, 0), ("herald", "pi", 0, 1)];
        let entries = slots.map(|(role, harness, daytime, nighttime)| {
            format!(
                "[[role_slots]]\nrole = \"{role}\"\nharness = \"{harness}\"\n\
                 daytime_slots = {daytime}\nnighttime_slots = {nighttime}\n"
            )
        });
        let config = parse(&format!("[aeon]\n[archons.herald]\n{}", entries.concat())).expect("config");

        // Execute
        let [claude, pi] = ["claude", "pi"].map(|harness| config.roles_on(harness));

        // Assert
        assert_eq!(claude, [Role::Spec, Role::Implementation, Role::Aeon]);
        assert_eq!(pi, [Role::Implementation, Role::Archon("herald".to_owned())]);
    }

    #[test]
    fn an_entry_without_a_model_or_effort_takes_its_harness_defaults() {
        let config = parse(ROLE_SLOTS).expect("config");

        let implementation = config.role_pool(&Role::Implementation);

        assert_eq!(
            implementation.iter().map(labels).collect::<Vec<_>>(),
            [("pi/llama.cpp/qwen".to_owned(), String::new(), "false".to_owned())]
        );
    }

    #[test]
    fn a_role_without_entries_draws_from_every_harness_pool_in_config_order() {
        let config = parse("").expect("config");

        let spec: Vec<_> = config.role_pool(&Role::Spec).iter().map(labels).collect();
        let implementation: Vec<_> = config.role_pool(&Role::Implementation).iter().map(labels).collect();

        let harness_pools = [
            ("claude/sonnet".to_owned(), "high".to_owned(), "true".to_owned()),
            ("pi/llama.cpp/qwen".to_owned(), String::new(), "true".to_owned()),
        ];
        assert_eq!(spec, harness_pools);
        assert_eq!(implementation, harness_pools);
        assert!(config.role_pool(&Role::Aeon).is_empty(), "the aeon keeps its default chain");
    }

    #[test]
    fn an_unknown_role_is_rejected_by_name() {
        let error = rejection(
            "[[role_slots]]\nrole = \"critic\"\nharness = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
        );

        assert!(error.contains("critic"), "{error}");
        assert!(error.contains("implementation"), "the error lists the roles: {error}");
        assert!(error.contains("archons.critic"), "the error names the missing table: {error}");
    }

    #[test]
    fn a_reviewer_has_no_pool_and_takes_no_entry() {
        // Setup
        let entry =
            "[[role_slots]]\nrole = \"reviewer\"\nharness = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n";

        // Execute
        let refused = rejection(entry);
        let pool = parse("").expect("config").role_pool(&Role::Reviewer);

        // Assert
        assert!(refused.contains("role reviewer") && refused.contains("[adversarial_review]"), "{refused}");
        assert_eq!(pool, []);
    }

    #[test]
    fn an_entry_on_an_unlisted_harness_is_rejected_by_name() {
        let error =
            rejection("[[role_slots]]\nrole = \"spec\"\nharness = \"codex\"\ndaytime_slots = 1\nnighttime_slots = 1\n");

        assert!(error.contains("harness codex, which no [harnesses.codex] table lists"), "{error}");
    }

    #[test]
    fn a_role_with_zero_slots_in_both_windows_is_rejected() {
        let error = rejection(
            "[[role_slots]]\nrole = \"spec\"\nharness = \"claude\"\ndaytime_slots = 0\nnighttime_slots = 0\n",
        );

        assert!(error.contains("role spec has [[role_slots]] entries but zero slots in both windows"), "{error}");
    }

    #[test]
    fn two_entries_with_the_same_role_harness_and_resolved_model_are_rejected() {
        let entry = "[[role_slots]]\nrole = \"spec\"\nharness = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n";
        let error = rejection(&format!("{entry}\n{entry}model = \"sonnet\"\n"));

        assert!(error.contains("role spec lists claude/sonnet in [[role_slots]] more than once"), "{error}");
    }

    #[test]
    fn mode_belongs_to_aeon_entries_and_effort_to_every_role_but_the_aeon() {
        let spec_mode = rejection(
            "[[role_slots]]\nrole = \"spec\"\nharness = \"claude\"\nmode = \"plan\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
        );
        let aeon_effort = rejection(
            "[aeon]\n\n[[role_slots]]\nrole = \"aeon\"\nharness = \"claude\"\neffort = \"high\"\n\
             daytime_slots = 1\nnighttime_slots = 1\n",
        );

        assert!(spec_mode.contains("role spec sets mode"), "{spec_mode}");
        assert!(aeon_effort.contains("role aeon sets effort"), "{aeon_effort}");
    }

    #[test]
    fn aeon_entries_need_a_aeon_table() {
        // Setup
        let entry = "[[role_slots]]\nrole = \"aeon\"\nharness = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n";

        // Execute
        let without_table = rejection(entry);

        // Assert
        assert!(without_table.contains("no [aeon] table"), "{without_table}");
    }

    #[test]
    fn aeon_entries_open_at_the_hour_are_its_candidates_in_order() {
        let config = parse(
            "[aeon]\neffort = \"high\"\n\n\
             [[role_slots]]\nrole = \"aeon\"\nharness = \"claude\"\nmodel = \"fable\"\nmode = \"orchestrator\"\n\
             daytime_slots = 0\nnighttime_slots = 1\n\n\
             [[role_slots]]\nrole = \"aeon\"\nharness = \"pi\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
        )
        .expect("config");
        let candidate = |harness: &str, model: &str, mode: Option<&str>| AeonModelCandidate {
            harness: harness.to_owned(),
            model: model.to_owned(),
            mode: mode.map(str::to_owned),
            context_limit: egregore_contracts::ContextLimit::Default,
        };

        let night = config.aeon_candidates(2);
        let day = config.aeon_candidates(14);

        assert_eq!(
            night,
            [candidate("claude", "fable", Some("orchestrator")), candidate("pi", "llama.cpp/qwen", None)]
        );
        assert_eq!(day, [candidate("pi", "llama.cpp/qwen", None)], "an entry with no daytime slots is skipped by day");
        assert_eq!(config.aeon_chain(), night, "the whole chain ignores the hour");
    }

    #[test]
    fn without_aeon_entries_the_candidates_are_the_default_chain() {
        // Setup
        let config = parse("[aeon]\neffort = \"low\"\n").expect("config");

        // Execute
        let candidates = config.aeon_candidates(14);

        // Assert
        assert_eq!(candidates, AeonConfig::default_chain());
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
        assert_eq!(role("review"), Some(Role::Reviewer));
        assert_eq!(Role::of_terminal(&terminal(&[(AEON_ROLE_LABEL, AEON_ROLE_VALUE)])), Some(Role::Aeon));
        assert_eq!(Role::of_terminal(&terminal(&[])), None, "a terminal outside the daemon has no role");
    }

    #[test]
    fn an_entry_runs_the_agents_of_its_role_harness_and_model_only() {
        let config = parse(ROLE_SLOTS).expect("config");
        let spec = config.role_pool(&Role::Spec).remove(0);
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
        let claude = config.role_pool(&Role::Implementation).remove(0);
        let agent = |stage: &str, harness: &str| {
            terminal(&[(STAGE_LABEL, stage), (HARNESS_LABEL, harness), (MODEL_LABEL, "claude-opus")])
        };

        assert!(claude.runs(&agent("implement", "claude")));
        assert!(!claude.runs(&agent("spec", "claude")));
        assert!(!claude.runs(&agent("implement", "pi")));
    }

    #[test]
    fn archon_without_role_slots_falls_back_to_harnesses_open_at_that_hour() {
        // Setup
        let cfg = DaemonConfig::parse(
            r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 0
default_model = "sonnet"
default_effort = "medium"

[harnesses.pi]
daytime_slots = 0
nighttime_slots = 2
default_model = "qwen"
default_effort = "low"

[archons.watcher]
effort = "high"
"#,
        )
        .expect("cfg");

        // Execute
        let day = cfg.archon_candidates("watcher", 12);
        let night = cfg.archon_candidates("watcher", 2);

        // Assert
        assert_eq!(day.len(), 1);
        assert_eq!(day[0].harness, "claude");
        assert_eq!(day[0].model, "sonnet");
        assert_eq!(day[0].effort, "high");
        assert_eq!(night.len(), 1);
        assert_eq!(night[0].harness, "pi");
        assert_eq!(night[0].model, "qwen");
        assert_eq!(night[0].effort, "high");
    }
}
