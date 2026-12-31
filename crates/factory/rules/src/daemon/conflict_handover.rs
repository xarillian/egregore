//! Hands each pull request in the project's filter that conflicts with the default branch to the agent carrying its
//! fingerprint, the way CI repair hands over a red pull request: messages an idle or done agent, waits while the agent
//! works, and launches one when none is alive, in the existing checkout or in a new worktree.
//!
//! Each hand-over counts toward the manifest's `[ci] max_repair_attempts` for the pull request's head, apart from its
//! CI repairs.

use std::path::PathBuf;

use crate::daemon::effect::{Intent, MessagePurpose};
use crate::daemon::reconciler::Reconciler;
use crate::daemon::repair_fingerprint::{RepairFingerprint, repair_fingerprint};
use crate::daemon::slots::{BranchHandover, MissingCheckout, Slots};
use crate::daemon::work_state::{Condition, Repair, issue_of_pull_request};
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::ports::{IssueId, Mergeability, OpenPullRequest, RepoId};
use crate::template::fill;

/// Pull request that conflicts with the default branch, with the hand-over attempt this would be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictRepair {
    pub repo: RepoId,
    pub pr_number: u64,
    pub title: String,
    pub head_sha: String,
    pub head_ref: String,
    pub default_branch: String,
    pub default_tip: String,
    /// The checkout of `head_ref` that carries the fingerprint, where its agent merges, when there is one.
    pub checkout: Option<PathBuf>,
    pub attempt: u64,
    pub fingerprint: RepairFingerprint,
    /// The issue the pull request belongs to.
    pub issue: Option<IssueId>,
}

/// Formats the single-line message handing a conflict to the agent on the pull request's branch.
#[must_use]
pub fn format_conflict_message(conflict: &ConflictRepair) -> String {
    let ConflictRepair { repo, pr_number, head_ref, default_branch, default_tip, .. } = conflict;
    fill(
        CONFLICT_MESSAGE,
        &[
            ("repo", &repo.to_string()),
            ("pr_number", &pr_number.to_string()),
            ("head_ref", head_ref),
            ("default_branch", default_branch),
            ("default_tip", default_tip),
        ],
    )
}

const CONFLICT_MESSAGE: &str = include_str!("prompts/conflict_message.md").trim_ascii_end();

/// Hands each conflicting pull request in the filter to the agent carrying its fingerprint until its head runs out of attempts.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConflictHandover;

impl Reconciler for ConflictHandover {
    fn name(&self) -> &'static str {
        "conflict handover"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        let conflicts: Vec<ConflictRepair> =
            world.snapshot.projects.iter().flat_map(|project| conflicts(world, project)).collect();
        conflicts.into_iter().filter_map(|conflict| hand_over(world, &mut slots, conflict)).collect()
    }
}

/// Returns whether the forge reports that `pr`, which targets `default_branch`, conflicts with it.
#[must_use]
pub fn conflicts_with_default_branch(pr: &OpenPullRequest, default_branch: &str) -> bool {
    pr.base_ref == default_branch && pr.mergeable == Mergeability::Conflicting
}

/// The hand-over a conflicting pull request's head is due.
pub(crate) struct ConflictAttempt {
    pub fingerprint: RepairFingerprint,
    pub attempt: u64,
}

/// Returns the hand-over `pr`'s conflict with the default branch is due, or what holds it. `None` when `pr` has no such
/// conflict.
pub(crate) fn conflict_repair(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
) -> Option<Result<ConflictAttempt, Condition>> {
    conflicts_with_default_branch(pr, &project.default_branch).then(|| next_attempt(world, project, pr))
}

fn next_attempt(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
) -> Result<ConflictAttempt, Condition> {
    let fingerprint = repair_fingerprint(world, project, pr)?;
    let attempts = world.conflict_repair_attempts(&project.repo, pr.number, &pr.head_sha);
    if attempts >= u64::from(project.ci.max_repair_attempts) {
        return Err(Condition::RepairAttemptsUsedUp { repair: Repair::Conflict, attempts });
    }
    Ok(ConflictAttempt { fingerprint, attempt: attempts.saturating_add(1) })
}

