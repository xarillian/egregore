use std::path::Path;

use super::{FINGERPRINT_LABEL, LedgerSnapshot, Observed, WorldSnapshot};
use crate::daemon::comment_handover::branch_issue;
use crate::daemon::implementing_agent::innermost_checkout;
use crate::fingerprint::{Fingerprint, with_marker};
use crate::ports::{Checkout, IssueId};

/// Returns the fingerprint the fixtures give the work on `branch`.
pub(crate) fn branch_fingerprint(branch: &str) -> Fingerprint {
    let name: String =
        branch.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    Fingerprint::parse(&format!("{name}-aaaaaa")).unwrap_or_else(|| panic!("no fingerprint for `{branch}`"))
}

/// Makes the work in every managed worktree, under `.agents/worktrees/`, the factory's: the worktree, the agents
/// in it, the open pull requests on its branch and the ledger all carry the branch's fingerprint. The main checkout
/// stays unfingerprinted, as a hand-made checkout is.
pub(crate) fn fingerprint_factory_work(snapshot: &mut WorldSnapshot, ledger: &mut LedgerSnapshot) {
    let mut managed: Vec<Checkout> = Vec::new();
    for project in &mut snapshot.projects {
        let issues = project.issues.as_ref().cloned().unwrap_or_default();
        let tracker = project.tracker;
        let Observed::Fresh(checkouts) = &mut project.checkouts else {
            continue;
        };
        for (index, checkout) in checkouts.iter_mut().filter(|c| is_managed(&c.path)).enumerate() {
            let fingerprint = branch_fingerprint(&checkout.branch);
            checkout.fingerprint = Some(fingerprint.clone());
            let issue = branch_issue(&checkout.branch, &issues, tracker)
                .unwrap_or_else(|| IssueId::Linear(format!("WORK-{index}")));
            ledger.fingerprints.insert((project.repo.clone(), issue), fingerprint.clone());
            if let Observed::Fresh(open_prs) = &mut project.open_prs {
                for pr in open_prs.iter_mut().filter(|pr| pr.head_ref == checkout.branch) {
                    pr.body = with_marker(&pr.body, &fingerprint);
                }
            }
            managed.push(checkout.clone());
        }
    }
    let managed: Vec<&Checkout> = managed.iter().collect();
    for terminal in &mut snapshot.terminals {
        if let Some(fingerprint) = innermost_checkout(&terminal.cwd, &managed).and_then(|c| c.fingerprint.as_ref()) {
            terminal.labels.insert(FINGERPRINT_LABEL.to_owned(), fingerprint.to_string());
        }
    }
}

fn is_managed(path: &Path) -> bool {
    path.to_string_lossy().contains("/.agents/worktrees/")
}
