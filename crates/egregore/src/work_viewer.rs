//! The `WorkViewer` capability: the work the daemon last read, with the spec, questions, and history of each issue.

use std::fs;
use std::path::{Path, PathBuf};

use capnp::capability::Rc;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::time::now_ms;
use egregore_contracts::wire::work::{
    write_issue, write_item, write_mention_name, write_merged, write_work_for_operator,
};
use egregore_contracts::wire::{list_len, write_list};
use egregore_contracts::work::{
    Dismissal, MentionKind, MentionName, MergedPullRequest, WorkAnswer, WorkChange, WorkForOperator, WorkItem,
    WorkQuestion, WorkReactionKind, WorkReactionUndo, WorkReactions, WorkSpec, WorkStepChange,
};
use egregore_contracts::{AEON_TERMINAL_NAME, Error, Result, SpecReview};
use egregore_divining_domain::{Question, SpecRecord, WorkReaction};
use egregore_divining_server::StoreHandle;
use egregore_factory_ledger::StateReader;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::persistent::ArchonConfig;
use egregore_factory_rules::ports::{Change, IssueId, RepoId};
use egregore_factory_workflows::work_registry::{FoundWork, WorkRegistry};
use egregore_swarm_core::InMemorySwarmState;

use crate::archon_session::expand_tilde_path;
use crate::live_machine::Live;

/// How many changes [`WorkItem::history`] holds at most.
const HISTORY_LIMIT: u32 = 500;
/// How many pull requests one `merged` call returns at most.
const MERGED_LIMIT: u32 = 1000;

/// Where `WorkViewer` reads the work from.
#[derive(Clone)]
pub(crate) struct WorkSources {
    pub(crate) registry: WorkRegistry,
    /// Whether the daemon polls, is paused, or is stopped, which decides the conditions an issue has.
    pub(crate) state: InMemorySwarmState,
    pub(crate) divining: StoreHandle,
    pub(crate) db_path: PathBuf,
    /// Names the aeon and the archons.
    pub(crate) config: Live<DaemonConfig>,
    /// The home directory that a leading `~/` of a prompt file stands for.
    pub(crate) home: PathBuf,
}

/// Returns a `WorkViewer` that reads `sources`. Its `work` and `item` calls fail until the daemon has read its projects.
pub(crate) fn work_viewer_client(sources: WorkSources) -> fc::work_viewer::Client {
    capnp_rpc::new_client(WorkViewerServer { sources })
}

struct WorkViewerServer {
    sources: WorkSources,
}

impl fc::work_viewer::Server for WorkViewerServer {
    async fn work(
        self: Rc<Self>,
        _params: fc::work_viewer::WorkParams,
        mut results: fc::work_viewer::WorkResults,
    ) -> capnp::Result<()> {
        let polling = self.sources.state.polling_state()?;
        let issues = self.sources.registry.issues(polling).ok_or_else(not_read)?;
        write_list(results.get().init_issues(list_len(issues.len())), &issues, write_issue);
        Ok(())
    }

    async fn item(
        self: Rc<Self>,
        params: fc::work_viewer::ItemParams,
        mut results: fc::work_viewer::ItemResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_id()?.to_str()?;
        let polling = self.sources.state.polling_state()?;
        match self.sources.registry.find(id, polling).ok_or_else(not_read)? {
            Some(found) => {
                let item = self.sources.complete(found).await?;
                let mut result = results.get();
                result.set_found(true);
                write_item(result.init_item(), &item);
            }
            None => results.get().set_found(false),
        }
        Ok(())
    }

    async fn merged(
        self: Rc<Self>,
        params: fc::work_viewer::MergedParams,
        mut results: fc::work_viewer::MergedResults,
    ) -> capnp::Result<()> {
        let merged = self.sources.merged(params.get()?.get_limit().min(MERGED_LIMIT)).await?;
        write_list(results.get().init_pull_requests(list_len(merged.len())), &merged, write_merged);
        Ok(())
    }

