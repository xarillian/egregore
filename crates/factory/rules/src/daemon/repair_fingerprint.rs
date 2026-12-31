//! Decides which pull requests a repair takes and which fingerprint its agent carries. CI repair and conflict hand-over
//! both ask here.
//!
//! A pull request is in the project's filter when its issue is. An issue whose fingerprint is stored passed `[pickup]`
//! when the daemon claimed it. The tracker answers for every other issue on each pass.

use std::cell::LazyCell;
use std::collections::BTreeSet;

use crate::daemon::comment_handover::branch_issue;
use crate::daemon::conflict_handover::conflicts_with_default_branch;
use crate::daemon::reconciler::has_repair_cause;
use crate::daemon::work_state::{Condition, issue_of_pull_request, pull_requests_held_for_operator};
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::fingerprint::Fingerprint;
use crate::ports::{IssueId, OpenPullRequest, PullRequestOrigin};

/// The fingerprint a repair of a pull request uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairFingerprint {
    /// The ledger holds it, for the pull request or for its issue.
    Stored(Fingerprint),
    /// Minted for the pull request. The launch stores it before its agent starts.
    New(Fingerprint),
}

impl RepairFingerprint {
    /// Returns the fingerprint, stored or new.
    #[must_use]
    pub const fn as_fingerprint(&self) -> &Fingerprint {
        match self {
            Self::Stored(fingerprint) | Self::New(fingerprint) => fingerprint,
        }
    }
}

/// Whether a pull request with this fingerprint still has to pass `[pickup]` through its issue.
enum PickupCheck {
    Passed(RepairFingerprint),
    Due(RepairFingerprint),
}

/// Returns the fingerprint a repair of `pr` uses. A new one stays the same on every call until it is stored.
///
/// # Errors
///
/// Returns why no agent repairs `pr`: it comes from a fork, its marker is unknown or shared, or its issue is outside the
/// filter or could not be checked.
pub(crate) fn repair_fingerprint(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
) -> Result<RepairFingerprint, Condition> {
    match pickup_check(world, project, pr)? {
        PickupCheck::Passed(fingerprint) => Ok(fingerprint),
        PickupCheck::Due(fingerprint) => {
            let issue = issue_of_pull_request(world, project, pr).ok_or(Condition::OutsideFilter)?;
            let passing = project.pickup_issues.as_ref().ok_or(Condition::FilterUnread)?;
            if passing.contains(&issue) { Ok(fingerprint) } else { Err(Condition::OutsideFilter) }
        }
    }
}

/// Returns the issues in `project` the tracker is asked about: those of the open pull requests that need a repair which
/// only `[pickup]` decides, or that the operator can send back to an agent.
#[must_use]
pub fn issues_to_check(world: &WorldView<'_>, project: &ProjectWorld) -> BTreeSet<IssueId> {
    // Reading what is held can copy the ledger, so read it only for a pull request that needs it.
    let held: LazyCell<BTreeSet<u64>, _> = LazyCell::new(|| {
        pull_requests_held_for_operator(world, project).iter().map(|held| held.pull_request.number).collect()
    });
    let open_prs = project.open_prs.as_ref().into_iter().flatten();
    open_prs
        .filter(|pr| matches!(pickup_check(world, project, pr), Ok(PickupCheck::Due(_))))
        .filter(|pr| needs_repair(world, project, pr) || held.contains(&pr.number))
        .filter_map(|pr| issue_of_pull_request(world, project, pr))
        .collect()
}

/// Returns whether `pr` needs a repair that an agent may take. An unread filter rules no agent out.
pub(crate) fn may_be_repaired(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    needs_repair(world, project, pr) && may_agent_take(world, project, pr)
}

/// Returns whether nothing keeps an agent from `pr`. An unread filter rules no agent out.
pub(crate) fn may_agent_take(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    matches!(repair_fingerprint(world, project, pr), Ok(_) | Err(Condition::FilterUnread))
}

