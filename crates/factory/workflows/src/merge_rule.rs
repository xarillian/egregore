//! The `Review triage` merge rule, a status check required by the default branch's ruleset that only the repository
//! admin role can bypass. `egregore sync` sets it up and `egregore diagnose` catches drift.

use egregore_factory_rules::config::{ForgeKind, ProjectConfig, ReviewRuns};
use egregore_factory_rules::daemon::{DaemonConfig, Identity};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{BranchRuleset, Bypasser, CheckSource, CodeForge, RequiredCheck};
pub use egregore_factory_rules::triage::review_rules::REVIEW_TRIAGE;

use crate::diagnose::DoctorFinding;

/// Name of the ruleset `egregore sync` creates when no ruleset applies to the default branch.
const NEW_RULESET: &str = "Require review triage";

/// What `egregore sync` did to the default branch's rulesets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeRuleSync {
    /// The ruleset already required the check and let the repository admin role bypass it.
    AlreadyRequired { ruleset: String },
    /// The ruleset now requires the check and lets the repository admin role bypass it.
    AddedTo { ruleset: String },
    /// The rulesets required the check from another source, and now require it from the one that posts it.
    Corrected { rulesets: Vec<String> },
    /// No ruleset applied to the branch, so sync created one.
    Created { ruleset: String },
}

/// The identity the daemon of this machine posts commit statuses with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusPoster {
    /// The GitHub App with this id.
    App(u64),
    /// The operator's own token, which a merge rule cannot name.
    Operator,
    /// No machine config says, as in CI.
    Unknown,
}

impl StatusPoster {
    /// Returns the poster that the machine config names, or [`Self::Unknown`] when there is none.
    #[must_use]
    pub fn of_machine(machine: Option<&DaemonConfig>) -> Self {
        let Some(machine) = machine else {
            return Self::Unknown;
        };
        match (machine.identity(), &machine.github_app) {
            (Identity::Servitor, Some(app)) => Self::App(app.app_id),
            _ => Self::Operator,
        }
    }

    /// Returns whose `Review triage` status the merge rule of `project` must ask for.
    #[must_use]
    pub fn triage_source(self, project: &ProjectConfig) -> CheckSource {
        match (project.forge.kind, project.review.runs, self) {
            (ForgeKind::GitHub, ReviewRuns::Ci, _) => CheckSource::ForgeCi,
            (ForgeKind::GitHub, ReviewRuns::Daemon, Self::App(id)) => CheckSource::App(id),
            _ => CheckSource::Anyone,
        }
    }

    /// Returns whether a rule that asks for the status of `source` suits `project`. Without a machine config, any
    /// source may be the daemon's except GitHub Actions.
    fn accepts(self, source: CheckSource, project: &ProjectConfig) -> bool {
        let unnamed = self == Self::Unknown && project.review.runs == ReviewRuns::Daemon;
        if unnamed { source != CheckSource::ForgeCi } else { source == self.triage_source(project) }
    }
}

/// Makes the default branch of `project` require `Review triage` from whoever posts it, with the repository admin role as
/// a bypass actor.
///
/// Corrects each ruleset on the branch that requires the check from a source that does not suit `poster`, since such a
/// rule would wait for a status that never comes. Otherwise adds the rule to the first ruleset that applies to the
/// branch, or creates a ruleset when none does. Leaves a ruleset that already blocks merges unchanged.
///
/// # Errors
///
/// Returns [`egregore_factory_rules::error::Error::Forge`] or [`egregore_factory_rules::error::Error::Http`] on API failure.
pub fn sync_merge_rule(forge: &dyn CodeForge, project: &ProjectConfig, poster: StatusPoster) -> Result<MergeRuleSync> {
    let branch = &project.default_branch;
    let accepts = |source: CheckSource| poster.accepts(source, project);
    let rulesets = forge.branch_rulesets(branch)?;
    // Keep a source that already suits the poster, so a machine that cannot name the App never unpins it.
    let kept = rulesets.iter().flat_map(triage_sources).find(|source| accepts(*source));
    let source = kept.unwrap_or_else(|| poster.triage_source(project));
    let check = RequiredCheck { context: REVIEW_TRIAGE.to_owned(), source };
    let mut corrected = Vec::new();
    for ruleset in rulesets.iter().filter(|ruleset| triage_sources(ruleset).any(|source| !accepts(source))) {
        forge.add_merge_rule(ruleset.id, &check)?;
        corrected.push(ruleset.name.clone());
    }
    if !corrected.is_empty() {
        return Ok(MergeRuleSync::Corrected { rulesets: corrected });
    }
    if let Some(blocking) =
        rulesets.iter().find(|ruleset| triage_sources(ruleset).any(accepts) && admin_bypasses(ruleset))
    {
        return Ok(MergeRuleSync::AlreadyRequired { ruleset: blocking.name.clone() });
    }
    if let Some(first) = rulesets.first() {
        forge.add_merge_rule(first.id, &check)?;
        return Ok(MergeRuleSync::AddedTo { ruleset: first.name.clone() });
    }
    let created = forge.create_merge_rule(NEW_RULESET, branch, &check)?;
    Ok(MergeRuleSync::Created { ruleset: created })
}