    async fn mention_names(
        self: Rc<Self>,
        _params: fc::work_viewer::MentionNamesParams,
        mut results: fc::work_viewer::MentionNamesResults,
    ) -> capnp::Result<()> {
        let names = self.sources.mention_names().await?;
        write_list(results.get().init_names(list_len(names.len())), &names, write_mention_name);
        Ok(())
    }

    async fn for_operator(
        self: Rc<Self>,
        _params: fc::work_viewer::ForOperatorParams,
        mut results: fc::work_viewer::ForOperatorResults,
    ) -> capnp::Result<()> {
        let mut work = self.sources.registry.for_operator().ok_or_else(not_read)?;
        if work.is_empty() {
            results.get().init_work(0);
            return Ok(());
        }
        let reactions = self.sources.divining.work_reactions().await?;
        let now_ms = now_ms();
        for item in &mut work {
            item.reactions = reactions_to(item, &reactions, now_ms);
        }
        write_list(results.get().init_work(list_len(work.len())), &work, write_work_for_operator);
        Ok(())
    }
}

fn not_read() -> capnp::Error {
    capnp::Error::failed("the daemon has not read its projects yet".to_owned())
}

/// Returns the operator's reactions to `item` among `stored`, which is ordered from the oldest to the newest.
fn reactions_to(item: &WorkForOperator, stored: &[WorkReaction], now_ms: u64) -> WorkReactions {
    let to_item = || stored.iter().filter(|reaction| reaction.work == item.id);
    let dismissed =
        to_item().any(|reaction| reaction.kind == WorkReactionKind::Dismiss && reaction.revision == item.revision);
    let newest = to_item().rev().find(|reaction| reaction.undo_until_ms > now_ms);
    WorkReactions {
        pinned: to_item().any(|reaction| reaction.kind == WorkReactionKind::Pin),
        dismissal: if dismissed { Dismissal::Standing } else { Dismissal::None },
        undo: newest.map(|reaction| WorkReactionUndo {
            id: reaction.id,
            kind: reaction.kind,
            undo_until_ms: reaction.undo_until_ms,
            undo_ms: reaction.undo_ms,
        }),
    }
}

impl WorkSources {
    /// Returns the item of `found` with what the registry does not hold.
    async fn complete(&self, found: FoundWork) -> Result<WorkItem> {
        let FoundWork { repo, issue_id, issue: published, pull_request, agents } = found;
        let (project, issue) = (repo.to_string(), issue_id.to_string());
        let spec = self.spec(project.clone(), issue.clone()).await?;
        let questions = self.divining.questions_about(project, issue).await?.into_iter().map(work_question).collect();
        let (history, steps) = self.history(repo, issue_id).await?;
        Ok(WorkItem { issue: published, pull_request, agents, spec, questions, history, steps })
    }

    /// Returns the latest spec of the issue with the ruling on it.
    async fn spec(&self, project: String, issue: String) -> Result<Option<WorkSpec>> {
        let Some(spec) = self.divining.latest_spec(project, issue, None).await? else { return Ok(None) };
        let ruling = match self.divining.spec_review(spec.id.clone()).await? {
            SpecReview::Ruled(ruling) => Some(ruling),
            SpecReview::WithAeon | SpecReview::WithOperator => None,
        };
        let SpecRecord { revision, author_id: author, body: text, created_at, .. } = spec;
        Ok(Some(WorkSpec { revision, author, text, created_at, ruling }))
    }

    /// Returns the newest changes to the issue and every step it moved to.
    async fn history(&self, repo: RepoId, issue: IssueId) -> Result<(Vec<WorkChange>, Vec<WorkStepChange>)> {
        self.read_state(move |state| {
            let changes = state.changes_about(&repo, &issue, HISTORY_LIMIT)?;
            Ok((changes.into_iter().map(work_change).collect(), state.step_changes_about(&repo, &issue)?))
        })
        .await
    }

    async fn merged(&self, limit: u32) -> Result<Vec<MergedPullRequest>> {
        self.read_state(move |state| state.merged_pull_requests(limit)).await
    }

