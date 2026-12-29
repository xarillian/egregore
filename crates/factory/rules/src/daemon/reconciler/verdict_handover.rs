//! Tells the implementing agent when review triage changes its verdict on the agent's pull request, so an agent
//! waiting on a hold learns of a maintainer approval without the maintainer relaying it.

use crate::daemon::effect::{Intent, MessagePurpose};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::slots::Slots;
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::ports::{CommitStatus, OpenPullRequest, RepoId};
use crate::template::fill;

use super::Reconciler;

/// Hands each changed `Review triage` verdict on an open pull request to the agent carrying its fingerprint.
#[derive(Debug, Clone, Copy, Default)]
pub struct VerdictHandover;

impl Reconciler for VerdictHandover {
    fn name(&self) -> &'static str {
        "verdict handover"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            let Some(open_prs) = project.open_prs.as_ref() else {
                continue;
            };
            for pr in open_prs {
                let Some(status) = unheard_verdict(world, project, pr) else {
                    continue;
                };
                if let ImplementingAgent::Ready(terminal) = world.pr_agent(&project.repo, pr) {
                    let notice = VerdictNotice::new(&project.repo, pr, status.clone());
                    intents.push(slots.deliver(world, terminal, MessagePurpose::Verdict(Box::new(notice))));
                }
            }
        }
        intents
    }
}

/// Returns the verdict on `pr` that its agent has yet to hear, as [`is_news`] judges it.
pub(crate) fn unheard_verdict<'a>(
    world: &WorldView<'_>,
    project: &'a ProjectWorld,
    pr: &OpenPullRequest,
) -> Option<&'a CommitStatus> {
    let status = project.triage_statuses.as_ref()?.get(&pr.number)?;
    is_news(world, project, pr, status).then_some(status)
}

/// Returns whether `status` on `pr` is a trusted verdict its agent has not heard and can act on. A hold on a head that
/// came from updating an approved branch waits for the maintainer's fresh approval, not for the agent.
fn is_news(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest, status: &CommitStatus) -> bool {
    let verdict = &status.verdict;
    verdict.is_trusted_triage_status(project.forge, &project.maintainer)
        && world.handed_over_verdict(&project.repo, pr) != Some(verdict)
        && (verdict.passed() || !world.awaits_reapproval(&project.repo, pr))
}

/// A `Review triage` status on a pull request's head that the agent carrying the pull request's fingerprint has yet to
/// hear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerdictNotice {
    pub repo: RepoId,
    pub pr_number: u64,
    pub head_sha: String,
    pub status: CommitStatus,
}

impl VerdictNotice {
    fn new(repo: &RepoId, pr: &OpenPullRequest, status: CommitStatus) -> Self {
        Self { repo: repo.clone(), pr_number: pr.number, head_sha: pr.head_sha.clone(), status }
    }
}

const VERDICT_MESSAGE: &str = include_str!("../prompts/verdict_message.md").trim_ascii_end();
const VERDICT_TRIAGE_RUN: &str = include_str!("../prompts/verdict_triage_run.md").trim_ascii_end();

/// Formats the single-line message telling the agent the verdict, with a link to the triage run when it has one.
#[must_use]
pub fn format_verdict_message(notice: &VerdictNotice) -> String {
    let CommitStatus { verdict, target_url, .. } = &notice.status;
    let triage_run = if target_url.is_empty() {
        String::new()
    } else {
        format!(" {}", fill(VERDICT_TRIAGE_RUN, &[("target_url", target_url)]))
    };
    fill(
        VERDICT_MESSAGE,
        &[
            ("repo", &notice.repo.to_string()),
            ("pr_number", &notice.pr_number.to_string()),
            ("head_sha", &notice.head_sha),
            ("state", &verdict.state),
            ("triage_run", &triage_run),
            ("description", &verdict.description),
        ],
    )
}

#[cfg(test)]
mod tests {
    use crate::config::ReviewRuns;
    use crate::daemon::world::LintRequirement;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{VerdictHandover, VerdictNotice, format_verdict_message};
    use crate::config::{AutoMergeMode, CiConfig, ForgeKind, TrackerKind, TriageOnFail};
    use crate::daemon::DaemonConfig;
    use crate::daemon::effect::{Intent, MessagePurpose};
    use crate::daemon::reconciler::Reconciler;
    use crate::daemon::slots::{HoldReason, SlotUse};
    use crate::daemon::world::testing::fingerprint_factory_work;
    use crate::daemon::world::{
        HARNESS_LABEL, LedgerSnapshot, Observed, PassOverlay, ProjectWorld, REPO_LABEL, WorldDiff, WorldSnapshot,
        WorldView,
    };
    use crate::ports::{
        Approval, Checkout, CommitStatus, HeadCi, Mergeability, OpenPullRequest, RepoId, StatusSource, StatusVerdict,
        TerminalActivity, TerminalInfo,
    };