fn needs_repair(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    has_repair_cause(world, project, pr) || conflicts_with_default_branch(pr, &project.default_branch)
}

fn pickup_check(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Result<PickupCheck, Condition> {
    if pr.origin == PullRequestOrigin::Fork {
        return Err(Condition::FromFork);
    }
    if let Some(owned) = world.archon_worktree_of(&project.repo, pr) {
        return Ok(PickupCheck::Passed(RepairFingerprint::Stored(owned.fingerprint.clone())));
    }
    let of_issue = unmarked_issue_fingerprint(world, project, pr);
    if let Some(own) = world.own_fingerprint(&project.repo, pr.number) {
        let own = RepairFingerprint::Stored(own.clone());
        return Ok(if of_issue.is_some() { PickupCheck::Passed(own) } else { PickupCheck::Due(own) });
    }
    if Fingerprint::in_body(&pr.body).is_some() {
        let marked = world.pr_fingerprint(&project.repo, pr).ok_or(Condition::NoFingerprint)?;
        return Ok(PickupCheck::Passed(RepairFingerprint::Stored(marked.clone())));
    }
    match of_issue {
        Some(fingerprint) if world.is_marked_elsewhere(&project.repo, pr, fingerprint) => Err(Condition::NoFingerprint),
        Some(fingerprint) => Ok(PickupCheck::Passed(RepairFingerprint::Stored(fingerprint.clone()))),
        None => Ok(PickupCheck::Due(RepairFingerprint::New(minted(project, pr)))),
    }
}

/// Returns the fingerprint stored for the issue whose own branch `pr` is on, when its body carries no marker. A factory
/// pull request whose description lost its marker still belongs to its issue.
pub(crate) fn unmarked_issue_fingerprint<'a>(
    world: &WorldView<'a>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
) -> Option<&'a Fingerprint> {
    if pr.origin == PullRequestOrigin::Fork || Fingerprint::in_body(&pr.body).is_some() {
        return None;
    }
    let issues = project.issues.as_slice();
    world.issue_fingerprint(&project.repo, &branch_issue(&pr.head_ref, issues, project.tracker)?)
}

/// Returns whether a repair of `pr` carries `fingerprint`, now or once the other open pull requests with its marker close.
pub(crate) fn can_carry(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
    fingerprint: &Fingerprint,
) -> bool {
    if pr.origin == PullRequestOrigin::Fork {
        return false;
    }
    let marked = Fingerprint::in_body(&pr.body);
    let own = world.own_fingerprint(&project.repo, pr.number);
    let carried = own.or(marked.as_ref()).or_else(|| unmarked_issue_fingerprint(world, project, pr));
    carried == Some(fingerprint)
}

