//! Label synchronization and centralized reusable workflow stub generation.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_domain::error::Result;
use egregore_domain::labels::canonical_labels;
use egregore_domain::ports::CodeForge;

/// Outcome of synchronizing labels and workflow stubs for a repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub created_labels: Vec<String>,
    pub updated_labels: Vec<String>,
    pub unchanged_labels: Vec<String>,
    pub workflows_written: Vec<PathBuf>,
}

/// Creates or updates all canonical `egregore:*` and `p0`-`p3` labels on `forge`.
///
/// # Errors
///
/// Returns [`egregore_domain::error::Error::Forge`] or [`egregore_domain::error::Error::Http`] on API failure.
pub fn sync_labels(forge: &dyn CodeForge) -> Result<SyncReport> {
    let existing = forge.list_labels()?;
    let by_name: BTreeMap<String, _> =
        existing.into_iter().map(|label| (label.name.to_ascii_lowercase(), label)).collect();

    let mut report = SyncReport::default();
    for spec in canonical_labels() {
        match by_name.get(&spec.name.to_ascii_lowercase()) {
            None => {
                forge.create_label(spec)?;
                report.created_labels.push(spec.name.to_owned());
            }
            Some(remote) => {
                let same_name = remote.name == spec.name;
                let same_color = remote.color.eq_ignore_ascii_case(spec.color);
                let same_desc = remote.description.as_deref().unwrap_or("") == spec.description;
                if same_name && same_color && same_desc {
                    report.unchanged_labels.push(spec.name.to_owned());
                } else {
                    forge.update_label(spec)?;
                    report.updated_labels.push(spec.name.to_owned());
                }
            }
        }
    }
    Ok(report)
}

/// Renders the single thin caller workflow file (`.github/workflows/egregore.yml`)
/// targeting `xarillian/egregore` at `egregore_ref`, with triage jobs reading secrets from `triage_environment`.
#[must_use]
pub fn render_workflow_stubs(egregore_ref: &str, triage_environment: &str) -> Vec<(&'static str, String)> {
    const TEMPLATE: &str = r#"name: Egregore

on:
  issues:
    types: [labeled]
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
  issue-triage:
    if: >-
      github.event_name == 'issues'
      && (contains(fromJSON('["egregore:triage", "egregore:bypass"]'), github.event.label.name)
      || (github.event.label.name == 'egregore:implementation' && github.event.sender.login != github.repository_owner))
    uses: xarillian/egregore/.github/workflows/issue-triage.yml@__EGREGORE_REF__
    permissions:
      contents: read
      issues: write
    with:
      issue_number: ${{ github.event.issue.number || 0 }}
      label: ${{ github.event.label.name }}
      sender: ${{ github.event.sender.login }}
      egregore_ref: __EGREGORE_REF__
      environment: "__TRIAGE_ENVIRONMENT__"
    secrets:
      TYPESAFE_API_KEY: ${{ secrets.TYPESAFE_API_KEY }}

  review-triage:
    if: >-
      (github.event_name == 'workflow_run' && github.event.workflow_run.event == 'pull_request')
      || (github.event_name == 'pull_request_review' && github.event.review.state == 'approved' && github.event.review.user.login == github.repository_owner)
      || (github.event_name == 'pull_request_target' && contains(fromJSON('["egregore:review", "egregore:bypass"]'), github.event.label.name) && github.event.sender.login == github.repository_owner && github.event.pull_request.base.ref == github.event.repository.default_branch)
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

    let stub = TEMPLATE.replace("__EGREGORE_REF__", egregore_ref).replace("__TRIAGE_ENVIRONMENT__", triage_environment);
    vec![("egregore.yml", stub)]
}

/// Writes the thin workflow stubs into `<repo_path>/.github/workflows/`.
///
/// # Errors
///
/// Returns [`egregore_domain::error::Error::Io`] if directories or files cannot be written.
pub fn write_workflow_stubs(repo_path: &Path, egregore_ref: &str, triage_environment: &str) -> Result<Vec<PathBuf>> {
    let workflows_dir = repo_path.join(".github").join("workflows");
    fs::create_dir_all(&workflows_dir)?;

    let mut written = Vec::new();
    for (filename, content) in render_workflow_stubs(egregore_ref, triage_environment) {
        let dest = workflows_dir.join(filename);
        fs::write(&dest, content)?;
        written.push(dest);
    }
    Ok(written)
}