    /// Returns the aeon when the machine config has one, then the agents that run, then the archons in config order.
    async fn mention_names(&self) -> Result<Vec<MentionName>> {
        let (config, home) = (self.config.current(), self.home.clone());
        let aeon = config.aeon.as_ref().map(|_| MentionName {
            name: AEON_TERMINAL_NAME.to_owned(),
            kind: MentionKind::Aeon,
            about: "Watches every agent".to_owned(),
            project: None,
        });
        let archons = tokio::task::spawn_blocking(move || {
            config.archons.iter().map(|archon| archon_name(archon, &home)).collect::<Vec<_>>()
        });
        let archons = archons.await.map_err(|err| Error::Config(err.to_string()))?;
        Ok([Vec::from_iter(aeon), self.registry.mentionable_agents(), archons].concat())
    }

    /// Runs `read` on the database, on a thread that may block.
    async fn read_state<T: Send + 'static>(
        &self,
        read: impl FnOnce(&StateReader) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db_path = self.db_path.clone();
        let read = move || read(&StateReader::open(&db_path)?);
        tokio::task::spawn_blocking(read).await.map_err(|err| Error::Database(err.to_string()))?
    }
}

fn archon_name(archon: &ArchonConfig, home: &Path) -> MentionName {
    let prompt = archon.prompt_file.as_ref().and_then(|path| fs::read_to_string(expand_tilde_path(path, home)).ok());
    let about = prompt.as_deref().and_then(first_sentence_line).unwrap_or("No prompt yet");
    MentionName { name: archon.name.clone(), kind: MentionKind::Archon, about: about.to_owned(), project: None }
}

/// Returns the first line of `prompt` that is no heading and no list item.
fn first_sentence_line(prompt: &str) -> Option<&str> {
    let mut lines = prompt.lines().map(str::trim).filter(|line| !line.is_empty());
    lines.find(|line| !line.starts_with(|first: char| matches!(first, '#' | '-') || first.is_ascii_digit()))
}

fn work_question(asked: Question) -> WorkQuestion {
    WorkQuestion {
        id: asked.id,
        agent: asked.agent,
        question: asked.question,
        why: asked.why,
        thread: asked.thread_id,
        asked_at: asked.at,
        answer: asked.answer.map(|answer| WorkAnswer { by: answer.by, text: answer.text, at: answer.at }),
    }
}

