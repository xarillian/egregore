//! Harness slots: which daemon agents hold one, which wait on something outside their control, and the grant a
//! message needs before it wakes an idle agent.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use crate::daemon::implementing_agent::{ImplementingAgent, innermost_checkout};
use crate::daemon::world::{HARNESS_LABEL, REPO_LABEL, STAGE_LABEL, WorldView};
use crate::daemon::{ActiveHarnessState, full_project_limit, harness_hold, select_repair_harness};
use crate::ports::{AgentStage, HeadCi, OpenPullRequest, RepoId, TerminalInfo};

/// Harness slots and per-project runs held now, updated as a reconciler grants slots and plans launches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slots {
    pub(crate) harnesses: Vec<ActiveHarnessState>,
    pub(crate) repo_counts: BTreeMap<RepoId, usize>,
}

impl Slots {
    /// Counts the slots that the agents in `world` hold.
    #[must_use]
    pub fn from_world(world: &WorldView<'_>) -> Self {
        let harnesses = world
            .config
            .harnesses
            .iter()
            .map(|pool| ActiveHarnessState {
                name: pool.name.clone(),
                busy_slots: holders(world, &pool.name).count(),
                cooldown_active: world.is_harness_cooling(&pool.name),
            })
            .collect();
        Self { harnesses, repo_counts: world.active_runs_by_repo() }
    }

    /// Gives `terminal` a slot on its own harness before the daemon messages it.
    ///
    /// A terminal the daemon did not launch, or one whose harness has left the config, takes no slot and is always
    /// granted.
    ///
    /// # Errors
    ///
    /// Returns why the message has to wait: the project already runs its `max_concurrent`, or the harness is full or
    /// cooling down. Nothing is taken then.
    pub fn grant(&mut self, world: &WorldView<'_>, terminal: &TerminalInfo) -> Result<(), HoldReason> {
        let Some(pool) =
            terminal.labels.get(HARNESS_LABEL).and_then(|h| world.config.harnesses.iter().find(|p| &p.name == h))
        else {
            return Ok(());
        };
        let repo = terminal.labels.get(REPO_LABEL).and_then(|slug| RepoId::parse(slug).ok());
        if let Some(limit) = repo.as_ref().and_then(|repo| full_project_limit(world.config, &self.repo_counts, repo)) {
            return Err(HoldReason::ProjectFull { limit });
        }
        if let Some(reason) = harness_hold(world.config, &self.harnesses, pool, world.snapshot.current_hour) {
            return Err(reason);
        }
        self.take_harness_slot(&pool.name);
        if let Some(repo) = &repo {
            self.count_run(repo);
        }
        Ok(())
    }

    /// Decides how work on `branch` reaches its implementing agent: a message to a ready agent granted a slot, a held
    /// message when it gets none, a launch in the branch's checkout on a free repair harness when no agent is alive, or
    /// nothing while the agent is busy.
    pub(crate) fn hand_over_on_branch(
        &mut self,
        world: &WorldView<'_>,
        repo: &RepoId,
        branch: &str,
    ) -> Option<BranchHandover> {
        match world.implementing_agent(repo, branch)? {
            ImplementingAgent::Ready(terminal) => Some(match self.grant(world, terminal) {
                Ok(()) => BranchHandover::Message(terminal.address.clone()),
                Err(reason) => BranchHandover::Hold(terminal.address.clone(), reason),
            }),
            ImplementingAgent::Absent => {
                let checkout = world.checkout_for_branch(repo, branch)?.path.clone();
                let (harness, model, effort) = self.take_repair_harness(world, repo)?;
                Some(BranchHandover::Launch(checkout, harness, model, effort))
            }
            ImplementingAgent::Busy => None,
        }
    }

    /// Picks the harness a repair-style launch in `repo` runs on, and holds one of its slots.
    pub(crate) fn take_repair_harness(
        &mut self,
        world: &WorldView<'_>,
        repo: &RepoId,
    ) -> Option<(String, String, String)> {
        let picked =
            select_repair_harness(world.config, &self.harnesses, &self.repo_counts, repo, world.snapshot.current_hour)?;
        self.occupy(&picked.0, repo);
        Some(picked)
    }

