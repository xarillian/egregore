//! The `Review triage` merge gate: a status check the default branch's ruleset requires, which only the repository
//! admin role can merge past. `egregore sync` sets it up and `egregore diagnose` catches drift.

use egregore_domain::error::Result;
use egregore_domain::ports::{BranchRuleset, Bypasser, CodeForge, RequiredCheck};

use crate::doctor::{CheckStatus, DoctorFinding};

/// Context review triage publishes its commit status under.
pub const REVIEW_TRIAGE: &str = "Review triage";

/// Name of the ruleset `egregore sync` creates when no ruleset applies to the default branch.
const GATE_RULESET: &str = "Review triage gate";

/// What `egregore sync` did to the default branch's rulesets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateSync {
    /// The ruleset already required the check and let the repository admin role bypass it.
    AlreadyGated { ruleset: String },
    /// The ruleset now requires the check and lets the repository admin role bypass it.
    AddedTo { ruleset: String },
    /// No ruleset applied to the branch, so sync created one.
    Created { ruleset: String },
}

/// Makes `branch` require `Review triage` from CI, with the repository admin role as a bypass actor.
///
/// Adds the gate to the first ruleset that applies to `branch`, or creates a ruleset when none does. Leaves a ruleset
/// that already gates merges unchanged.
///
/// # Errors
///
/// Returns [`egregore_domain::error::Error::Forge`] or [`egregore_domain::error::Error::Http`] on API failure.
pub fn sync_merge_gate(forge: &dyn CodeForge, branch: &str) -> Result<GateSync> {
    let check = review_triage_check();
    let rulesets = forge.branch_rulesets(branch)?;
    if let Some(gated) = rulesets.iter().find(|ruleset| gates_merges(ruleset, &check)) {
        return Ok(GateSync::AlreadyGated { ruleset: gated.name.clone() });
    }
    if let Some(first) = rulesets.first() {
        forge.add_merge_gate(first.id, &check)?;
        return Ok(GateSync::AddedTo { ruleset: first.name.clone() });
    }
    forge.create_merge_gate(GATE_RULESET, branch, &check)?;
    Ok(GateSync::Created { ruleset: GATE_RULESET.to_owned() })
}

/// Checks that `branch` requires `Review triage` from CI and that no one but the repository admin role can bypass it.
///
/// `forge` is the forge to read rulesets from, or the reason it is unavailable.
pub(crate) fn check_merge_gate(forge: std::result::Result<&dyn CodeForge, &str>, branch: &str) -> DoctorFinding {
    let finding = |status, detail: String| DoctorFinding { check: "merge-gate".to_owned(), status, detail };
    let forge = match forge {
        Ok(forge) => forge,
        Err(reason) => return finding(CheckStatus::Skip, format!("cannot read the forge: {reason}")),
    };
    let rulesets = match forge.branch_rulesets(branch) {
        Ok(rulesets) => rulesets,
        Err(err) => return finding(CheckStatus::Skip, format!("cannot read the forge: {err}")),
    };
    let check = review_triage_check();
    let requiring: Vec<&BranchRuleset> =
        rulesets.iter().filter(|ruleset| ruleset.required_checks.contains(&check)).collect();
    if requiring.is_empty() {
        let detail = format!("`{branch}` does not require `{REVIEW_TRIAGE}` from CI; `egregore sync` adds it");
        return finding(CheckStatus::Fail, detail);
    }
    if let Some(gate) = requiring.iter().find(|ruleset| only_admin_bypasses(ruleset)) {
        let detail = format!(
            "ruleset `{}` requires `{REVIEW_TRIAGE}` on `{branch}`, and only the repository admin role can bypass it",
            gate.name
        );
        return finding(CheckStatus::Pass, detail);
    }
    let others = bypassers_besides_admin(&requiring).join(", ");
    finding(CheckStatus::Fail, format!("{others} can bypass `{REVIEW_TRIAGE}` on `{branch}`"))
}

/// Only CI may satisfy the check, so a status an agent posts under the same context never opens the gate.
fn review_triage_check() -> RequiredCheck {
    RequiredCheck { context: REVIEW_TRIAGE.to_owned(), ci_only: true }
}

fn gates_merges(ruleset: &BranchRuleset, check: &RequiredCheck) -> bool {
    ruleset.required_checks.contains(check) && ruleset.bypassers.contains(&Bypasser::RepositoryAdmin)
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