fn work_change(Change { id, at, entry }: Change) -> WorkChange {
    WorkChange {
        id,
        at,
        subject: entry.subject,
        field: entry.field,
        old: entry.old,
        new: entry.new,
        reason: entry.reason,
    }
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::config::ReviewRuns;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use egregore_client::{
        rpc_mention_names, rpc_merged_pull_requests, rpc_work, rpc_work_for_operator, rpc_work_item,
    };
    use egregore_contracts::DaemonPollingState;
    use egregore_contracts::factory_capnp as fc;
    use egregore_contracts::work::{
        Dismissal, MentionKind, Step, WaitsOn, WorkIssue, WorkReactionKind, WorkReactions, WorkStepChange,
    };
    use egregore_contracts::{SpecRuling, SpecVerdict};
    use egregore_divining_domain::{NewQuestion, NewSpec};
    use egregore_divining_server::StoreHandle;
    use egregore_divining_store::DiviningStore;
    use egregore_factory_forge::github::GitHubAdapter;
    use egregore_factory_graph::{CallerViewers, GraphRegistry, spawn_factory_uds_server};
    use egregore_factory_ledger::SqliteLedger;
    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::daemon::QueuedIssue;
    use egregore_factory_rules::daemon::reconciler::forecast_dispatch;
    use egregore_factory_rules::daemon::work_state::work_states;
    use egregore_factory_rules::daemon::world::{
        LedgerSnapshot, LintRequirement, Observed, PassOverlay, ProjectWorld, WorldDiff, WorldSnapshot, WorldView,
    };
    use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
    use egregore_factory_rules::labels::Priority;
    use egregore_factory_rules::ports::{
        Approval, ChangeEntry, ClosedObservation, HeadCi, IssueId, Mergeability, OpenPullRequest, PullRequestEnding,
        PullRequestObservation, PullRequestOrigin, RepoId, Stage, StateStore as _, StatusSource, StatusVerdict,
        StepObservation,
    };
    use egregore_factory_workflows::daemon::ProjectHandle;
    use egregore_factory_workflows::operator_work::VerdictSource;
    use egregore_factory_workflows::work_registry::WorkRegistry;
    use egregore_ipc::rpc::connect_uds;
    use egregore_swarm_core::InMemorySwarmState;
    use egregore_test_support::temp_socket_dir;
    use jiff::tz::TimeZone;
    use tokio::task::LocalSet;

    use super::{WorkSources, work_viewer_client};
    use crate::live_machine::Live;
    use crate::metrics_viewer::{MetricsSources, metrics_viewer_client};
    use crate::pickup_viewer::{PickupSources, pickup_viewer_client};
    use crate::usage_viewer::{UsageSources, usage_viewer_client};

    struct Unlogged;

    impl DaemonLog for Unlogged {
        fn record(&self, _: &DaemonEvent<'_>) -> egregore_factory_rules::error::Result<()> {
            Ok(())
        }

        fn local_time(&self, epoch_secs: u64) -> String {
            epoch_secs.to_string()
        }
    }

    /// Publishes `acme/app` with the one queued issue `#4` and pull request `#9`, which review triage held at `head_sha`.
    fn publish(registry: &WorkRegistry, repo: &RepoId, head_sha: &str) {
        let forge = GitHubAdapter::new(repo.clone(), "token");
        let project = ProjectHandle {
            repo: repo.clone(),
            path: PathBuf::from("/app"),
            config: ProjectConfig::parse("").expect("project config"),
            tracker: &forge,
            forge: &forge,
        };
        let snapshot = WorldSnapshot {
            projects: vec![ProjectWorld { open_prs: Observed::Fresh(vec![held(head_sha)]), ..listing(repo) }],
            terminals: Vec::new(),
            current_hour: 14,
            now_epoch_secs: 100,
        };
        let machine = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";
        let view = WorldView {
            config: &DaemonConfig::parse(machine).expect("machine config"),
            snapshot: &snapshot,
            diff: &WorldDiff::default(),
            ledger: &LedgerSnapshot::default(),
            overlay: &PassOverlay::default(),
        };
        let states = work_states(&view, &forecast_dispatch(&view));
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let verdicts = VerdictSource { ledger: &ledger, log: &Unlogged };
        registry.publish((&view, &states), &[project], None, verdicts).expect("published");
    }

    fn held(head_sha: &str) -> OpenPullRequest {
        OpenPullRequest {
            lints: None,
            number: 9,
            title: "Load the plugins".to_owned(),
            opened_at: None,
            head_sha: head_sha.to_owned(),
            head_ref: "plugins".to_owned(),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: HeadCi::Passed,
            review_triage: Some(StatusVerdict {
                state: "failure".to_owned(),
                description: "Classifier held diff".to_owned(),
                source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
            }),
            body: String::new(),
            label_actors: Vec::new(),
            mergeable: Mergeability::Clean,
            approval: Approval::None,
            origin: PullRequestOrigin::SameRepository,
            unresolved_threads: false,
        }
    }

    fn listing(repo: &RepoId) -> ProjectWorld {
        let issue = QueuedIssue {
            repo: repo.clone(),
            issue_id: IssueId::GitHub(4),
            stage: Stage::Triage,
            title: "Load the manifest".to_owned(),
            priority: Priority::Position(1),
            issue_type: None,
            labels: Vec::new(),
            created_at: "2026-12-07T00:00:00Z".to_owned(),
            branch_hint: None,
            open_blockers: Vec::new(),
            stage_actor: None,
            previous_stage: None,
            label_actors: Vec::new(),
        };
        ProjectWorld {
            comment_signature: String::new(),
            repo: repo.clone(),
            spec_enabled: false,
            spec_approval: Default::default(),
            ci: Default::default(),
            auto_merge: Default::default(),
            default_branch: "main".to_owned(),
            forge: Default::default(),
            tracker: Default::default(),
            triage_on_fail: Default::default(),
            maintainer: "acme".to_owned(),
            default_branch_failure: Observed::Fresh(None),
            issues: Observed::Fresh(vec![issue]),
            pickup_issues: Observed::Skipped,
            closed_issues: Observed::Fresh(Vec::new()),
            open_prs: Observed::Fresh(Vec::new()),
            closed_prs: Observed::Fresh(Vec::new()),
            worktrees: Observed::Fresh(Vec::new()),
            checkouts: Observed::Fresh(Vec::new()),
            comments: Observed::Fresh(Vec::new()),
            stacked_prs: Observed::Skipped,
            merge_state: Observed::Skipped,
            failed_runs: Observed::Skipped,
            review_runs: ReviewRuns::Ci,
            head_reviews: Observed::Skipped,
            triage_statuses: Observed::Skipped,
            failing_since: Observed::Skipped,
            mentioned_issues: Observed::Skipped,
            lints: LintRequirement::NotRequired,
            lint_reports: Observed::Skipped,
        }
    }

    fn ruling() -> SpecRuling {
        SpecRuling { verdict: SpecVerdict::Approved, by: "aeon".to_owned(), reason: String::new(), at: 45 }
    }

    /// Records an approved spec, a question, a change, and two steps of `#4` in the database at `path`.
    fn record(path: &Path) {
        let board = DiviningStore::open(path).expect("board");
        let spec = NewSpec {
            repo: "acme/app".to_owned(),
            issue: "#4".to_owned(),
            episode: 1,
            commit_sha: "abc".to_owned(),
            author_id: "scribe".to_owned(),
            body: "## Spec".to_owned(),
            created_at: 40,
        };
        let spec = board.save_spec(&spec).expect("spec");
        board.rule_on_spec(&spec.id, &ruling()).expect("ruling");
        for issue in ["#4", "#5"] {
            let asked = NewQuestion {
                at: 50,
                agent: "scribe".to_owned(),
                repo: "acme/app".to_owned(),
                issue: issue.to_owned(),
                question: format!("Which store for {issue}?"),
                why: "Both fit.".to_owned(),
            };
            board.ask(&asked).expect("question");
        }
        let change = ChangeEntry {
            repo: Some(RepoId::parse("acme/app").expect("repo")),
            subject: "#4/scribe".to_owned(),
            field: "spec".to_owned(),
            old: None,
            new: Some("working".to_owned()),
            reason: None,
        };
        let ledger = SqliteLedger::open(path).expect("ledger");
        ledger.record_change(&change, 60).expect("change");
        let repo = RepoId::parse("acme/app").expect("repo");
        for (step, waits_on, at) in [(Step::Queued, Some(WaitsOn::Egregore), 30), (Step::Spec, None, 35)] {
            let seen = StepObservation { issue: "#4".to_owned(), step, waits_on };
            ledger.observe_steps(&repo, &[seen], at).expect("step");
        }
        let open = PullRequestObservation {
            opened_at: None,
            title: "Load the manifest".to_owned(),
            number: 3,
            issue: None,
            head_sha: "abc".to_owned(),
            ci: "passed".to_owned(),
            ci_run: None,
            review: None,
        };
        ledger.observe_pull_requests(&repo, &[open], &[], 70).expect("open");
        let merged = ClosedObservation {
            number: 3,
            ending: PullRequestEnding::Merged,
            title: "Store the tags".to_owned(),
            url: "https://github.com/acme/app/pull/3".to_owned(),
            ended_at: 80,
        };
        ledger.observe_pull_requests(&repo, &[], &[merged], 90).expect("merged");
    }

    fn condition_names(issues: &[WorkIssue]) -> Vec<Vec<&str>> {
        issues.iter().map(|issue| issue.conditions.iter().map(|condition| &*condition.name).collect()).collect()
    }

    /// Returns a metrics viewer over the stores of `sources`, for tests that call other viewers.
    fn metrics_beside(sources: &WorkSources) -> fc::metrics_viewer::Client {
        metrics_viewer_client(MetricsSources {
            divining: sources.divining.clone(),
            db_path: sources.db_path.clone(),
            memory_path: sources.home.join("memory.db"),
            config: sources.config.clone(),
            home: sources.home.clone(),
            zone: TimeZone::UTC,
        })
    }

    /// Returns a pickup viewer over the config of `sources`, for tests that call other viewers.
    fn pickup_beside(sources: &WorkSources) -> fc::pickup_viewer::Client {
        pickup_viewer_client(PickupSources::new(sources.config.clone(), sources.db_path.clone()))
    }

    #[tokio::test]
    async fn the_work_calls_follow_the_polling_state_and_fail_until_the_projects_are_read_unlike_the_other_calls() {
        // Setup
        let dir = temp_socket_dir("work-viewer");
        let (socket, db_path) = (dir.join("factory.sock"), dir.join("egregore.db"));
        record(&db_path);
        let registry = WorkRegistry::new();
        let state = InMemorySwarmState::new();
        let repo = RepoId::parse("acme/app").expect("repo");
        std::fs::write(dir.join("oracle.md"), "# Oracle\n\n- terse\n1. Read.\nAnswers what the board asks.\n")
            .expect("prompt");
        let archon = |name: &str, prompt: &str| {
            format!("[archons.{name}]\nlifecycle = \"on_demand\"\nprompt_file = \"~/{prompt}\"\n")
        };
        let config = ["[aeon]\n".to_owned(), archon("oracle", "oracle.md"), archon("scribe", "gone.md")].concat();
        let config = DaemonConfig::parse(&config).expect("machine config");

        // Execute
        let (unread, names, merged, polling, paused, item, unknown) = LocalSet::new()
            .run_until(async {
                let sources = WorkSources {
                    registry: registry.clone(),
                    state: state.clone(),
                    divining: StoreHandle::spawn(DiviningStore::open(&db_path).expect("board")),
                    db_path: db_path.clone(),
                    config: Live::new(config),
                    home: dir.clone(),
                };
                let usage = usage_viewer_client(UsageSources {
                    config: Live::new(DaemonConfig::parse("").expect("machine config")),
                    state: state.clone(),
                    output: Live::new(Vec::new()),
                });
                let (metrics, pickup) = (metrics_beside(&sources), pickup_beside(&sources));
                let viewers = CallerViewers { work: work_viewer_client(sources), usage, metrics, pickup };
                let server = spawn_factory_uds_server(&socket, GraphRegistry::new(), viewers).expect("server");
                let (service, task) = connect_uds::<fc::factory_service::Client>(&socket).await.expect("connect");
                let unread = rpc_work(&service).await;
                let names = rpc_mention_names(&service).await.expect("mention names");
                let merged = rpc_merged_pull_requests(&service, 10).await.expect("merged");
                publish(&registry, &repo, "abc");
                let polling = rpc_work(&service).await.expect("work");
                state.set_polling_state(DaemonPollingState::Paused).expect("pause");
                let paused = rpc_work(&service).await.expect("work");
                let item = rpc_work_item(&service, &polling[0].id).await.expect("item").expect("found");
                let unknown = rpc_work_item(&service, "acme/app#99").await.expect("item");
                drop(service);
                task.abort();
                drop(task.await);
                server.shutdown().await;
                (unread, names, merged, polling, paused, item, unknown)
            })
            .await;

        // Assert
        let unread = unread.expect_err("nothing is published").to_string();
        assert!(unread.contains("the daemon has not read its projects yet"), "{unread}");
        let names: Vec<_> = names.iter().map(|name| (&*name.name, name.kind, &*name.about)).collect();
        assert_eq!(
            names,
            [
                ("aeon", MentionKind::Aeon, "Watches every agent"),
                ("oracle", MentionKind::Archon, "Answers what the board asks."),
                ("scribe", MentionKind::Archon, "No prompt yet"),
            ]
        );
        assert_eq!(merged.iter().map(|merged| &*merged.title).collect::<Vec<_>>(), ["Store the tags"]);
        assert_eq!(condition_names(&polling), [Vec::<&str>::new()]);
        assert_eq!(condition_names(&paused), [["polling_paused"]]);
        let spec = item.spec.map(|spec| (spec.revision, spec.text, spec.ruling));
        assert_eq!(spec, Some((1, "## Spec".to_owned(), Some(ruling()))));
        let asked: Vec<_> = item.questions.iter().map(|asked| &*asked.question).collect();
        assert_eq!(asked, ["Which store for #4?"]);
        assert_eq!(item.history.iter().map(|change| &*change.subject).collect::<Vec<_>>(), ["#4/scribe"]);
        let moved = |step, at, waited_on| WorkStepChange { step, at, waited_on };
        assert_eq!(item.steps, [moved(Step::Queued, 30, None), moved(Step::Spec, 35, Some(WaitsOn::Egregore))]);
        assert_eq!(unknown, None);
    }

    /// Returns the operator's reactions to the one item that `service` lists.
    async fn reactions(service: &fc::factory_service::Client) -> WorkReactions {
        let listed = rpc_work_for_operator(service).await.expect("work for the operator");
        assert_eq!(listed.iter().map(|work| &*work.id).collect::<Vec<_>>(), ["pull_request:acme/app#9"]);
        listed[0].reactions
    }

    #[tokio::test]
    async fn work_for_the_operator_waits_for_the_first_publication_and_carries_the_pins_dismissals_and_newest_undo() {
        // Setup
        let dir = temp_socket_dir("work-for-operator");
        let (socket, db_path) = (dir.join("factory.sock"), dir.join("egregore.db"));
        let registry = WorkRegistry::new();
        let state = InMemorySwarmState::new();
        let repo = RepoId::parse("acme/app").expect("repo");
        let hour = Duration::from_secs(3_600);

        // Execute
        let (unread, untouched, dismissed, reacted, pushed) = LocalSet::new()
            .run_until(async {
                let divining = StoreHandle::spawn(DiviningStore::open(&db_path).expect("board"));
                let react = |kind, undo_time| {
                    divining.react_to_work("pull_request:acme/app#9".to_owned(), "abc".to_owned(), kind, undo_time)
                };
                let sources = WorkSources {
                    registry: registry.clone(),
                    state: state.clone(),
                    divining: divining.clone(),
                    db_path: db_path.clone(),
                    config: Live::new(DaemonConfig::parse("").expect("machine config")),
                    home: dir.clone(),
                };
                let usage = usage_viewer_client(UsageSources {
                    config: Live::new(DaemonConfig::parse("").expect("machine config")),
                    state: state.clone(),
                    output: Live::new(Vec::new()),
                });
                let (metrics, pickup) = (metrics_beside(&sources), pickup_beside(&sources));
                let viewers = CallerViewers { work: work_viewer_client(sources), usage, metrics, pickup };
                let server = spawn_factory_uds_server(&socket, GraphRegistry::new(), viewers).expect("server");
                let (service, task) = connect_uds::<fc::factory_service::Client>(&socket).await.expect("connect");
                let unread = rpc_work_for_operator(&service).await;
                publish(&registry, &repo, "abc");
                let untouched = reactions(&service).await;
                react(WorkReactionKind::Dismiss, hour).await.expect("dismiss");
                let dismissed = reactions(&service).await;
                react(WorkReactionKind::Pin, hour).await.expect("pin");
                react(WorkReactionKind::Dismiss, Duration::ZERO).await.expect("dismiss without undo time");
                let reacted = reactions(&service).await;
                publish(&registry, &repo, "def");
                let pushed = reactions(&service).await;
                drop(service);
                task.abort();
                drop(task.await);
                server.shutdown().await;
                (unread, untouched, dismissed, reacted, pushed)
            })
            .await;

        // Assert
        let unread = unread.expect_err("nothing is published").to_string();
        assert!(unread.contains("the daemon has not read its projects yet"), "{unread}");
        assert_eq!(untouched, WorkReactions::default());
        assert_eq!((dismissed.pinned, dismissed.dismissal), (false, Dismissal::Standing));
        let undo = reacted.undo.expect("the pin can be undone");
        assert_eq!((undo.kind, undo.undo_ms), (WorkReactionKind::Pin, 3_600_000));
        let expected = WorkReactions { pinned: true, dismissal: Dismissal::Standing, undo: Some(undo) };
        assert_eq!(reacted, expected);
        let pushed_expected = WorkReactions { dismissal: Dismissal::None, undo: Some(undo), ..expected };
        assert_eq!(pushed, pushed_expected);
    }
}