/// Mints from the pull request and not from its issue, so that two pull requests which close one issue share no agent.
fn minted(project: &ProjectWorld, pr: &OpenPullRequest) -> Fingerprint {
    Fingerprint::mint(&project.repo, &format!("pull request {}", pr.number), &pr.title)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use proptest::prelude::*;
    use proptest::sample::select;

    use super::{RepairFingerprint, issues_to_check, repair_fingerprint};
    use crate::daemon::DaemonConfig;
    use crate::daemon::work_state::Condition;
    use crate::daemon::world::testing::{empty_project, passed_pr};
    use crate::daemon::world::{
        LedgerSnapshot, Observed, PassOverlay, ProjectWorld, SourceFailure, WorldDiff, WorldSnapshot, WorldView,
    };
    use crate::fingerprint::{Fingerprint, with_marker};
    use crate::ports::{CiFailure, HeadCi, IssueId, Mergeability, OpenPullRequest, PullRequestOrigin, RepoId};

    const ISSUES: std::ops::RangeInclusive<u64> = 1..=4;

    fn repo() -> RepoId {
        RepoId::parse("acme/app").expect("repo")
    }

    fn of_issue(number: u64) -> Fingerprint {
        Fingerprint::parse(&format!("issue{number}-aaaaaa")).expect("fingerprint")
    }

    fn of_pull_request(number: u64) -> Fingerprint {
        Fingerprint::parse(&format!("pull{number}-bbbbbb")).expect("fingerprint")
    }

    fn failed() -> HeadCi {
        HeadCi::Failed(CiFailure {
            workflow_name: "CI".to_owned(),
            run_url: "https://ci.example/1".to_owned(),
            run_id: None,
            failed_at_epoch_secs: 100,
            has_newer_run: false,
        })
    }

    /// A red pull request opened by hand for `issue`.
    fn hand_opened(number: u64, issue: u64) -> OpenPullRequest {
        OpenPullRequest {
            ci: failed(),
            body: format!("Closes #{issue}"),
            ..passed_pr(
                number,
                &format!("hand/fix-it-{}", char::from(b'a' + u8::try_from(number % 26).expect("letter"))),
            )
        }
    }

    struct World {
        project: ProjectWorld,
        ledger: LedgerSnapshot,
    }

    impl World {
        fn new(open_prs: Vec<OpenPullRequest>, passing: impl IntoIterator<Item = u64>) -> Self {
            let project = ProjectWorld {
                open_prs: Observed::Fresh(open_prs),
                pickup_issues: Observed::Fresh(passing.into_iter().map(IssueId::GitHub).collect()),
                ..empty_project(repo())
            };
            Self { project, ledger: LedgerSnapshot::default() }
        }

        fn view<T>(&self, read: impl FnOnce(&WorldView<'_>, &ProjectWorld) -> T) -> T {
            let config = DaemonConfig::parse("").expect("config");
            let snapshot = WorldSnapshot {
                projects: vec![self.project.clone()],
                terminals: Vec::new(),
                current_hour: 14,
                now_epoch_secs: 1_000,
            };
            let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
            let view = WorldView {
                config: &config,
                snapshot: &snapshot,
                diff: &diff,
                ledger: &self.ledger,
                overlay: &overlay,
            };
            read(&view, &snapshot.projects[0])
        }

        fn repairs(&self) -> BTreeMap<u64, Result<RepairFingerprint, Condition>> {
            self.view(|view, project| {
                let open_prs = project.open_prs.as_ref().into_iter().flatten();
                open_prs.map(|pr| (pr.number, repair_fingerprint(view, project, pr))).collect()
            })
        }

        fn checked(&self) -> Vec<IssueId> {
            self.view(|view, project| issues_to_check(view, project).into_iter().collect())
        }
    }

    #[test]
    fn a_stored_pull_request_fingerprint_is_refused_once_its_issue_leaves_the_filter() {
        // Setup
        let mut inside = World::new(vec![hand_opened(50, 1)], [1]);
        inside.ledger.pull_request_fingerprints.insert((repo(), 50), of_pull_request(50));
        let outside = World { ledger: inside.ledger.clone(), ..World::new(vec![hand_opened(50, 1)], []) };

        // Execute
        let repairs = [inside.repairs(), outside.repairs()];

        // Assert
        let stored = Ok(RepairFingerprint::Stored(of_pull_request(50)));
        assert_eq!(repairs, [stored, Err(Condition::OutsideFilter)].map(|repair| BTreeMap::from([(50, repair)])));
    }

    #[test]
    fn an_unread_filter_holds_only_the_repair_that_depends_on_it() {
        // Setup
        let marked = OpenPullRequest { body: of_issue(2).marker(), ..hand_opened(51, 2) };
        let mut world = World::new(vec![hand_opened(50, 1), marked], []);
        world.ledger.fingerprints.insert((repo(), IssueId::GitHub(2)), of_issue(2));
        world.project.pickup_issues =
            Observed::Failed(SourceFailure { call: "check issues against pickup", message: "HTTP 502".to_owned() });

        // Execute
        let repairs = world.repairs();

        // Assert
        let expected = [(50, Err(Condition::FilterUnread)), (51, Ok(RepairFingerprint::Stored(of_issue(2))))];
        assert_eq!(repairs, BTreeMap::from(expected));
    }

    #[test]
    fn a_marker_naming_another_pull_requests_fingerprint_is_refused() {
        // Setup
        let copied = OpenPullRequest { body: with_marker("Closes #1", &of_pull_request(50)), ..hand_opened(51, 1) };
        let mut world = World::new(vec![hand_opened(50, 1), copied], [1]);
        world.ledger.pull_request_fingerprints.insert((repo(), 50), of_pull_request(50));

        // Execute
        let repairs = world.repairs();

        // Assert
        assert_eq!(repairs[&51], Err(Condition::NoFingerprint));
    }

    /// A red pull request on the own branch of `issue`, whose body carries no marker.
    fn on_issue_branch(number: u64, issue: u64) -> OpenPullRequest {
        OpenPullRequest { head_ref: format!("egregore/issue-{issue}"), ..hand_opened(number, issue) }
    }

    #[test]
    fn a_pull_request_that_lost_its_marker_uses_its_issues_fingerprint_unless_another_one_carries_the_marker() {
        // Setup
        let marked = OpenPullRequest { body: of_issue(1).marker(), ..hand_opened(51, 1) };
        let world_of = |open_prs| {
            let mut world = World::new(open_prs, []);
            world.ledger.fingerprints.insert((repo(), IssueId::GitHub(1)), of_issue(1));
            world
        };

        // Execute
        let alone = world_of(vec![on_issue_branch(50, 1)]).repairs();
        let beside_marked = world_of(vec![on_issue_branch(50, 1), marked]).repairs();

        // Assert
        assert_eq!(alone[&50], Ok(RepairFingerprint::Stored(of_issue(1))));
        assert_eq!(beside_marked[&50], Err(Condition::NoFingerprint));
    }

    #[test]
    fn a_pull_request_with_its_own_fingerprint_skips_the_filter_only_on_its_issues_branch_without_a_marker() {
        // Setup
        let unknown = Fingerprint::parse("copied-cccccc").expect("fingerprint");
        let marked = OpenPullRequest { body: with_marker("Closes #2", &unknown), ..on_issue_branch(51, 2) };
        let mut world = World::new(vec![on_issue_branch(50, 1), marked], []);
        for (issue, number) in [(1, 50), (2, 51)] {
            world.ledger.fingerprints.insert((repo(), IssueId::GitHub(issue)), of_issue(issue));
            world.ledger.pull_request_fingerprints.insert((repo(), number), of_pull_request(number));
        }

        // Execute
        let repairs = world.repairs();

        // Assert
        let expected = [(50, Ok(RepairFingerprint::Stored(of_pull_request(50)))), (51, Err(Condition::OutsideFilter))];
        assert_eq!(repairs, BTreeMap::from(expected));
    }

    #[test]
    fn the_tracker_is_asked_only_about_issues_whose_pull_request_needs_a_repair_that_the_filter_decides() {
        // Setup
        let green = OpenPullRequest { ci: HeadCi::Passed, ..hand_opened(50, 1) };
        let conflicting =
            OpenPullRequest { ci: HeadCi::Passed, mergeable: Mergeability::Conflicting, ..hand_opened(51, 2) };
        let forked = OpenPullRequest { origin: PullRequestOrigin::Fork, ..hand_opened(52, 3) };
        let marked = OpenPullRequest { body: of_issue(4).marker(), ..hand_opened(53, 4) };
        let mut world = World::new(vec![green, conflicting, forked, marked, hand_opened(54, 5)], []);
        world.ledger.fingerprints.insert((repo(), IssueId::GitHub(4)), of_issue(4));

        // Execute
        let checked = world.checked();

        // Assert
        assert_eq!(checked, [IssueId::GitHub(2), IssueId::GitHub(5)]);
    }

    /// The fingerprint a body's marker names.
    #[derive(Debug, Clone, Copy)]
    enum Marker {
        Absent,
        Unknown,
        OfIssue(u64),
        OfPullRequest(u64),
    }

    #[derive(Debug, Clone, Copy)]
    enum Branch {
        OfIssue(u64),
        ByHand,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Stored {
        Fingerprint,
        Nothing,
    }

    fn marker() -> impl Strategy<Value = Marker> {
        prop_oneof![
            Just(Marker::Absent),
            Just(Marker::Unknown),
            ISSUES.prop_map(Marker::OfIssue),
            ISSUES.prop_map(|index| Marker::OfPullRequest(PULL_REQUEST + index)),
        ]
    }

    const PULL_REQUEST: u64 = 50;

    type Generated = (Marker, Branch, PullRequestOrigin, Stored, u64);

    fn generated() -> impl Strategy<Value = Generated> {
        (
            marker(),
            prop_oneof![ISSUES.prop_map(Branch::OfIssue), Just(Branch::ByHand)],
            select(vec![PullRequestOrigin::SameRepository, PullRequestOrigin::Fork]),
            select(vec![Stored::Fingerprint, Stored::Nothing]),
            ISSUES,
        )
    }

    fn open(number: u64, (marker, branch, origin, _, closes): Generated) -> OpenPullRequest {
        let body = format!("Closes #{closes}");
        let by_hand = hand_opened(number, closes);
        OpenPullRequest {
            body: match marker {
                Marker::Absent => body,
                Marker::Unknown => with_marker(&body, &Fingerprint::parse("copied-cccccc").expect("fingerprint")),
                Marker::OfIssue(issue) => with_marker(&body, &of_issue(issue)),
                Marker::OfPullRequest(other) => with_marker(&body, &of_pull_request(other)),
            },
            head_ref: match branch {
                Branch::OfIssue(issue) => format!("egregore/issue-{issue}"),
                Branch::ByHand => by_hand.head_ref.clone(),
            },
            origin,
            ..by_hand
        }
    }

    proptest! {
        #[test]
        fn no_fork_gets_a_fingerprint_no_two_branches_share_one_and_the_listing_order_does_not_matter(
            generated in proptest::collection::vec(generated(), 1..=4),
            with_fingerprint in proptest::collection::btree_set(ISSUES, 0..=4),
            passing in proptest::collection::btree_set(ISSUES, 0..=4),
        ) {
            let numbered: Vec<(u64, Generated)> = (PULL_REQUEST + 1..).zip(generated).collect();
            let open_prs: Vec<OpenPullRequest> = numbered.iter().map(|(number, pr)| open(*number, *pr)).collect();
            let mut world = World::new(open_prs.clone(), passing);
            for issue in with_fingerprint {
                world.ledger.fingerprints.insert((repo(), IssueId::GitHub(issue)), of_issue(issue));
            }
            for (number, _) in numbered.iter().filter(|(_, (_, _, _, stored, _))| *stored == Stored::Fingerprint) {
                world.ledger.pull_request_fingerprints.insert((repo(), *number), of_pull_request(*number));
            }

            let repairs = world.repairs();
            world.project.open_prs = Observed::Fresh(open_prs.iter().rev().cloned().collect());
            prop_assert_eq!(&repairs, &world.repairs());

            let mut branches = BTreeMap::new();
            for pr in &open_prs {
                let Ok(fingerprint) = &repairs[&pr.number] else { continue };
                prop_assert_eq!(pr.origin, PullRequestOrigin::SameRepository);
                let branch = branches.entry(fingerprint.as_fingerprint().to_string()).or_insert(&pr.head_ref);
                prop_assert_eq!(*branch, &pr.head_ref);
            }
        }
    }
}
