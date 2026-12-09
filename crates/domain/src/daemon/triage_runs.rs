//! Failed Egregore workflow runs and the tracked issue or pull request each one ran for.

use crate::daemon::QueuedIssue;
use crate::labels::EgregoreLabel;
use crate::ports::{CommitStatus, FailedTriageRun, LabelChangeKind, OpenPullRequest, StatusVerdict, TriageJob};

/// Labels that settle issue triage, whether issue triage or the maintainer applied them.
const ISSUE_VERDICTS: [EgregoreLabel; 2] = [EgregoreLabel::Implementation, EgregoreLabel::UnderSpecified];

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

/// Returns whether `issue` received a triage verdict label after `run` was created.
///
/// A label event does not say which run applied it, so a verdict the failed run applied itself counts too.
#[must_use]
pub fn issue_verdict_after_run(issue: &QueuedIssue, run: &FailedTriageRun) -> bool {
    issue.label_actors.iter().any(|seen| {
        seen.change == LabelChangeKind::Added
            && seen.at_epoch_secs > run.created_at_epoch_secs
            && ISSUE_VERDICTS.iter().any(|verdict| verdict.name() == seen.label)
    })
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
    runs.iter().filter(|run| run.job() == TriageJob::Review && run.head_sha == pr.head_sha)
}

#[cfg(test)]
mod tests {
    use super::{
        RunSubject, failed_review_runs, issue_verdict_after_run, run_subject, status_supersedes_run,
        verdict_on_run_head,
    };
    use crate::daemon::{QueuedIssue, Stage};
    use crate::labels::Priority;
    use crate::ports::{
        CommitStatus, FailedTriageRun, HeadCi, IssueId, LabelActor, LabelChangeKind, Mergeability, OpenPullRequest,
        RepoId, StatusVerdict,
    };

    const RUN_CREATED: u64 = 1_000;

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
            created_at_epoch_secs: RUN_CREATED,
        }
    }

    fn labelled(label: &str, change: LabelChangeKind, at_epoch_secs: u64) -> QueuedIssue {
        let actor =
            LabelActor { label: label.to_owned(), change, actor: "github-actions[bot]".to_owned(), at_epoch_secs };
        QueuedIssue { label_actors: vec![actor], ..issue(4, "Fix the parser") }
    }

    fn review_status(target_url: &str, created_at_epoch_secs: u64) -> CommitStatus {
        CommitStatus {
            verdict: StatusVerdict { state: "success".to_owned(), description: String::new(), creator: None },
            target_url: target_url.to_owned(),
            created_at_epoch_secs,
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
    fn a_verdict_label_added_after_the_run_supersedes_it() {
        let failed = run("issues", "sha-main", Vec::new());

        assert!(issue_verdict_after_run(
            &labelled("egregore:under-specified", LabelChangeKind::Added, RUN_CREATED + 1),
            &failed
        ));
        assert!(issue_verdict_after_run(
            &labelled("egregore:implementation", LabelChangeKind::Added, RUN_CREATED + 1),
            &failed
        ));
    }

    #[test]
    fn an_earlier_verdict_a_non_verdict_label_or_a_removal_leaves_the_run_standing() {
        let failed = run("issues", "sha-main", Vec::new());

        assert!(!issue_verdict_after_run(
            &labelled("egregore:under-specified", LabelChangeKind::Added, RUN_CREATED),
            &failed
        ));
        assert!(!issue_verdict_after_run(
            &labelled("egregore:triage", LabelChangeKind::Added, RUN_CREATED + 1),
            &failed
        ));
        assert!(!issue_verdict_after_run(
            &labelled("egregore:under-specified", LabelChangeKind::Removed, RUN_CREATED + 1),
            &failed
        ));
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
