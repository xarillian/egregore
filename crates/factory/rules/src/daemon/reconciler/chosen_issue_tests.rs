//! What dispatch and the offers do with the issues that the operator added or started.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use egregore_contracts::issue_control::{IssueTriageGate, SlotGate};

use super::{Dispatch, IssueTriage, OfferAdded, Reconciler, StageGuard, forecast_dispatch};
use crate::config::{ForgeKind, TrackerKind};
use crate::daemon::effect::{Effect, Intent, LaunchIntent, MessagePurpose};
use crate::daemon::merge_queue::BranchUpdateNotice;
use crate::daemon::overrule::is_overruled;
use crate::daemon::work_state::{Condition, state_of};
use crate::daemon::world::testing::{empty_project, queued_issue};
use crate::daemon::world::{
    HARNESS_LABEL, ISSUE_LABEL, LedgerSnapshot, Observed, PassOverlay, ProjectWorld, REPO_LABEL, WorldDiff,
    WorldSnapshot, WorldView,
};
use crate::daemon::{DaemonConfig, QueuedIssue, Stage};
use crate::ports::{
    ChosenIssue, ChosenIssues, IssueAction, IssueChange, IssueChangeState, IssueChoice, IssueId, OpenIssueQuestion,
    RepoId, StartChoice, TerminalActivity, TerminalInfo,
};

const NOW: u64 = 1_000;
const ADDED_AT: u64 = 900;
const PLAIN: StartChoice = StartChoice { triage: IssueTriageGate::Respected, slots: SlotGate::Respected, at: ADDED_AT };
const SKIP_TRIAGE: StartChoice = StartChoice { triage: IssueTriageGate::Skipped, ..PLAIN };
const SKIP_SLOTS: StartChoice = StartChoice { slots: SlotGate::Skipped, ..PLAIN };

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn issue(number: u64, stage: Stage) -> QueuedIssue {
    queued_issue(repo(), IssueId::GitHub(number), stage)
}

fn working_agent() -> TerminalInfo {
    TerminalInfo {
        address: "busy".to_owned(),
        name: None,
        cwd: PathBuf::from("/repo/.agents/worktrees/issue-1"),
        status_state: "working".to_owned(),
        labels: BTreeMap::from([
            (HARNESS_LABEL.to_owned(), "claude".to_owned()),
            (REPO_LABEL.to_owned(), repo().to_string()),
        ]),
        activity: TerminalActivity::default(),
    }
}

/// One project whose harness has one slot, and what the operator chose about its issues.
struct World {
    config: DaemonConfig,
    snapshot: WorldSnapshot,
    ledger: LedgerSnapshot,
}

impl World {
    fn new(issues: Vec<QueuedIssue>) -> Self {
        let project =
            ProjectWorld { tracker: TrackerKind::GitLab, issues: Observed::Fresh(issues), ..empty_project(repo()) };
        let config = "[projects.\"acme/app\"]\npath = \"/repo\"\nmax_concurrent = 1\n\n\
                      [harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"sonnet\"\n";
        Self {
            config: DaemonConfig::parse(config).expect("config"),
            snapshot: WorldSnapshot {
                projects: vec![project],
                terminals: Vec::new(),
                current_hour: 14,
                now_epoch_secs: NOW,
            },
            ledger: LedgerSnapshot::default(),
        }
    }

    fn change(mut self, change: impl FnOnce(&mut Self)) -> Self {
        change(&mut self);
        self
    }

    fn choose(self, number: u64, action: IssueAction) -> Self {
        let chosen = ChosenIssue { choice: IssueChoice::default().after(action, ADDED_AT), change: None };
        self.change(|world| drop(world.ledger.issue_choices.insert((repo(), IssueId::GitHub(number)), chosen)))
    }

    fn start(self, number: u64, start: StartChoice) -> Self {
        self.choose(number, IssueAction::Start(start))
    }