    /// Holds a slot on `harness` and a run in `repo` for an agent this pass plans to launch.
    pub(crate) fn occupy(&mut self, harness: &str, repo: &RepoId) {
        self.take_harness_slot(harness);
        self.count_run(repo);
    }

    fn take_harness_slot(&mut self, harness: &str) {
        if let Some(state) = self.harnesses.iter_mut().find(|state| state.name == harness) {
            state.busy_slots += 1;
        }
    }

    fn count_run(&mut self, repo: &RepoId) {
        *self.repo_counts.entry(repo.clone()).or_insert(0) += 1;
    }
}

/// How work on a branch reaches its implementing agent.
pub(crate) enum BranchHandover {
    /// Message the ready agent in this terminal, which now holds a slot.
    Message(String),
    /// Hold the message for the ready agent in this terminal, which got no slot.
    Hold(String, HoldReason),
    /// Launch an agent in this checkout on this harness, model, and effort.
    Launch(PathBuf, String, String, String),
}

/// Why a message to an idle agent waits for a later pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldReason {
    HarnessFull { harness: String, held: usize, limit: usize },
    HarnessCooling { harness: String },
    ProjectFull { limit: usize },
}

impl fmt::Display for HoldReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HarnessFull { harness, held, limit } => write!(f, "no free {harness} slot ({held} of {limit} held)"),
            Self::HarnessCooling { harness } => write!(f, "{harness} is cooling down after a rate limit"),
            Self::ProjectFull { limit } => write!(f, "project already runs its max_concurrent of {limit}"),
        }
    }
}

/// What an idle implementing or repair agent with an open pull request waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitingOn {
    Ci,
    ReviewTriage,
    Maintainer,
}

impl fmt::Display for WaitingOn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ci => "CI",
            Self::ReviewTriage => "review triage",
            Self::Maintainer => "the maintainer",
        })
    }
}

/// Returns what `terminal` waits on, or `None` unless it is an idle or done implementing or repair agent whose branch
/// has an open pull request.
///
/// Failed CI with repair attempts left counts as waiting on CI, because the daemon's repair follows once the failure
/// settles.
#[must_use]
pub fn waiting_on(world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<WaitingOn> {
    let label = |key: &str| terminal.labels.get(key).map(String::as_str);
    label(HARNESS_LABEL)?;
    let pursues_a_pull_request =
        [AgentStage::Implement, AgentStage::Repair].iter().any(|stage| label(STAGE_LABEL) == Some(stage.as_str()));
    if !pursues_a_pull_request || !matches!(terminal.status_state.as_str(), "idle" | "done") {
        return None;
    }
    let repo = RepoId::parse(label(REPO_LABEL)?).ok()?;
    let checkouts = world.active_checkouts(&repo)?;
    let branch = &innermost_checkout(&terminal.cwd, &checkouts)?.branch;
    let project = world.snapshot.projects.iter().find(|project| project.repo == repo)?;
    let pr = project.open_prs.as_ref()?.iter().find(|pr| &pr.head_ref == branch)?;
    Some(classify(world, &repo, pr))
}

fn classify(world: &WorldView<'_>, repo: &RepoId, pr: &OpenPullRequest) -> WaitingOn {
    match &pr.ci {
        HeadCi::Unfinished => WaitingOn::Ci,
        HeadCi::Failed(_)
            if world.ci_repair_attempts(repo, pr.number, &pr.head_sha) < world.config.max_ci_repair_attempts =>
        {
            WaitingOn::Ci
        }
        HeadCi::Failed(_) => WaitingOn::Maintainer,
        HeadCi::Passed | HeadCi::Other(_) => match &pr.review_triage {
            None => WaitingOn::ReviewTriage,
            Some(verdict) if verdict.state == "pending" => WaitingOn::ReviewTriage,
            Some(_) => WaitingOn::Maintainer,
        },
    }
}

/// One configured harness's slot limit at this hour, the agents holding its slots, and whether it cools down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessSlots {
    pub harness: String,
    pub limit: usize,
    /// Terminal addresses of the agents holding a slot.
    pub holders: Vec<String>,
    pub cooling: bool,
}

