//! Label synchronization and centralized reusable workflow stub generation.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_factory_rules::config::{ForgeKind, TrackerKind};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::labels::{LabelNames, canonical_labels};
use egregore_factory_rules::ports::CodeForge;

/// Outcome of synchronizing labels for a repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub created_labels: Vec<String>,
    pub updated_labels: Vec<String>,
    pub unchanged_labels: Vec<String>,
}

/// Creates or updates the canonical `egregore:*`, duplicate, and priority labels that a project tracked on `tracker`
/// uses on `forge`.
///
/// # Errors
///
/// Returns [`egregore_factory_rules::error::Error::Forge`] or [`egregore_factory_rules::error::Error::Http`] on API failure.
pub fn sync_labels(forge: &dyn CodeForge, tracker: TrackerKind, names: &LabelNames) -> Result<SyncReport> {
    let existing = forge.list_labels()?;
    let by_name: BTreeMap<String, _> =
        existing.into_iter().map(|label| (label.name.to_ascii_lowercase(), label)).collect();

    let mut report = SyncReport::default();
    for spec in canonical_labels(tracker, names) {
        match by_name.get(&spec.name.to_ascii_lowercase()) {
            None => {
                let name = spec.name.clone();
                forge.create_label(spec)?;
                report.created_labels.push(name);
            }
            Some(remote) => {
                let same_name = remote.name == spec.name;
                let same_color = remote.color.eq_ignore_ascii_case(spec.color);
                let same_desc = remote.description.as_deref().unwrap_or("") == spec.description;
                if same_name && same_color && same_desc {
                    report.unchanged_labels.push(spec.name.to_owned());
                } else {
                    let name = spec.name.clone();
                    forge.update_label(spec)?;
                    report.updated_labels.push(name);
                }
            }
        }
    }
    Ok(report)
}

/// Renders the caller workflow each forge runs review triage from.
///
/// GitHub reads `.github/workflows`, Forgejo reads `.forgejo/workflows`, and GitLab runs its own pipeline, which Egregore
/// does not generate.
#[must_use]
fn render_workflow_stubs(
    forge: ForgeKind,
    egregore_ref: &str,
    triage_environment: &str,
) -> Vec<(&'static str, String)> {
    let render = |template: &str| {
        template.replace("__EGREGORE_REF__", egregore_ref).replace("__TRIAGE_ENVIRONMENT__", triage_environment)
    };
    match forge {
        ForgeKind::GitHub => vec![(".github/workflows/egregore.yml", render(GITHUB_CALLER))],
        ForgeKind::Forgejo => vec![(".forgejo/workflows/egregore.yml", render(FORGEJO_CALLER))],
        ForgeKind::GitLab => Vec::new(),
    }
}

/// Calls the reusable review triage workflow on a dispatcher's request, the only trigger Forgejo offers for it.
const FORGEJO_CALLER: &str = r#"name: Egregore

on:
  workflow_dispatch:
    inputs:
      pr_number:
        description: Pull request number
        required: true
        type: string
      head_sha:
        description: Head commit SHA
        required: false
        type: string
        default: ""
      event_name:
        description: What started the run
        required: true
        type: string
      run_url:
        description: Caller run URL
        required: true
        type: string

jobs:
  review-triage:
    uses: xarillian/egregore/.forgejo/workflows/review-triage.yml@__EGREGORE_REF__
    with:
      pr_number: ${{ inputs.pr_number }}
      head_sha: ${{ inputs.head_sha }}
      event_name: ${{ inputs.event_name }}
      run_url: ${{ inputs.run_url }}
      egregore_ref: __EGREGORE_REF__
      environment: "__TRIAGE_ENVIRONMENT__"
    secrets:
      TYPESAFE_API_KEY: ${{ secrets.TYPESAFE_API_KEY }}
"#;

/// Calls the reusable review triage workflow from GitHub's own events.
const GITHUB_CALLER: &str = r#"name: Egregore

on:
  workflow_run:
    workflows: [CI]
    types: [completed]
  pull_request_target:
    types: [labeled]
  pull_request_review:
    types: [submitted]
  workflow_dispatch:
    inputs:
      number:
        description: Pull request number
        required: true
        type: number

permissions: {}