    fn see<T>(&self, look: impl FnOnce(&WorldView<'_>) -> T) -> T {
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        look(&WorldView {
            config: &self.config,
            snapshot: &self.snapshot,
            diff: &diff,
            ledger: &self.ledger,
            overlay: &overlay,
        })
    }

    fn run(&self, reconciler: &dyn Reconciler) -> Vec<Intent> {
        self.see(|view| reconciler.reconcile(view))
    }

    /// Returns the issues that dispatch launches an agent for, in order.
    fn launched(&self) -> Vec<IssueId> {
        let launched = self.run(&Dispatch).into_iter().filter_map(|intent| {
            let Effect::LaunchAgent(launch) = intent.effect else { return None };
            let LaunchIntent::Implement(plan) = *launch else {
                panic!("expected an implementing agent, got {launch:?}")
            };
            Some(plan.issue.issue_id)
        });
        launched.collect()
    }

    fn conditions(&self, number: u64) -> Vec<Condition> {
        self.see(|view| state_of(view, &repo(), &IssueId::GitHub(number)).expect("state").conditions)
    }
}

fn ids<const N: usize>(numbers: [u64; N]) -> [IssueId; N] {
    numbers.map(IssueId::GitHub)
}

#[test]
fn a_started_issue_launches_before_an_older_one_and_leaves_it_waiting_for_the_slot() {
    // Setup
    let older = QueuedIssue { created_at: "2026-12-01T00:00:00Z".to_owned(), ..issue(5, Stage::Ready) };
    let world = World::new(vec![older, issue(7, Stage::Ready)]);

    // Execute
    let before = world.launched();
    let world = world.start(7, PLAIN);

    // Assert
    assert_eq!(before, ids([5]));
    assert_eq!(world.launched(), ids([7]));
    assert!(matches!(world.conditions(5)[..], [Condition::ProjectFull { .. }]));
    assert_eq!(world.conditions(7), [Condition::Starting { until: None }]);
}

#[test]
fn a_start_that_skips_nothing_waits_for_whatever_else_holds_the_issue() {
    // Setup
    let started = |issue| World::new(vec![issue]).start(7, PLAIN);
    let blocked = QueuedIssue { open_blockers: vec!["#4".to_owned()], ..issue(7, Stage::Ready) };
    let waiting = [
        started(blocked),
        started(issue(7, Stage::Ready)).change(|world| world.snapshot.terminals.push(working_agent())),
        started(issue(7, Stage::UnderSpecified)),
        started(issue(7, Stage::Triage)),
    ];

    // Execute
    let seen = waiting.map(|world| (world.launched(), world.conditions(7)));

    // Assert
    let expected = [
        Condition::OpenBlockers(vec!["#4".to_owned()]),
        Condition::ProjectFull { limit: 1 },
        Condition::NotReady { stage: Stage::UnderSpecified },
        Condition::NotReady { stage: Stage::Triage },
    ];
    assert_eq!(seen, expected.map(|condition| (Vec::new(), vec![condition])));
}

#[test]
fn a_start_that_skips_triage_launches_an_issue_at_any_stage_before_its_claim() {
    // Setup
    let started = |issue| World::new(vec![issue]).start(7, SKIP_TRIAGE);
    let untrusted = QueuedIssue { stage_actor: Some("mallory".to_owned()), ..issue(7, Stage::Ready) };
    let question = OpenIssueQuestion { thread: "thr-1".to_owned(), repo: repo().to_string(), issue: "#7".to_owned() };
    let worlds = [
        started(issue(7, Stage::Triage)),
        started(issue(7, Stage::UnderSpecified)),
        started(issue(7, Stage::Ready)),
        started(untrusted),
        started(issue(7, Stage::Triage)).change(|world| world.ledger.issue_questions.push(question)),
        started(issue(7, Stage::Triage)).change(|world| {
            world.snapshot.projects[0].unstaged = BTreeSet::from(ids([7]));
        }),
    ];

    // Execute
    let launched = worlds.each_ref().map(World::launched);
    let touched = worlds.each_ref().map(|world| {
        let others: [&dyn Reconciler; 3] = [&StageGuard, &IssueTriage, &OfferAdded];
        others.map(|reconciler| world.run(reconciler).len())
    });
    let claimed = started(issue(7, Stage::InProgress)).launched();

    // Assert
    assert_eq!(launched, [(); 6].map(|()| ids([7]).to_vec()));
    assert_eq!(touched, [[0; 3]; 6]);
    assert_eq!(claimed, []);
}

#[test]
fn a_start_that_skips_slots_passes_a_full_harness_and_project_and_stops_at_every_other_hold() {
    // Setup
    let full = |issue| {
        World::new(vec![issue]).start(7, SKIP_SLOTS).change(|world| world.snapshot.terminals.push(working_agent()))
    };
    let ready = || full(issue(7, Stage::Ready));
    let blocked = QueuedIssue { open_blockers: vec!["#4".to_owned()], ..issue(7, Stage::Ready) };
    let held = [
        ready().change(|world| world.ledger.cooling_harnesses = BTreeMap::from([("claude".to_owned(), 5_000)])),
        ready().change(|world| {
            world.ledger.cooling_models.insert(("claude".to_owned(), "sonnet".to_owned()), 5_000);
        }),
        ready().change(|world| world.ledger.memory_limit_since = Some(NOW)),
        ready().change(|world| {
            world.snapshot.projects[0].default_branch_failure = Observed::Fresh(Some("https://ci".to_owned()));
        }),
        full(blocked),
    ];

    // Execute
    let launched = ready().launched();
    let kept = held.map(|world| (world.launched(), world.conditions(7).len()));

    // Assert
    assert_eq!(launched, ids([7]));
    assert_eq!(kept, [(); 5].map(|()| (Vec::new(), 1)));
}

#[test]
fn an_added_issue_is_offered_to_triage_once_for_each_time_that_the_operator_adds_it() {
    // Setup
    let added = |issue| World::new(vec![issue]).choose(7, IssueAction::AddToQueue);
    let unstaged = |world: World| world.change(|world| world.snapshot.projects[0].unstaged = BTreeSet::from(ids([7])));
    let undoable = |world: &mut World| {
        let chosen = world.ledger.issue_choices.get_mut(&(repo(), IssueId::GitHub(7))).expect("choice");
        chosen.change = Some(IssueChange {
            id: 1,
            repo: repo(),
            issue: IssueId::GitHub(7),
            action: IssueAction::AddToQueue,
            before: IssueChoice::default(),
            undo_until_ms: (NOW + 5) * 1_000,
            undo_ms: 10_000,
            state: IssueChangeState::Applied,
        });
    };
    let offered = [
        unstaged(added(issue(7, Stage::Triage))),
        added(issue(7, Stage::UnderSpecified)),
        World::new(vec![issue(7, Stage::UnderSpecified)]).start(7, PLAIN),
    ];
    let left = [
        added(issue(7, Stage::Triage)),
        unstaged(added(issue(7, Stage::Triage))).change(undoable),
        World::new(vec![issue(7, Stage::UnderSpecified)]),
    ];

    // Execute
    let offers = offered.map(|world| world.run(&OfferAdded));
    let none = left.each_ref().map(|world| world.run(&OfferAdded).len());

    // Assert
    let offer = Intent::offer_issue(repo(), IssueId::GitHub(7), ADDED_AT);
    assert_eq!(offers, [(); 3].map(|()| vec![offer.clone()]));
    assert_eq!(none, [0; 3]);
    let [_, just_added, _] = left;
    assert_eq!(just_added.conditions(7), [Condition::JustAdded { until: NOW + 5 }]);
    assert!(just_added.see(|view| forecast_dispatch(view).dispatched.is_empty()));
}

#[test]
fn a_claim_ends_the_offers_of_an_added_issue_and_keeps_it_in_the_queue() {
    // Setup
    let start = IssueChoice::default().after(IssueAction::Start(SKIP_TRIAGE), ADDED_AT);

    // Execute
    let claimed = start.claimed();

    // Assert
    assert_eq!((claimed.is_added(), claimed.added_at()), (true, None));
}

#[test]
fn a_choice_overrules_only_what_the_pass_planned_for_its_own_issue() {
    // Setup
    let planned = World::new(vec![issue(5, Stage::Ready), issue(7, Stage::Ready)]).choose(5, IssueAction::Hold);
    let intents = [5, 7].map(|number| Intent::offer_issue(repo(), IssueId::GitHub(number), ADDED_AT));
    let removed = World::new(Vec::new()).choose(5, IssueAction::Hold).choose(7, IssueAction::RemoveFromQueue);
    let overruled = |chosen_now: &ChosenIssues| {
        planned.see(|view| intents.each_ref().map(|intent| is_overruled(view, chosen_now, &BTreeMap::new(), intent)))
    };

    // Execute
    let unchanged = overruled(&planned.ledger.issue_choices);
    let changed = overruled(&removed.ledger.issue_choices);

    // Assert
    assert_eq!(unchanged, [false, false]);
    assert_eq!(changed, [false, true]);
}

#[test]
fn a_pause_during_a_pass_overrules_the_message_to_its_own_agent_and_to_no_other() {
    // Setup
    let agent_on = |number: u64| {
        let mut agent = TerminalInfo { address: format!("t-{number}"), ..working_agent() };
        agent.labels.insert(ISSUE_LABEL.to_owned(), number.to_string());
        agent
    };
    let planned = World::new(Vec::new()).change(|world| {
        world.snapshot.projects[0].tracker = TrackerKind::GitHub;
        world.snapshot.terminals = vec![agent_on(5), agent_on(7)];
    });
    let messages = [5, 7].map(|number| {
        let notice = BranchUpdateNotice {
            repo: repo(),
            forge: ForgeKind::GitHub,
            pr_number: number,
            head_ref: format!("issue-{number}"),
            default_branch: "main".to_owned(),
            old_head_sha: "a1".to_owned(),
            new_head_sha: "b2".to_owned(),
        };
        Intent::message_agent(MessagePurpose::BranchUpdated(Box::new(notice)), format!("t-{number}"))
    });
    let paused = World::new(Vec::new()).choose(7, IssueAction::Pause).ledger.issue_choices;

    // Execute
    let overruled =
        planned.see(|view| messages.each_ref().map(|message| is_overruled(view, &paused, &BTreeMap::new(), message)));

    // Assert
    assert_eq!(overruled, [false, true]);
}

#[test]
fn skipping_triage_or_just_adding_during_a_pass_overrules_reverting_the_ready_stage() {
    // Setup
    let planned = World::new(vec![issue(5, Stage::Ready), issue(7, Stage::Ready), issue(9, Stage::Ready)]);
    let revert = |number| {
        Intent::revert_ready_stage(repo(), IssueId::GitHub(number), "guest".to_owned(), Stage::Triage, "revert".into())
    };
    let intents = [revert(5), revert(7), revert(9)];
    let chosen_now = World::new(Vec::new())
        .start(5, SKIP_TRIAGE)
        .choose(7, IssueAction::AddToQueue)
        .change(|world| {
            let chosen = world.ledger.issue_choices.get_mut(&(repo(), IssueId::GitHub(7))).expect("added");
            chosen.change = Some(IssueChange {
                id: 1,
                repo: repo(),
                issue: IssueId::GitHub(7),
                action: IssueAction::AddToQueue,
                before: IssueChoice::default(),
                undo_until_ms: (NOW + 5) * 1_000,
                undo_ms: 10_000,
                state: IssueChangeState::Applied,
            });
        })
        .choose(9, IssueAction::Hold)
        .ledger
        .issue_choices;

    // Execute
    let overruled =
        planned.see(|view| intents.each_ref().map(|intent| is_overruled(view, &chosen_now, &BTreeMap::new(), intent)));

    // Assert
    assert_eq!(overruled, [true, true, false]);
}