/// Returns the pull requests in `project`'s filter on the default branch that the forge reports conflicting and whose
/// head has attempts left. Stacked pull requests never qualify. With unread checkouts there are none, since a branch may
/// already be checked out.
fn conflicts(world: &WorldView<'_>, project: &ProjectWorld) -> Vec<ConflictRepair> {
    let (Some(open_prs), Some(merge_state), Some(_checkouts)) =
        (project.open_prs.as_ref(), project.merge_state.as_ref(), project.checkouts.as_ref())
    else {
        return Vec::new();
    };
    open_prs
        .iter()
        .filter_map(|pr| {
            let ConflictAttempt { fingerprint, attempt } = conflict_repair(world, project, pr)?.ok()?;
            Some(ConflictRepair {
                repo: project.repo.clone(),
                pr_number: pr.number,
                title: pr.title.clone(),
                head_sha: pr.head_sha.clone(),
                head_ref: pr.head_ref.clone(),
                default_branch: project.default_branch.clone(),
                default_tip: merge_state.default_tip.clone(),
                checkout: world
                    .launch_checkout(&project.repo, fingerprint.as_fingerprint(), &pr.head_ref)
                    .ok()
                    .flatten()
                    .map(|checkout| checkout.path.clone()),
                attempt,
                fingerprint,
                issue: issue_of_pull_request(world, project, pr),
            })
        })
        .collect()
}