    const ONE_CLAUDE_SLOT: &str = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";

    fn repo() -> RepoId {
        RepoId::parse("acme/app").expect("slug")
    }

    fn pull_request() -> OpenPullRequest {
        OpenPullRequest {
            lints: None,
            number: 106,
            approval: Approval::None,
            title: "Fix 106".to_owned(),
            head_sha: "abc123".to_owned(),
            head_ref: "egregore/issue-106".to_owned(),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: HeadCi::Passed,
            review_triage: None,
            body: String::new(),
            label_actors: Vec::new(),
            mergeable: Mergeability::Clean,
            unresolved_threads: false,
        }
    }

    fn worktree(number: u64) -> PathBuf {
        PathBuf::from(format!("/repo/.agents/worktrees/issue-{number}"))
    }

    fn project(status: CommitStatus) -> ProjectWorld {
        let pr = pull_request();
        let checkout =
            Checkout { path: worktree(106), branch: pr.head_ref.clone(), head: pr.head_sha.clone(), fingerprint: None };
        ProjectWorld {
            lint_reports: Observed::Fresh(Default::default()),
            lints: LintRequirement::NotRequired,
            repo: repo(),
            spec_enabled: false,
            ci: CiConfig::default(),
            triage_on_fail: TriageOnFail::default(),
            auto_merge: AutoMergeMode::Off,
            default_branch: "main".to_owned(),
            forge: ForgeKind::GitHub,
            tracker: TrackerKind::GitHub,
            maintainer: "acme".to_owned(),
            default_branch_failure: Observed::Fresh(None),
            issues: Observed::Fresh(Vec::new()),
            closed_issues: Observed::Fresh(Vec::new()),
            open_prs: Observed::Fresh(vec![pr]),
            closed_prs: Observed::Fresh(Vec::new()),
            worktrees: Observed::Fresh(Vec::new()),
            checkouts: Observed::Fresh(vec![checkout]),
            comments: Observed::Fresh(Vec::new()),
            stacked_prs: Observed::Skipped,
            merge_state: Observed::Skipped,
            failed_runs: Observed::Skipped,
            review_runs: ReviewRuns::Ci,
            head_reviews: Observed::Skipped,
            triage_statuses: Observed::Fresh(BTreeMap::from([(106, status)])),
        }
    }

