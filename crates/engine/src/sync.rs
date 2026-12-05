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

/// Renders thin caller workflow files targeting `xarillian/egregore` at `egregore_ref`.
#[must_use]
pub fn render_workflow_stubs(egregore_ref: &str) -> Vec<(&'static str, String)> {
    let issue_triage = format!(
        "name: Egregore issue triage\n\
\n\
on:\n\
  issues:\n\
    types: [labeled]\n\
\n\
permissions: {{}}\n\
\n\
jobs:\n\
  triage:\n\
    if: github.event.label.name == 'egregore:triage'\n\
    uses: xarillian/egregore/.github/workflows/issue-triage.yml@{egregore_ref}\n\
    permissions:\n\
      contents: read\n\
      issues: write\n\
    with:\n\
      issue_number: ${{{{ github.event.issue.number }}}}\n\
      egregore_ref: {egregore_ref}\n\
    secrets:\n\
      TYPESAFE_API_KEY: ${{{{ secrets.TYPESAFE_API_KEY }}}}\n"
    );

    let review_triage = format!(
        "name: Review triage\n\
\n\
on:\n\
  workflow_run:\n\
    workflows: [CI, Approval]\n\
    types: [completed]\n\
  pull_request_target:\n\
    types: [labeled]\n\
  workflow_dispatch:\n\
    inputs:\n\
      number:\n\
        description: Pull request number\n\
        required: true\n\
        type: number\n\
\n\
permissions: {{}}\n\
\n\
jobs:\n\
  triage:\n\
    if: >-\n\
      (github.event_name == 'workflow_run' && github.event.workflow_run.event == 'pull_request')\n\
      || (github.event_name == 'workflow_run' && github.event.workflow_run.event == 'pull_request_review' && github.event.workflow_run.conclusion == 'success')\n\
      || (github.event_name == 'pull_request_target' && contains(fromJSON('[\"egregore:review\", \"egregore:bypass\"]'), github.event.label.name) && github.event.sender.login == github.repository_owner && github.event.pull_request.base.ref == github.event.repository.default_branch)\n\
      || (github.event_name == 'workflow_dispatch' && github.event.sender.login == github.repository_owner && github.ref == format('refs/heads/{{0}}', github.event.repository.default_branch))\n\
    concurrency:\n\
      group: review-triage-${{{{ github.event.workflow_run.head_sha || github.event.pull_request.head.sha || inputs.number }}}}\n\
      cancel-in-progress: true\n\
    uses: xarillian/egregore/.github/workflows/review-triage.yml@{egregore_ref}\n\
    permissions:\n\
      actions: read\n\
      contents: read\n\
      pull-requests: write\n\
      checks: write\n\
    with:\n\
      pr_number: ${{{{ github.event.pull_request.number || inputs.number || '' }}}}\n\
      head_sha: ${{{{ github.event.workflow_run.head_sha || '' }}}}\n\
      event_name: ${{{{ github.event_name }}}}\n\
      run_url: ${{{{ github.server_url }}}}/${{{{ github.repository }}}}/actions/runs/${{{{ github.run_id }}}}\n\
      egregore_ref: {egregore_ref}\n\
    secrets:\n\
      TYPESAFE_API_KEY: ${{{{ secrets.TYPESAFE_API_KEY }}}}\n"
    );

    let approval = format!(
        "name: Approval\n\
\n\
on:\n\
  pull_request_review:\n\
    types: [submitted]\n\
\n\
permissions: {{}}\n\
\n\
jobs:\n\
  approved:\n\
    if: github.event.review.state == 'approved' && github.event.review.user.login == github.repository_owner\n\
    uses: xarillian/egregore/.github/workflows/approval.yml@{egregore_ref}\n\
    with:\n\
      commit_id: ${{{{ github.event.review.commit_id }}}}\n"
    );

    vec![
        ("egregore-issue-triage.yml", issue_triage),
        ("egregore-review-triage.yml", review_triage),
        ("egregore-approval.yml", approval),
    ]
}

/// Writes the thin workflow stubs into `<repo_path>/.github/workflows/`.
///
/// # Errors
///
/// Returns [`egregore_domain::error::Error::Io`] if directories or files cannot be written.
pub fn write_workflow_stubs(repo_path: &Path, egregore_ref: &str) -> Result<Vec<PathBuf>> {
    let workflows_dir = repo_path.join(".github").join("workflows");
    fs::create_dir_all(&workflows_dir)?;

    let mut written = Vec::new();
    for (filename, content) in render_workflow_stubs(egregore_ref) {
        let dest = workflows_dir.join(filename);
        fs::write(&dest, content)?;
        written.push(dest);
    }
    Ok(written)
}