fn hand_over(world: &WorldView<'_>, slots: &mut Slots, conflict: ConflictRepair) -> Option<Intent> {
    if conflict.issue.as_ref().is_some_and(|issue| world.is_paused(&conflict.repo, issue)) {
        return None;
    }
    let fingerprint = conflict.fingerprint.as_fingerprint();
    let reached = slots.hand_over(world, &conflict.repo, fingerprint, &conflict.head_ref, MissingCheckout::Opens)?;
    Some(match reached {
        BranchHandover::Deliver(terminal) => {
            slots.deliver(world, terminal, MessagePurpose::Conflict(Box::new(conflict)))
        }
        BranchHandover::Mail(owned) => Intent::mail_archon(MessagePurpose::Conflict(Box::new(conflict)), owned),
        BranchHandover::Launch(_, entry) => Intent::repair_conflict(conflict, entry),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;

    use super::{ConflictHandover, ConflictRepair, format_conflict_message};
    use crate::daemon::DaemonConfig;
    use crate::daemon::effect::{Effect, EffectKind, Intent, LaunchIntent, MessagePurpose};
    use crate::daemon::reconciler::Reconciler;
    use crate::daemon::repair_fingerprint::RepairFingerprint;
    use crate::daemon::slots::{HoldReason, SlotUse};
    use crate::daemon::world::testing::{branch_fingerprint, empty_project, fingerprint_factory_work, passed_pr};
    use crate::daemon::world::{
        HARNESS_LABEL, LedgerSnapshot, MergeState, Observed, PassOverlay, ProjectWorld, REPO_LABEL, WorktreeState,
        WorldDiff, WorldSnapshot, WorldView,
    };
    use crate::ports::{
        Checkout, IssueId, Mergeability, OpenPullRequest, PullRequestBranchState, PullRequestOrigin, RepoId,
        TerminalActivity, TerminalInfo,
    };

    const WORKTREE: &str = "/repo/.agents/worktrees/issue-7";
    const BRANCH: &str = "egregore/issue-7";

    fn repo() -> RepoId {
        RepoId::parse("acme/app").expect("repo")
    }

    fn conflicting() -> OpenPullRequest {
        OpenPullRequest { mergeable: Mergeability::Conflicting, ..passed_pr(7, BRANCH) }
    }

    /// Project whose only worktree is pull request 7's, with `main` at `tip-sha`. Merging is off, which does not
    /// stop conflict hand-over.
    fn project(pr: OpenPullRequest) -> ProjectWorld {
        let checkout = Checkout {
            path: PathBuf::from(WORKTREE),
            branch: BRANCH.to_owned(),
            head: "sha-7".to_owned(),
            fingerprint: None,
        };
        ProjectWorld {
            open_prs: Observed::Fresh(vec![pr]),
            worktrees: Observed::Fresh(vec![WorktreeState {
                worktree: checkout.clone(),
                pull_request: PullRequestBranchState::Open,
                dirty: false,
            }]),
            checkouts: Observed::Fresh(vec![checkout]),
            merge_state: Observed::Fresh(MergeState { default_tip: "tip-sha".to_owned(), current: Default::default() }),
            ..empty_project(repo())
        }
    }

    fn agent(status: &str) -> TerminalInfo {
        TerminalInfo {
            address: "t7".to_owned(),
            name: Some("issue-7".to_owned()),
            cwd: PathBuf::from(WORKTREE),
            status_state: status.to_owned(),
            labels: BTreeMap::from([
                (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                (REPO_LABEL.to_owned(), repo().to_string()),
            ]),
            activity: TerminalActivity::default(),
        }
    }

    fn attempts(conflicts: u64, ci_repairs: u32) -> LedgerSnapshot {
        let key = (repo(), 7, "sha-7".to_owned());
        LedgerSnapshot {
            conflict_repair_attempts: BTreeMap::from([(key.clone(), conflicts)]),
            ci_repair_attempts: BTreeMap::from([(key, ci_repairs)]),
            ..LedgerSnapshot::default()
        }
    }

    fn hand_over_unfingerprinted(
        project: ProjectWorld,
        terminals: Vec<TerminalInfo>,
        ledger: &LedgerSnapshot,
    ) -> Vec<Intent> {
        let config = DaemonConfig::parse(
            "[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1
\
             default_model = \"sonnet\"
default_effort = \"high\"
",
        )
        .expect("config");
        let snapshot = WorldSnapshot { projects: vec![project], terminals, current_hour: 14, now_epoch_secs: 1_000 };
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let view = WorldView { config: &config, snapshot: &snapshot, diff: &diff, ledger, overlay: &overlay };
        ConflictHandover.reconcile(&view)
    }

    /// Hands over in a world where pull request 7, its worktree and its agent are the factory's work.
    fn hand_over(project: ProjectWorld, terminals: Vec<TerminalInfo>, ledger: &LedgerSnapshot) -> Vec<Intent> {
        let mut snapshot =
            WorldSnapshot { projects: vec![project], terminals, current_hour: 14, now_epoch_secs: 1_000 };
        let mut ledger = ledger.clone();
        fingerprint_factory_work(&mut snapshot, &mut ledger);
        let terminals = snapshot.terminals;
        let project = snapshot.projects.into_iter().next().expect("project");
        hand_over_unfingerprinted(project, terminals, &ledger)
    }

    fn repair(attempt: u64) -> ConflictRepair {
        ConflictRepair {
            repo: repo(),
            pr_number: 7,
            title: "Fix 7".to_owned(),
            head_sha: "sha-7".to_owned(),
            head_ref: BRANCH.to_owned(),
            default_branch: "main".to_owned(),
            default_tip: "tip-sha".to_owned(),
            checkout: Some(PathBuf::from(WORKTREE)),
            attempt,
            fingerprint: RepairFingerprint::Stored(branch_fingerprint(BRANCH)),
            issue: Some(IssueId::GitHub(7)),
        }
    }

    #[test]
    fn a_conflicting_pull_request_outside_the_filter_reaches_no_agent() {
        let intents =
            hand_over_unfingerprinted(project(conflicting()), vec![agent("idle")], &LedgerSnapshot::default());

        assert_eq!(intents, []);
    }

    #[test]
    fn a_hand_opened_conflicting_pull_request_in_the_filter_launches_an_agent_that_opens_a_worktree() {
        // Setup
        let hand_opened = ProjectWorld {
            pickup_issues: Observed::Fresh(BTreeSet::from([IssueId::GitHub(7)])),
            worktrees: Observed::Fresh(Vec::new()),
            checkouts: Observed::Fresh(Vec::new()),
            ..project(conflicting())
        };

        // Execute
        let intents = hand_over_unfingerprinted(hand_opened, Vec::new(), &LedgerSnapshot::default());

        // Assert
        let [Intent { effect: Effect::LaunchAgent(launch), .. }] = intents.as_slice() else {
            panic!("expected one launch: {intents:?}");
        };
        let LaunchIntent::ConflictRepair { conflict, .. } = launch.as_ref() else {
            panic!("expected a conflict repair: {launch:?}");
        };
        assert_eq!(conflict.checkout, None);
        assert!(matches!(conflict.fingerprint, RepairFingerprint::New(_)), "{conflict:?}");
        assert_eq!(conflict.issue, Some(IssueId::GitHub(7)));
    }

    #[test]
    fn a_marker_the_ledger_never_minted_counts_as_no_fingerprint() {
        let copied = OpenPullRequest { body: branch_fingerprint(BRANCH).marker(), ..conflicting() };

        let intents = hand_over_unfingerprinted(project(copied), Vec::new(), &LedgerSnapshot::default());

        assert_eq!(intents, []);
    }

    #[test]
    fn an_idle_agent_gets_one_message_naming_the_pull_request_branch_default_branch_and_tip() {
        let intents = hand_over(project(conflicting()), vec![agent("idle")], &LedgerSnapshot::default());

        assert_eq!(intents, [Intent::message_agent(MessagePurpose::Conflict(Box::new(repair(1))), "t7".to_owned())]);
        let key = intents[0].key.as_ref().expect("a hand-over is keyed");
        assert_eq!(
            (key.kind, key.subject.as_str(), key.event.as_str()),
            (EffectKind::Conflict, "acme/app pull request 7 at sha-7", "attempt 1")
        );
    }

    #[test]
    fn with_no_live_agent_one_agent_launches_in_the_existing_checkout() {
        let intents = hand_over(project(conflicting()), Vec::new(), &LedgerSnapshot::default());

        assert_eq!(intents.len(), 1, "{intents:?}");
        let Effect::LaunchAgent(launch) = &intents[0].effect else {
            panic!("expected a launch: {intents:?}");
        };
        let LaunchIntent::ConflictRepair { conflict, entry } = launch.as_ref() else {
            panic!("expected a conflict repair launch: {launch:?}");
        };
        assert_eq!((conflict, entry.harness.as_str()), (&repair(1), "claude"));
        assert_eq!(
            intents[0].key,
            Intent::message_agent(MessagePurpose::Conflict(Box::new(repair(1))), "t7".to_owned()).key
        );
    }

    #[test]
    fn an_idle_agent_whose_harness_has_no_free_slot_gets_the_conflict_on_a_later_pass() {
        // Setup
        let elsewhere = TerminalInfo { address: "t9".to_owned(), cwd: PathBuf::from("/elsewhere"), ..agent("working") };

        // Execute
        let intents = hand_over(project(conflicting()), vec![agent("idle"), elsewhere], &LedgerSnapshot::default());

        // Assert
        let full =
            HoldReason::HarnessFull { harness: "claude".to_owned(), slots: SlotUse { held: 1, planned: 0, limit: 1 } };
        let purpose = MessagePurpose::Conflict(Box::new(repair(1)));
        assert_eq!(intents, [Intent::hold_message("t7", &purpose, &full)]);
        assert_eq!(intents[0].key, None, "a held hand-over records nothing, so the next pass tries again");
    }

    #[test]
    fn a_busy_agent_keeps_working_undisturbed() {
        let intents = hand_over(project(conflicting()), vec![agent("working")], &LedgerSnapshot::default());

        assert_eq!(intents, []);
    }

    #[test]
    fn a_head_hands_over_again_until_its_attempts_reach_the_cap() {
        let below_cap = hand_over(project(conflicting()), vec![agent("done")], &attempts(1, 0));
        let at_cap = hand_over(project(conflicting()), vec![agent("done")], &attempts(2, 0));

        assert_eq!(below_cap, [Intent::message_agent(MessagePurpose::Conflict(Box::new(repair(2))), "t7".to_owned())]);
        assert_eq!(at_cap, []);
    }

    #[test]
    fn spent_ci_repair_attempts_do_not_hold_back_a_conflict_hand_over() {
        let intents = hand_over(project(conflicting()), vec![agent("idle")], &attempts(0, 2));

        assert_eq!(intents, [Intent::message_agent(MessagePurpose::Conflict(Box::new(repair(1))), "t7".to_owned())]);
    }

    #[test]
    fn forked_stacked_clean_and_unchecked_pull_requests_are_never_handed_over() {
        let forked = project(OpenPullRequest { origin: PullRequestOrigin::Fork, ..conflicting() });
        let stacked = project(OpenPullRequest { base_ref: "egregore/issue-3".to_owned(), ..conflicting() });
        let clean = project(OpenPullRequest { mergeable: Mergeability::Clean, ..conflicting() });
        let unchecked = project(OpenPullRequest { mergeable: Mergeability::Unknown, ..conflicting() });

        for project in [forked, stacked, clean, unchecked] {
            assert_eq!(hand_over(project, vec![agent("idle")], &LedgerSnapshot::default()), []);
        }
    }

    #[test]
    fn an_unread_default_branch_tip_holds_the_hand_over() {
        let unread = ProjectWorld { merge_state: Observed::Skipped, ..project(conflicting()) };

        assert_eq!(hand_over(unread, vec![agent("idle")], &LedgerSnapshot::default()), []);
    }

    #[test]
    fn the_conflict_message_asks_for_a_merge_and_verification_on_one_line() {
        // Setup
        let conflict = repair(1);

        // Execute
        let message = format_conflict_message(&conflict);

        // Assert
        assert_eq!(
            message,
            "acme/app pull request #7 on branch `egregore/issue-7` conflicts with `main` at tip-sha. Commit your \
             work, run `egregore pr merge-default tip-sha`, resolve the conflicts it lists, run the project's \
             `verify_cmd`, commit the merge, and push. Do not use plain `git merge` for this. Do not rebase or \
             force-push."
        );
    }
}