/// Checks that the default branch of `project` requires `Review triage` from whoever posts it, and that no one but the
/// repository admin role can bypass it.
///
/// `forge` is the forge to read rulesets from, or the reason it is unavailable.
pub(crate) fn check_merge_rule(
    forge: std::result::Result<&dyn CodeForge, &str>,
    project: &ProjectConfig,
    poster: StatusPoster,
) -> DoctorFinding {
    let branch = &project.default_branch;
    let forge = match forge {
        Ok(forge) => forge,
        Err(reason) => return DoctorFinding::skip("merge-rule", format!("cannot read the forge: {reason}")),
    };
    let rulesets = match forge.branch_rulesets(branch) {
        Ok(rulesets) => rulesets,
        Err(err) => return DoctorFinding::skip("merge-rule", format!("cannot read the forge: {err}")),
    };
    let accepts = |source: CheckSource| poster.accepts(source, project);
    let requiring: Vec<&BranchRuleset> =
        rulesets.iter().filter(|ruleset| triage_sources(ruleset).any(accepts)).collect();
    if requiring.is_empty() {
        let from = match poster.triage_source(project) {
            CheckSource::ForgeCi => " from CI".to_owned(),
            CheckSource::App(id) => format!(" from GitHub App {id}"),
            CheckSource::Anyone => " from the identity that posts it".to_owned(),
        };
        return DoctorFinding::fail(
            "merge-rule",
            format!("`{branch}` does not require `{REVIEW_TRIAGE}`{from}; `egregore sync` adds it"),
        );
    }
    let never_met = |source: CheckSource| source != CheckSource::Anyone && !accepts(source);
    if let Some(rule) = rulesets.iter().find(|ruleset| triage_sources(ruleset).any(never_met)) {
        return DoctorFinding::fail(
            "merge-rule",
            format!(
                "ruleset `{}` requires `{REVIEW_TRIAGE}` on `{branch}` from a source that does not post it, so nothing can \
                 merge; `egregore sync` corrects it",
                rule.name
            ),
        );
    }
    if let Some(rule) = requiring.iter().find(|ruleset| only_admin_bypasses(ruleset)) {
        return DoctorFinding::pass(
            "merge-rule",
            format!(
                "ruleset `{}` requires `{REVIEW_TRIAGE}` on `{branch}`, and only the repository admin role can bypass it",
                rule.name
            ),
        );
    }
    let others = bypassers_besides_admin(&requiring).join(", ");
    DoctorFinding::fail("merge-rule", format!("{others} can bypass `{REVIEW_TRIAGE}` on `{branch}`"))
}

/// Returns whose status `ruleset` accepts as `Review triage`, once for each check it requires under that name.
fn triage_sources(ruleset: &BranchRuleset) -> impl Iterator<Item = CheckSource> {
    ruleset.required_checks.iter().filter(|check| check.context == REVIEW_TRIAGE).map(|check| check.source)
}

fn admin_bypasses(ruleset: &BranchRuleset) -> bool {
    ruleset.bypassers.contains(&Bypasser::RepositoryAdmin)
}

/// Names everyone other than the repository admin role whom any of `rulesets` lets bypass it, each once.
fn bypassers_besides_admin<'a>(rulesets: &[&'a BranchRuleset]) -> Vec<&'a str> {
    let mut others: Vec<&str> = rulesets
        .iter()
        .flat_map(|ruleset| &ruleset.bypassers)
        .filter_map(|bypasser| match bypasser {
            Bypasser::RepositoryAdmin => None,
            Bypasser::Other(name) => Some(name.as_str()),
        })
        .collect();
    others.sort_unstable();
    others.dedup();
    others
}

fn only_admin_bypasses(ruleset: &BranchRuleset) -> bool {
    ruleset.bypassers.iter().all(|bypasser| *bypasser == Bypasser::RepositoryAdmin)
}
