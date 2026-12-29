//! Failed Egregore workflow runs and the tracked pull request each one ran for.

use crate::ports::{CommitStatus, FailedTriageRun, OpenPullRequest, StatusVerdict};

/// Returns the tracked pull request `run` ran for, or `None` when it matches none of them.
///
/// GitHub links a pull request only to `pull_request_review` runs. It gives `workflow_run` and `pull_request_target`
/// runs the pull request's head. A run of the issue triage that older workflows carried matches no pull request.
#[must_use]
pub fn run_pull_request<'a>(run: &FailedTriageRun, open_prs: &'a [OpenPullRequest]) -> Option<&'a OpenPullRequest> {
    if !run.is_review_run() {
        return None;
    }
    let linked = run.pull_requests.first().and_then(|number| open_prs.iter().find(|pr| pr.number == *number));
    linked.or_else(|| open_prs.iter().find(|pr| pr.head_sha == run.head_sha))
}

/// Returns the `Review triage` status on the head `run` judged when that head is still `pr`'s head.
///
/// The run may have posted the status before it failed. The forge does not say which run posted it, so an earlier run
/// on the same head counts too.
#[must_use]
pub fn verdict_on_run_head<'a>(run: &FailedTriageRun, pr: &'a OpenPullRequest) -> Option<&'a StatusVerdict> {
    if pr.head_sha == run.head_sha { pr.review_triage.as_ref() } else { None }
}

/// Returns whether another run posted `status` after `run` was created. A status links to the run that posted it.
#[must_use]
pub fn status_supersedes_run(status: &CommitStatus, run: &FailedTriageRun) -> bool {
    status.created_at_epoch_secs > run.created_at_epoch_secs && status.target_url != run.url
}

/// Returns the failed review triage runs on `pr`'s current head.
pub fn failed_review_runs<'a>(
    pr: &'a OpenPullRequest,
    runs: &'a [FailedTriageRun],
) -> impl Iterator<Item = &'a FailedTriageRun> {
    runs.iter().filter(|run| run.is_review_run() && run.head_sha == pr.head_sha)
}

#[cfg(test)]
mod tests {
    use super::{failed_review_runs, run_pull_request, status_supersedes_run, verdict_on_run_head};
    use crate::ports::StatusSource;
    use crate::ports::{CommitStatus, FailedTriageRun, HeadCi, Mergeability, OpenPullRequest, StatusVerdict};

    const RUN_CREATED: u64 = 1_000;

    fn pr(number: u64, head_sha: &str) -> OpenPullRequest {
        OpenPullRequest {
            lints: None,
            number,
            approval: crate::ports::Approval::None,
            title: String::new(),
            head_sha: head_sha.to_owned(),
            head_ref: format!("egregore/issue-{number}"),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: HeadCi::Passed,
            review_triage: Some(StatusVerdict {
                state: "success".to_owned(),
                description: "May merge on its own".to_owned(),
                source: StatusSource::Forge(None),
            }),
            body: String::new(),
            label_actors: Vec::new(),
            mergeable: Mergeability::Clean,
            unresolved_threads: false,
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
            created_at_epoch_secs: RUN_CREATED,
        }
    }

    fn review_status(target_url: &str, created_at_epoch_secs: u64) -> CommitStatus {
        CommitStatus {
            verdict: StatusVerdict {
                state: "success".to_owned(),
                description: String::new(),
                source: StatusSource::Forge(None),
            },
            target_url: target_url.to_owned(),
            created_at_epoch_secs,
        }
    }

    #[test]
    fn a_linked_pull_request_wins_over_a_pull_request_on_the_same_head() {
        let open = [pr(7, "sha-a"), pr(8, "sha-b")];

        let found = run_pull_request(&run("pull_request_review", "sha-a", vec![8]), &open);

        assert_eq!(found.map(|pr| pr.number), Some(8));
    }

    #[test]
    fn a_run_without_a_link_belongs_to_the_pull_request_on_its_head() {
        let open = [pr(7, "sha-a"), pr(8, "sha-b")];

        assert_eq!(run_pull_request(&run("workflow_run", "sha-b", Vec::new()), &open).map(|pr| pr.number), Some(8));
        assert_eq!(run_pull_request(&run("workflow_run", "sha-c", vec![9]), &open).map(|pr| pr.number), None);
    }

    #[test]
    fn an_issue_triage_run_from_an_older_workflow_matches_no_pull_request() {
        let open = [pr(7, "sha-main")];

        assert_eq!(run_pull_request(&run("issues", "sha-main", Vec::new()), &open), None);
    }

    #[test]
    fn a_verdict_counts_only_while_the_run_head_is_still_the_pull_request_head() {
        let moved = pr(7, "sha-new");
        let current = pr(8, "sha-old");
        let failed = run("pull_request_review", "sha-old", Vec::new());

        assert_eq!(verdict_on_run_head(&failed, &moved), None);
        assert_eq!(verdict_on_run_head(&failed, &current), current.review_triage.as_ref());
    }

    #[test]
    fn only_a_later_status_from_another_run_supersedes_a_review_run() {
        let failed =
            FailedTriageRun { url: "https://ci.example/runs/1".to_owned(), ..run("workflow_run", "sha-a", Vec::new()) };

        assert!(status_supersedes_run(&review_status("https://ci.example/runs/2", RUN_CREATED + 1), &failed));
        assert!(!status_supersedes_run(&review_status("https://ci.example/runs/2", RUN_CREATED), &failed));
        assert!(!status_supersedes_run(&review_status("https://ci.example/runs/1", RUN_CREATED + 1), &failed));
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