    fn agent(number: u64, status: &str) -> TerminalInfo {
        TerminalInfo {
            address: format!("t{number}"),
            name: None,
            cwd: worktree(number),
            status_state: status.to_owned(),
            labels: BTreeMap::from([
                (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                (REPO_LABEL.to_owned(), repo().to_string()),
            ]),
            activity: TerminalActivity::default(),
        }
    }

    fn status(state: &str, creator: &str) -> CommitStatus {
        CommitStatus {
            verdict: StatusVerdict {
                state: state.to_owned(),
                description: "Classifier held diff".to_owned(),
                source: StatusSource::Forge(Some(creator.to_owned())),
            },
            target_url: String::new(),
            created_at_epoch_secs: 0,
        }
    }

    fn hold() -> CommitStatus {
        status("action_required", "github-actions[bot]")
    }

    /// Runs the reconciler over `status` on pull request #106, whose fingerprinted agent `t106` sits in its worktree.
    fn hand_over(
        config: &str,
        status: CommitStatus,
        terminals: Vec<TerminalInfo>,
        ledger: impl FnOnce(&mut LedgerSnapshot),
    ) -> Vec<Intent> {
        let mut snapshot =
            WorldSnapshot { projects: vec![project(status)], terminals, current_hour: 14, now_epoch_secs: 1_000 };
        let mut ledger_snapshot = LedgerSnapshot::default();
        fingerprint_factory_work(&mut snapshot, &mut ledger_snapshot);
        ledger(&mut ledger_snapshot);
        let config = DaemonConfig::parse(config).expect("config");
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let view = WorldView {
            config: &config,
            snapshot: &snapshot,
            diff: &diff,
            ledger: &ledger_snapshot,
            overlay: &overlay,
        };
        VerdictHandover.reconcile(&view)
    }

    fn told(status: CommitStatus) -> Intent {
        let notice = VerdictNotice { repo: repo(), pr_number: 106, head_sha: "abc123".to_owned(), status };
        Intent::message_agent(MessagePurpose::Verdict(Box::new(notice)), "t106".to_owned())
    }

    fn head() -> (RepoId, u64, String) {
        (repo(), 106, "abc123".to_owned())
    }

    #[test]
    fn a_trusted_verdict_the_ready_agent_has_not_heard_goes_to_it() {
        let intents = hand_over("", hold(), vec![agent(106, "idle")], |_| {});

        assert_eq!(intents, [told(hold())]);
    }

    #[test]
    fn a_heard_verdict_an_untrusted_status_or_a_busy_agent_gets_no_message() {
        let heard = hand_over("", hold(), vec![agent(106, "idle")], |ledger| {
            ledger.handed_over_verdicts.insert(head(), hold().verdict);
        });
        let untrusted = hand_over("", status("success", "someone"), vec![agent(106, "idle")], |_| {});
        let busy = hand_over("", hold(), vec![agent(106, "working")], |_| {});

        assert_eq!((heard, untrusted, busy), (Vec::new(), Vec::new(), Vec::new()));
    }

    #[test]
    fn a_head_awaiting_reapproval_hears_a_pass_but_not_a_hold() {
        let awaiting = |ledger: &mut LedgerSnapshot| {
            ledger.reapproval_heads.insert(head());
        };
        let pass = status("success", "github-actions[bot]");

        let held = hand_over("", hold(), vec![agent(106, "idle")], awaiting);
        let passed = hand_over("", pass.clone(), vec![agent(106, "idle")], awaiting);

        assert_eq!(held, []);
        assert_eq!(passed, [told(pass)]);
    }

    #[test]
    fn a_verdict_waits_while_another_agent_holds_the_only_slot() {
        // Setup
        let terminals = vec![agent(106, "idle"), agent(9, "working")];

        // Execute
        let intents = hand_over(ONE_CLAUDE_SLOT, hold(), terminals, |_| {});

        // Assert
        let full =
            HoldReason::HarnessFull { harness: "claude".to_owned(), slots: SlotUse { held: 1, planned: 0, limit: 1 } };
        let purpose = MessagePurpose::Verdict(Box::new(VerdictNotice {
            repo: repo(),
            pr_number: 106,
            head_sha: "abc123".to_owned(),
            status: hold(),
        }));
        assert_eq!(intents, [Intent::hold_message("t106", &purpose, &full)]);
    }

    fn notice(state: &str, description: &str, target_url: &str) -> VerdictNotice {
        VerdictNotice {
            repo: RepoId::parse("acme/app").expect("slug"),
            pr_number: 106,
            head_sha: "abc123".to_owned(),
            status: CommitStatus {
                verdict: StatusVerdict {
                    state: state.to_owned(),
                    description: description.to_owned(),
                    source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
                },
                target_url: target_url.to_owned(),
                created_at_epoch_secs: 0,
            },
        }
    }

    #[test]
    fn the_message_names_the_pull_request_its_head_the_verdict_and_the_triage_run() {
        let linked = notice("success", "Approved by the maintainer", "https://ci.example/runs/9");
        let unlinked = notice("success", "Approved by the maintainer", "");

        let linked = format_verdict_message(&linked);
        let unlinked = format_verdict_message(&unlinked);

        assert_eq!(
            linked,
            "Review triage on acme/app pull request #106 at abc123 is now success: Approved by the maintainer. Triage \
             run: https://ci.example/runs/9 If the verdict is a classifier hold (such as `Requires maintainer review: \
             Classifier held diff`) or a size hold, wait on maintainer review and make no code changes unless it names \
             a fixed-rule failure."
        );
        assert!(!unlinked.contains("Triage run"), "{unlinked}");
        assert!(!unlinked.contains("{{"), "{unlinked}");
    }

    #[test]
    fn a_classifier_hold_tells_the_agent_to_wait_without_editing_code() {
        let hold = notice("action_required", "Requires maintainer review: Classifier held diff", "");

        let message = format_verdict_message(&hold);

        assert!(message.contains("Requires maintainer review: Classifier held diff"), "{message}");
        assert!(message.contains("wait on maintainer review and make no code changes"), "{message}");
    }

    #[test]
    fn a_passing_verdict_hands_the_agent_each_failing_lint_with_its_score_and_floor() {
        let lint = "May merge on its own; lint:comments failed (restates; passing choices 0.57, needs 0.60)";

        let message = format_verdict_message(&notice("success", lint, ""));

        assert!(message.contains(&format!("is now success: {lint}.")), "{message}");
    }
}