jobs:
  review-triage:
    if: >-
      (github.event_name == 'workflow_run' && github.event.workflow_run.event == 'pull_request')
      || (github.event_name == 'pull_request_review' && github.event.review.state == 'approved' && github.event.review.user.login == github.repository_owner)
      || (github.event_name == 'pull_request_target' && github.event.label.name == 'egregore:review' && github.event.sender.login == github.repository_owner && github.event.pull_request.base.ref == github.event.repository.default_branch)
      || (github.event_name == 'workflow_dispatch' && github.event.sender.login == github.repository_owner && github.ref == format('refs/heads/{0}', github.event.repository.default_branch))
    concurrency:
      group: review-triage-${{ github.event.workflow_run.head_sha || github.event.pull_request.head.sha || inputs.number }}
      cancel-in-progress: true
    uses: xarillian/egregore/.github/workflows/review-triage.yml@__EGREGORE_REF__
    permissions:
      actions: read
      contents: read
      pull-requests: write
      statuses: write
    with:
      pr_number: ${{ format('{0}', github.event.pull_request.number || inputs.number || '') }}
      head_sha: ${{ github.event.workflow_run.head_sha || '' }}
      event_name: ${{ github.event_name }}
      run_url: ${{ github.server_url }}/${{ github.repository }}/actions/runs/${{ github.run_id }}
      egregore_ref: __EGREGORE_REF__
      environment: "__TRIAGE_ENVIRONMENT__"
    secrets:
      TYPESAFE_API_KEY: ${{ secrets.TYPESAFE_API_KEY }}
"#;

/// Writes the thin workflow stubs into `<repo_path>/.github/workflows/`.
///
/// # Errors
///
/// Returns [`egregore_factory_rules::error::Error::Io`] if directories or files cannot be written.
pub fn write_workflow_stubs(
    repo_path: &Path,
    forge: ForgeKind,
    egregore_ref: &str,
    triage_environment: &str,
) -> Result<Vec<PathBuf>> {
    let mut written = Vec::new();
    for (relative, content) in render_workflow_stubs(forge, egregore_ref, triage_environment) {
        let dest = repo_path.join(relative);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dest, content)?;
        written.push(dest);
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{ForgeKind, render_workflow_stubs};

    #[test]
    fn the_forgejo_triage_workflow_matches_its_github_copy() {
        // Setup
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let github = fs::read_to_string(root.join(".github/workflows/review-triage.yml")).expect("github workflow");
        let forgejo = fs::read_to_string(root.join(".forgejo/workflows/review-triage.yml")).expect("forgejo workflow");

        // Execute
        let differ = github != forgejo;

        // Assert
        assert!(!differ, "the two copies of review-triage.yml must stay identical");
    }

    #[test]
    fn every_target_checkout_in_review_triage_pins_the_default_branch() {
        // Setup
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let workflow = fs::read_to_string(root.join(".github/workflows/review-triage.yml")).expect("github workflow");
        let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(&workflow).expect("valid yaml");
        let jobs = parsed["jobs"].as_mapping().expect("jobs mapping");

        // Execute
        let mut target_checkouts = Vec::new();
        for (job_name, job) in jobs {
            let Some(steps) = job["steps"].as_sequence() else { continue };
            for step in steps {
                if step["with"]["path"].as_str() == Some("target") {
                    let ref_val = step["with"]["ref"].as_str().map(str::to_owned);
                    target_checkouts.push((job_name.as_str().unwrap_or_default().to_owned(), ref_val));
                }
            }
        }

        // Assert
        assert_eq!(target_checkouts.len(), 2, "{target_checkouts:?}");
        for (job, ref_val) in target_checkouts {
            assert_eq!(
                ref_val.as_deref(),
                Some("${{ github.event.repository.default_branch }}"),
                "job `{job}` must check out target at default_branch"
            );
        }
    }

    #[test]
    fn a_forgejo_caller_asks_for_triage_only_through_dispatch() {
        // Setup
        let files = render_workflow_stubs(ForgeKind::Forgejo, "v1", "Triage");

        // Execute
        let (path, content) = files.first().expect("a caller");

        // Assert
        assert_eq!(*path, ".forgejo/workflows/egregore.yml");
        assert!(content.contains("workflow_dispatch"));
        assert!(content.contains("xarillian/egregore/.forgejo/workflows/review-triage.yml@v1"));
        assert!(!content.contains("workflow_run"));
        assert!(!content.contains("pull_request_review"));
    }
}