/// Returns the slots of every configured harness, in config order.
#[must_use]
pub fn harness_slots(world: &WorldView<'_>) -> Vec<HarnessSlots> {
    world
        .config
        .harnesses
        .iter()
        .map(|pool| HarnessSlots {
            harness: pool.name.clone(),
            limit: pool.slot_limit(world.config.schedule, world.snapshot.current_hour),
            holders: holders(world, &pool.name).map(|t| t.address.clone()).collect(),
            cooling: world.is_harness_cooling(&pool.name),
        })
        .collect()
}

fn holders<'w, 'a>(world: &'w WorldView<'a>, harness: &'w str) -> impl Iterator<Item = &'a TerminalInfo> + 'w {
    world
        .active_terminals()
        .filter(move |t| world.holds_slot(t) && t.labels.get(HARNESS_LABEL).is_some_and(|h| h == harness))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{HarnessSlots, HoldReason, Slots, WaitingOn, harness_slots, waiting_on};
    use crate::config::{AutoMergeMode, ForgeKind, TrackerKind};
    use crate::daemon::DaemonConfig;
    use crate::daemon::world::{
        HARNESS_LABEL, LedgerSnapshot, Observed, PassOverlay, ProjectWorld, REPO_LABEL, STAGE_LABEL, WorldDiff,
        WorldSnapshot, WorldView,
    };
    use crate::ports::Mergeability;
    use crate::ports::{
        Checkout, CiFailure, HeadCi, OpenPullRequest, RepoId, StatusVerdict, TerminalActivity, TerminalInfo,
    };

    const BRANCH: &str = "egregore/issue-5";
    const WORKTREE: &str = "/repo/.agents/worktrees/issue-5";

    fn green() -> RepoId {
        RepoId::parse("acme/green").expect("repo")
    }

    fn config(slots: usize) -> DaemonConfig {
        DaemonConfig::parse(&format!(
            "max_ci_repair_attempts = 2\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = {slots}\n\
             nighttime_slots = {slots}\n"
        ))
        .expect("config")
    }

    fn agent(address: &str, stage: &str, status: &str) -> TerminalInfo {
        TerminalInfo {
            address: address.to_owned(),
            name: None,
            cwd: PathBuf::from(WORKTREE),
            status_state: status.to_owned(),
            labels: BTreeMap::from([
                (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                (REPO_LABEL.to_owned(), green().to_string()),
                (STAGE_LABEL.to_owned(), stage.to_owned()),
            ]),
            activity: TerminalActivity::default(),
        }
    }

    fn on_harness(address: &str, harness: Option<&str>, status: &str) -> TerminalInfo {
        let mut terminal = agent(address, "implement", status);
        terminal.labels.remove(HARNESS_LABEL);
        if let Some(harness) = harness {
            terminal.labels.insert(HARNESS_LABEL.to_owned(), harness.to_owned());
        }
        terminal
    }

    fn pull_request(ci: HeadCi, triage: Option<&str>) -> OpenPullRequest {
        OpenPullRequest {
            number: 50,
            title: "Fix 5".to_owned(),
            head_sha: "sha-50".to_owned(),
            head_ref: BRANCH.to_owned(),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci,
            review_triage: triage.map(|state| StatusVerdict {
                state: state.to_owned(),
                description: String::new(),
                creator: Some("github-actions[bot]".to_owned()),
            }),
            body: String::new(),
            label_actors: Vec::new(),
            mergeable: Mergeability::Clean,
            unresolved_threads: false,
        }
    }

    fn failed() -> HeadCi {
        HeadCi::Failed(CiFailure {
            workflow_name: "CI".to_owned(),
            run_url: String::new(),
            failed_at_epoch_secs: 100,
            has_newer_run: false,
        })
    }

    /// One project, its live terminals, and the ledger, as a pass sees them.
    struct World {
        config: DaemonConfig,
        snapshot: WorldSnapshot,
        diff: WorldDiff,
        ledger: LedgerSnapshot,
        overlay: PassOverlay,
    }

    impl World {
        fn new(config: DaemonConfig, open_prs: Vec<OpenPullRequest>, terminals: Vec<TerminalInfo>) -> Self {
            let project = ProjectWorld {
                repo: green(),
                spec_enabled: false,
                auto_merge: AutoMergeMode::Off,
                default_branch: "main".to_owned(),
                forge: ForgeKind::GitHub,
                tracker: TrackerKind::GitHub,
                maintainer: "acme".to_owned(),
                default_branch_failure: Observed::Fresh(None),
                issues: Observed::Fresh(Vec::new()),
                closed_issues: Observed::Fresh(Vec::new()),
                open_prs: Observed::Fresh(open_prs),
                closed_prs: Observed::Fresh(Vec::new()),
                worktrees: Observed::Fresh(Vec::new()),
                checkouts: Observed::Fresh(vec![Checkout {
                    path: PathBuf::from(WORKTREE),
                    branch: BRANCH.to_owned(),
                    head: "h".to_owned(),
                }]),
                comments: Observed::Fresh(Vec::new()),
                stacked_prs: Observed::Skipped,
                merge_state: Observed::Skipped,
                failed_runs: Observed::Skipped,
            };
            Self {
                config,
                snapshot: WorldSnapshot { projects: vec![project], terminals, current_hour: 14, now_epoch_secs: 1_000 },
                diff: WorldDiff::default(),
                ledger: LedgerSnapshot::default(),
                overlay: PassOverlay::default(),
            }
        }

        fn view(&self) -> WorldView<'_> {
            WorldView {
                config: &self.config,
                snapshot: &self.snapshot,
                diff: &self.diff,
                ledger: &self.ledger,
                overlay: &self.overlay,
            }
        }

        fn terminal(&self, address: &str) -> &TerminalInfo {
            self.snapshot.terminals.iter().find(|t| t.address == address).expect("terminal")
        }

        fn waiting_on(&self, address: &str) -> Option<WaitingOn> {
            waiting_on(&self.view(), self.terminal(address))
        }
    }

    #[test]
    fn a_grant_takes_the_last_free_slot_and_the_next_one_is_held() {
        let world = World::new(
            config(2),
            Vec::new(),
            vec![agent("t1", "implement", "working"), agent("t2", "implement", "idle"), agent("t3", "repair", "done")],
        );
        let mut slots = Slots::from_world(&world.view());

        let last = slots.grant(&world.view(), world.terminal("t2"));
        let over = slots.grant(&world.view(), world.terminal("t3"));

        assert_eq!(last, Ok(()));
        assert_eq!(over, Err(HoldReason::HarnessFull { harness: "claude".to_owned(), held: 2, limit: 2 }));
    }

    #[test]
    fn a_terminal_outside_the_daemon_or_on_a_harness_gone_from_the_config_is_granted_without_a_slot() {
        let world = World::new(
            config(1),
            Vec::new(),
            vec![
                on_harness("t-shell", None, "idle"),
                on_harness("t-codex", Some("codex"), "idle"),
                agent("t1", "implement", "idle"),
                agent("t2", "implement", "idle"),
            ],
        );
        let mut slots = Slots::from_world(&world.view());

        assert_eq!(slots.grant(&world.view(), world.terminal("t-shell")), Ok(()));
        assert_eq!(slots.grant(&world.view(), world.terminal("t-codex")), Ok(()));
        assert_eq!(slots.grant(&world.view(), world.terminal("t1")), Ok(()), "the free slot is still free");
        assert!(slots.grant(&world.view(), world.terminal("t2")).is_err());
    }

    #[test]
    fn a_cooling_harness_holds_the_message_whatever_its_free_slots() {
        let mut world = World::new(config(3), Vec::new(), vec![agent("t1", "implement", "idle")]);
        world.ledger.cooling_harnesses.insert("claude".to_owned());
        let mut slots = Slots::from_world(&world.view());

        let held = slots.grant(&world.view(), world.terminal("t1"));

        assert_eq!(held, Err(HoldReason::HarnessCooling { harness: "claude".to_owned() }));
    }

    #[test]
    fn a_project_at_its_max_concurrent_holds_the_message_even_with_a_free_harness_slot() {
        let mut cfg = config(3);
        cfg.projects =
            DaemonConfig::parse("[[projects]]\nrepo = \"acme/green\"\npath = \"/repo\"\nmax_concurrent = 1\n")
                .expect("projects")
                .projects;
        let world =
            World::new(cfg, Vec::new(), vec![agent("t1", "implement", "working"), agent("t2", "implement", "idle")]);
        let mut slots = Slots::from_world(&world.view());

        let held = slots.grant(&world.view(), world.terminal("t2"));

        assert_eq!(held, Err(HoldReason::ProjectFull { limit: 1 }));
    }

    #[test]
    fn hold_reasons_read_as_why_the_message_waits() {
        let full = HoldReason::HarnessFull { harness: "claude".to_owned(), held: 2, limit: 2 };
        let cooling = HoldReason::HarnessCooling { harness: "claude".to_owned() };
        let project = HoldReason::ProjectFull { limit: 1 };

        assert_eq!(full.to_string(), "no free claude slot (2 of 2 held)");
        assert_eq!(cooling.to_string(), "claude is cooling down after a rate limit");
        assert_eq!(project.to_string(), "project already runs its max_concurrent of 1");
    }

    #[test]
    fn an_idle_agent_whose_pull_request_runs_ci_waits_on_ci() {
        let world =
            World::new(config(1), vec![pull_request(HeadCi::Unfinished, None)], vec![agent("t5", "implement", "idle")]);

        assert_eq!(world.waiting_on("t5"), Some(WaitingOn::Ci));
    }

    #[test]
    fn failed_ci_waits_on_the_daemons_repair_until_the_attempts_run_out() {
        let mut world = World::new(config(1), vec![pull_request(failed(), None)], vec![agent("t5", "repair", "done")]);
        assert_eq!(world.waiting_on("t5"), Some(WaitingOn::Ci));

        world.ledger.ci_repair_attempts.insert((green(), 50, "sha-50".to_owned()), 2);

        assert_eq!(world.waiting_on("t5"), Some(WaitingOn::Maintainer));
    }

    #[test]
    fn passing_ci_waits_on_review_triage_until_its_verdict_is_final_and_then_on_the_maintainer() {
        let verdict = |triage| {
            World::new(config(1), vec![pull_request(HeadCi::Passed, triage)], vec![agent("t5", "implement", "idle")])
                .waiting_on("t5")
        };

        assert_eq!(verdict(None), Some(WaitingOn::ReviewTriage));
        assert_eq!(verdict(Some("pending")), Some(WaitingOn::ReviewTriage));
        assert_eq!(verdict(Some("failure")), Some(WaitingOn::Maintainer));
        assert_eq!(verdict(Some("success")), Some(WaitingOn::Maintainer));
    }

    #[test]
    fn a_working_agent_a_spec_agent_and_an_agent_without_an_open_pull_request_wait_on_nothing() {
        let with_pr = World::new(
            config(1),
            vec![pull_request(HeadCi::Unfinished, None)],
            vec![
                agent("t-working", "implement", "working"),
                agent("t-spec", "spec", "done"),
                on_harness("t-hand", None, "idle"),
            ],
        );
        let without_pr = World::new(config(1), Vec::new(), vec![agent("t5", "implement", "idle")]);

        assert_eq!(with_pr.waiting_on("t-working"), None);
        assert_eq!(with_pr.waiting_on("t-spec"), None);
        assert_eq!(
            with_pr.waiting_on("t-hand"),
            None,
            "an agent outside the daemon waits on nothing the daemon tracks"
        );
        assert_eq!(without_pr.waiting_on("t5"), None);
    }

    #[test]
    fn what_an_agent_waits_on_reads_as_a_noun() {
        let named: Vec<String> =
            [WaitingOn::Ci, WaitingOn::ReviewTriage, WaitingOn::Maintainer].iter().map(ToString::to_string).collect();

        assert_eq!(named, ["CI", "review triage", "the maintainer"]);
    }

    #[test]
    fn harness_slots_name_the_working_and_messaged_agents_and_a_cooldown() {
        let mut world = World::new(
            config(2),
            Vec::new(),
            vec![
                agent("t1", "implement", "working"),
                agent("t2", "implement", "idle"),
                agent("t3", "repair", "done"),
                on_harness("t-codex", Some("codex"), "working"),
            ],
        );
        world.overlay.message_terminal("t3");
        world.ledger.cooling_harnesses.insert("claude".to_owned());

        let slots = harness_slots(&world.view());

        assert_eq!(
            slots,
            [HarnessSlots {
                harness: "claude".to_owned(),
                limit: 2,
                holders: vec!["t1".to_owned(), "t3".to_owned()],
                cooling: true,
            }]
        );
    }
}
