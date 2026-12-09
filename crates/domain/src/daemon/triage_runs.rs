//! Failed Egregore workflow runs and the tracked issue or pull request each one ran for.

use crate::daemon::QueuedIssue;
use crate::ports::{FailedTriageRun, OpenPullRequest, StatusVerdict, TriageJob};

/// Tracked issue or pull request a failed triage run ran for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunSubject<'a> {
    PullRequest(&'a OpenPullRequest),
    Issue(&'a QueuedIssue),
}

/// Returns the tracked issue or pull request `run` ran for, or `None` when it matches none of them.
///
/// GitHub links a pull request only to `pull_request_review` runs. It gives `workflow_run` and `pull_request_target`
/// runs the pull request's head, and `issues` runs nothing but the issue's title.
#[must_use]
pub fn run_subject<'a>(
    run: &FailedTriageRun,
    open_prs: &'a [OpenPullRequest],
    issues: &'a [QueuedIssue],
) -> Option<RunSubject<'a>> {
    match run.job() {
        TriageJob::Issue => issues.iter().find(|issue| issue.title == run.display_title).map(RunSubject::Issue),
        TriageJob::Review => {
            let linked = run.pull_requests.first().and_then(|number| open_prs.iter().find(|pr| pr.number == *number));
            linked.or_else(|| open_prs.iter().find(|pr| pr.head_sha == run.head_sha)).map(RunSubject::PullRequest)
        }
    }
}

/// Returns the `Review triage` status on the head `run` judged when that head is still its pull request's head.
///
/// The run may have posted the status before it failed. The forge does not say which run posted it, so an earlier run
/// on the same head counts too.
#[must_use]
pub fn verdict_on_run_head<'a>(run: &FailedTriageRun, subject: RunSubject<'a>) -> Option<&'a StatusVerdict> {
    match subject {
        RunSubject::PullRequest(pr) if pr.head_sha == run.head_sha => pr.review_triage.as_ref(),
        RunSubject::PullRequest(_) | RunSubject::Issue(_) => None,
    }
}

/// Returns the failed review triage runs on `pr`'s current head.
pub fn failed_review_runs<'a>(
    pr: &'a OpenPullRequest,
    runs: &'a [FailedTriageRun],
) -> impl Iterator<Item = &'a FailedTriageRun> {
    runs.iter().filter(|run| run.job() == TriageJob::Review && run.head_sha == pr.head_sha)
}

#[cfg(test)]
mod tests {
    use super::{RunSubject, failed_review_runs, run_subject, verdict_on_run_head};
    use crate::daemon::{QueuedIssue, Stage};
    use crate::labels::Priority;
    use crate::ports::{FailedTriageRun, HeadCi, IssueId, Mergeability, OpenPullRequest, RepoId, StatusVerdict};

    fn pr(number: u64, head_sha: &str) -> OpenPullRequest {
        OpenPullRequest {
            number,
            title: String::new(),
            head_sha: head_sha.to_owned(),
            head_ref: format!("egregore/issue-{number}"),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: HeadCi::Passed,
            review_triage: Some(StatusVerdict {
                state: "success".to_owned(),
                description: "May merge on its own".to_owned(),
                creator: None,
            }),
            body: String::new(),
            label_actors: Vec::new(),
            mergeable: Mergeability::Clean,
            unresolved_threads: false,
        }
    }

    fn issue(number: u64, title: &str) -> QueuedIssue {
        QueuedIssue {
            repo: RepoId::parse("acme/app").expect("repo"),
            issue_id: IssueId::GitHub(number),
            stage: Stage::Triage,
            title: title.to_owned(),
            priority: Priority::P2,
            issue_type: None,
            labels: Vec::new(),
            created_at: String::new(),
            branch_hint: None,
            open_blockers: Vec::new(),
            stage_actor: None,
            previous_stage: None,
            label_actors: Vec::new(),
        }
    }

    fn run(event: &str, head_sha: &str, pull_requests: Vec<u64>) -> FailedTriageRun {
        FailedTriageRun {
            id: 1,
            url: String::new(),
            head_sha: head_sha.to_owned(),
            event: event.to_owned(),
            display_title: "Fix the parser".to_owned(),
            pull_requests,
        }
    }

    fn pull_request_number(subject: Option<RunSubject<'_>>) -> Option<u64> {
        match subject {
            Some(RunSubject::PullRequest(pr)) => Some(pr.number),
            Some(RunSubject::Issue(_)) | None => None,
        }
    }

    #[test]
    fn a_linked_pull_request_wins_over_a_pull_request_on_the_same_head() {
        let open = [pr(7, "sha-a"), pr(8, "sha-b")];

        let subject = run_subject(&run("pull_request_review", "sha-a", vec![8]), &open, &[]);

        assert_eq!(pull_request_number(subject), Some(8));
    }

    #[test]
    fn a_run_without_a_link_belongs_to_the_pull_request_on_its_head() {
        let open = [pr(7, "sha-a"), pr(8, "sha-b")];

        assert_eq!(pull_request_number(run_subject(&run("workflow_run", "sha-b", Vec::new()), &open, &[])), Some(8));
        assert_eq!(pull_request_number(run_subject(&run("workflow_run", "sha-c", vec![9]), &open, &[])), None);
    }

    #[test]
    fn an_issue_triage_run_belongs_to_the_issue_with_its_title_and_never_to_a_pull_request() {
        let open = [pr(7, "sha-main")];
        let issues = [issue(3, "Other work"), issue(4, "Fix the parser")];

        let subject = run_subject(&run("issues", "sha-main", Vec::new()), &open, &issues);

        assert!(matches!(subject, Some(RunSubject::Issue(found)) if found.issue_id == IssueId::GitHub(4)));
        assert_eq!(run_subject(&run("issues", "sha-main", Vec::new()), &open, &issues[..1]), None);
    }

    #[test]
    fn a_verdict_counts_only_while_the_run_head_is_still_the_pull_request_head() {
        let moved = pr(7, "sha-new");
        let current = pr(8, "sha-old");
        let failed = run("pull_request_review", "sha-old", Vec::new());

        assert_eq!(verdict_on_run_head(&failed, RunSubject::PullRequest(&moved)), None);
        assert_eq!(verdict_on_run_head(&failed, RunSubject::PullRequest(&current)), current.review_triage.as_ref());
        assert_eq!(verdict_on_run_head(&failed, RunSubject::Issue(&issue(4, "Fix the parser"))), None);
    }

    #[test]
    fn status_lists_only_review_triage_runs_on_the_current_head() {
        let runs = [
            run("workflow_run", "sha-a", Vec::new()),
            run("issues", "sha-a", Vec::new()),
            run("workflow_run", "sha-b", Vec::new()),
        ];

        let open = pr(7, "sha-a");

        let listed: Vec<&FailedTriageRun> = failed_review_runs(&open, &runs).collect();

        assert_eq!(listed, vec![&runs[0]]);
    }
}
