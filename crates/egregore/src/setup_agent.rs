//! Runs the agent that reads a project and proposes answers to the questions of Setup on the Config page.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::Path;
use std::time::Duration;

use egregore_contracts::declared_env::DeclaredEnvironment;
use egregore_contracts::git::git_in;
use egregore_contracts::{EnvironmentBundle, HookProfile, SubagentAccess};
use egregore_factory_rules::daemon::roles::Role;
use egregore_factory_rules::daemon::{DaemonConfig, HarnessPoolEntry};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::roles::PoolEntry;
use egregore_factory_rules::secrets::Secret;
use egregore_factory_rules::strata::strata_model_for;
use egregore_factory_workflows::prompts::{SetupContext, setup_prompt};
use egregore_harness_adapters::stdio::build_stdio_command;
use egregore_harness_core::HarnessKind;
use egregore_harness_core::environment::Compaction;
use egregore_harness_core::stdio::{StdioConfinement, StdioLaunchSpec, TurnOutcome};
use egregore_harness_env::environment::{Machine, environment_root};
use egregore_harness_env::identity::AgentIdentityConfig;
use egregore_swarm_core::NetworkPolicy;
use egregore_swarm_core::launch::to_environment_spec;
use egregore_swarm_runtime::agent_slice::{Agent, Shares};
use egregore_swarm_runtime::sandbox::{ArchonFolder, ArchonRoom, Sandbox, SandboxHost, SharedAccess};
use egregore_swarm_runtime::strata::StrataServer;
use egregore_swarm_runtime::worker_pool::{WarmWorkerPool, WorkerSpawnConfig};
use tokio::time::timeout;

use crate::wiring::now_epoch_secs;

/// The folder that the agent writes in, which a run empties before each model starts. No archon can share it, because an
/// archon's name holds no `.`.
const SETUP_FOLDER: &str = "setup.agent";
/// The file in egregore's state directory that a run locks while it uses [`SETUP_FOLDER`].
const SETUP_LOCK: &str = "setup.agent.lock";
/// How long every harness together may take to answer, with the wait for an earlier run.
const PROPOSAL_LIMIT: Duration = Duration::from_secs(4 * 60);
/// How long one model may stay silent before the next one gets the rest of [`PROPOSAL_LIMIT`].
const SILENCE_LIMIT: Duration = Duration::from_secs(2 * 60);
const MAX_LISTED_FILES: usize = 400;
const MAX_LISTED_COMMITS: usize = 30;
/// What the agent cannot use in Claude Code. The project's files are untrusted and could steer it, so this also names
/// every tool that acts outside the sandbox, such as one that starts a cloud session.
const REMOVED_CLAUDE_TOOLS: [&str; 22] = [
    "mcp__*",
    "Artifact",
    "Bash",
    "Monitor",
    "Edit",
    "Write",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "Task",
    "Workflow",
    "SendMessage",
    "RemoteTrigger",
    "CronCreate",
    "CronDelete",
    "ScheduleWakeup",
    "PushNotification",
    "PublishPlugin",
    "SavePlugin",
    "ShareOnboardingGuide",
    "EnterWorktree",
    "ExitWorktree",
];
const REMOVED_PI_TOOLS: [&str; 3] = ["bash", "edit", "write"];

/// Returns the prompt about the project at `root`, with what git says about it.
fn prompt_for(root: &Path, questions: &str) -> Result<String> {
    // A repository without commits has no log, and `git log` fails there.
    let has_commits = git_in(root).args(["rev-parse", "--verify", "--quiet", "HEAD"]).output()?.status.success();
    let commits = format!("--max-count={MAX_LISTED_COMMITS}");
    let log = ["log", "--first-parent", &commits, "--format=%h (parents: %p) %s"];
    Ok(setup_prompt(&SetupContext {
        project: root,
        questions,
        remotes: &remotes_in(&git_output(root, &["remote", "--verbose"])?),
        files: &first_files(&git_output(root, &["ls-files"])?),
        recent_commits: &if has_commits { git_output(root, &log)? } else { String::new() },
    }))
}

fn git_output(root: &Path, args: &[&str]) -> Result<String> {
    let output = git_in(root).args(args).output()?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(Error::Git(format!("git {} failed: {reason}", args.join(" "))));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Returns the name and address of each remote that `listed`, the output of `git remote --verbose`, fetches from.
fn remotes_in(listed: &str) -> String {
    let fetched = listed.lines().filter_map(|line| line.split_once(" (fetch)")?.0.split_once('\t'));
    fetched.map(|(name, url)| format!("{name} {}", without_credentials(url))).collect::<Vec<_>>().join("\n")
}

/// Returns `url` without its user information, query, and fragment, any of which can hold a token.
fn without_credentials(url: &str) -> String {
    let (scheme, rest) = url.split_at(url.find("://").map_or(0, |at| at + "://".len()));
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    format!("{scheme}{host}{path}")
}

fn first_files(listed: &str) -> String {
    let left_out = listed.lines().count().saturating_sub(MAX_LISTED_FILES);
    let rest = (left_out > 0).then(|| format!("and {left_out} more files"));
    listed.lines().take(MAX_LISTED_FILES).map(str::to_owned).chain(rest).collect::<Vec<_>>().join("\n")
}

/// Returns the error for a machine config that gives the agent no model to run on.
pub(crate) fn no_harness() -> Error {
    Error::Config("No harness is set up. Add one on the Harnesses page of Global.".to_owned())
}

/// Asks an agent for proposed answers to `questions` about the project at `root`, and returns the text of its answer.
///
/// The agent runs for one turn on the models of the spec role, in the order of its pool, until one of them answers. It
/// can read the project and can write neither the project nor the machine config.
///
/// # Errors
///
/// Returns the reason of the last model that failed, and [`Error::Config`] when no harness is set up, when `root` holds
/// the home directory, or when no model answers within [`PROPOSAL_LIMIT`].
pub(crate) fn ask_setup_agent(config: &DaemonConfig, root: &Path, questions: &str) -> Result<String> {
    // A harness without slots by day and by night is turned off, whatever slots the role has on it.
    let is_on = |entry: &PoolEntry| {
        entry.has_slots() && config.harness(&entry.harness).is_some_and(HarnessPoolEntry::has_slots)
    };
    let pool: Vec<PoolEntry> = config.role_pool(&Role::Spec).into_iter().filter(is_on).collect();
    let host = SandboxHost::for_machine()?;
    if host.home.starts_with(root) {
        let reason = "The project holds your home directory, which no agent reads for Setup.";
        return Err(Error::Config(reason.to_owned()));
    }
    let prompt = prompt_for(root, questions)?;
    let turn = SetupTurn { config, host: limited(&host, config)?, root, prompt };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let answer = runtime.block_on(async {
        timeout(PROPOSAL_LIMIT, async {
            let _folder = lock_folder(&turn.host.state_dir).await?;
            turn.first_answer(&pool).await
        })
        .await
    });
    // Leave a wait for an earlier run or a Strata server behind, which the end of the runtime would otherwise wait for.
    runtime.shutdown_background();
    answer.unwrap_or_else(|_elapsed| {
        let minutes = PROPOSAL_LIMIT.as_secs() / 60;
        Err(Error::Config(format!("No agent answered within {minutes} minutes.")))
    })
}

/// Waits until no other run uses the agent's folder, and keeps the others out until the file is dropped. Without the
/// lock, a run would delete the folder of another. The Config page can start a run while an earlier one goes on, because
/// closing the page does not end it.
async fn lock_folder(state_dir: &Path) -> Result<File> {
    fs::create_dir_all(state_dir)?;
    let lock = File::create(state_dir.join(SETUP_LOCK))?;
    let locked = tokio::task::spawn_blocking(move || lock.lock().map(|()| lock));
    Ok(locked.await.map_err(|err| Error::Config(format!("the wait for an earlier run of Setup failed: {err}")))??)
}

/// Returns `host` with the limits that all agents share, as the daemon sets them.
fn limited(host: &SandboxHost, config: &DaemonConfig) -> Result<SandboxHost> {
    let mut host = host.with_machine_config(config);
    // No daemon may have run since the last reboot, so the slice may not have its limits yet.
    if let Some(reason) = host.limit_agents(Shares::of_machine(config)) {
        writeln!(io::stderr().lock(), "The agent runs without CPU and memory limits, because {reason}")?;
    }
    Ok(host)
}

/// One question to the agent, whichever model answers it.
struct SetupTurn<'a> {
    config: &'a DaemonConfig,
    host: SandboxHost,
    root: &'a Path,
    prompt: String,
}

impl SetupTurn<'_> {
    async fn first_answer(&self, pool: &[PoolEntry]) -> Result<String> {
        let mut failure = no_harness();
        for entry in pool {
            match self.answer_of(entry).await {
                Ok(answer) => return Ok(answer),
                Err(err) => failure = err,
            }
        }
        Err(failure)
    }

    async fn answer_of(&self, entry: &PoolEntry) -> Result<String> {
        if let Some(model) = strata_model_for(&self.config.strata, &entry.harness, &entry.model).cloned() {
            let server = StrataServer::for_machine()?;
            tokio::task::spawn_blocking(move || server.ensure_ready(&model))
                .await
                .map_err(|err| Error::Config(format!("the check of the Strata server failed: {err}")))??;
        }
        // Another project or model may have steered the agent that wrote here last.
        self.folder().remove()?;
        let spawn = self.spawn_config(entry)?;
        let output = WarmWorkerPool::new().run_turn(&spawn, &self.prompt, now_epoch_secs()).await?;
        if output.outcome == TurnOutcome::Success {
            return Ok(output.final_text);
        }
        let reason = output.error_text.unwrap_or_else(|| match output.outcome {
            TurnOutcome::RateLimited => "it reached its usage limit".to_owned(),
            TurnOutcome::Success | TurnOutcome::Error | TurnOutcome::Refused => "it gave no reason".to_owned(),
        });
        Err(Error::Config(format!("{} did not answer: {reason}", entry.harness)))
    }

    fn folder(&self) -> ArchonFolder {
        ArchonFolder::new(&self.host.state_dir, SETUP_FOLDER)
    }

    fn spawn_config(&self, entry: &PoolEntry) -> Result<WorkerSpawnConfig> {
        let harness = HarnessKind::named(&entry.harness)
            .ok_or_else(|| Error::Config(format!("unsupported harness `{}`", entry.harness)))?;
        let folder = self.folder();
        let launch = StdioLaunchSpec {
            harness,
            model: entry.model.clone(),
            effort: entry.effort.clone(),
            mode: None,
            cwd: folder.workspace(),
            system_prompt: None,
            environment: to_environment_spec(&setup_environment(), Compaction::AtModelWindow),
            resume_session_id: None,
            session_dir: Some(folder.sessions()),
            confinement: StdioConfinement::Standard,
        };
        let scope = self.host.agent_scope(Agent::Terminal("setup"), Shares::default())?;
        let machine = Machine::from_env()?;
        let read_only_paths = [self.root.to_path_buf(), environment_root(&machine, &launch.environment, harness)];
        let room = ArchonRoom {
            agent_name: SETUP_FOLDER,
            // The harness reaches its model over the network.
            network: NetworkPolicy::Host,
            shared_access: SharedAccess::Hidden { sign_in: harness },
            read_only_paths: &read_only_paths,
            checkouts: &[],
            worktrees: &[],
            board_socket: None,
            swarm_socket: None,
            env_allowlist: scope.env,
        };
        let mut argv = Sandbox::new(self.host.clone()).wrap_archon(&room)?;
        // The agent never acts on a forge, so it needs no identity of its own there.
        let identity = AgentIdentityConfig::operator(Secret::variable_names());
        argv.extend(build_stdio_command(&launch, &identity, &machine)?);
        Ok(WorkerSpawnConfig {
            agent_name: SETUP_FOLDER.to_owned(),
            harness,
            model: entry.model.clone(),
            scope: scope.command,
            argv,
            cwd: folder.workspace(),
            idle_ttl_secs: 0,
            stall_after: SILENCE_LIMIT,
            context_limit: entry.context_limit.clone(),
        })
    }
}

fn setup_environment() -> EnvironmentBundle {
    EnvironmentBundle {
        scope_label: "no-project".to_owned(),
        profile_label: "setup".to_owned(),
        repo_root: None,
        declared: DeclaredEnvironment::default(),
        baseline_skills: Vec::new(),
        include_code_intelligence: false,
        hook_profile: HookProfile::Archon,
        subagent_access: SubagentAccess::Unavailable,
        claude_disallowed_tools: REMOVED_CLAUDE_TOOLS.map(str::to_owned).to_vec(),
        pi_excluded_tools: REMOVED_PI_TOOLS.map(str::to_owned).to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{MAX_LISTED_FILES, first_files, remotes_in, without_credentials};

    #[test]
    fn a_remote_keeps_its_name_host_and_path_and_is_listed_once() {
        // Setup
        let listed = "origin\thttps://user:s3cret@github.com/acme/app.git (fetch)\n\
                      origin\thttps://user:s3cret@github.com/acme/app.git (push)\n\
                      fork\tgit@gitlab.com:me/app.git (fetch) [blob:none]\n\
                      local\t/srv/git@home/app.git (fetch)\n";

        // Execute
        let remotes = remotes_in(listed);

        // Assert
        assert_eq!(
            remotes,
            "origin https://github.com/acme/app.git\nfork gitlab.com:me/app.git\nlocal /srv/git@home/app.git"
        );
    }

    #[test]
    fn the_list_of_files_says_how_many_it_leaves_out() {
        // Setup
        let listed = |count: usize| (0..count).map(|n| format!("{n}.rs\n")).collect::<String>();

        // Execute
        let [full, cut] = [MAX_LISTED_FILES, MAX_LISTED_FILES + 2].map(|count| first_files(&listed(count)));

        // Assert
        assert!(full.ends_with("399.rs"), "{full}");
        assert!(cut.ends_with("399.rs\nand 2 more files"), "{cut}");
    }

    proptest! {
        #[test]
        fn no_token_in_an_address_survives(
            scheme in prop_oneof![Just(""), Just("https://"), Just("ssh://")],
            user in "[a-z]{0,5}",
            token in "TOKEN[A-Za-z0-9@:%_-]{0,12}",
            in_query in any::<bool>(),
        ) {
            // Setup
            let url = if in_query {
                format!("{scheme}{user}@host.example/acme/app.git?private_token={token}")
            } else {
                format!("{scheme}{user}:{token}@host.example/acme/app.git")
            };

            // Execute
            let shown = without_credentials(&url);

            // Assert
            prop_assert_eq!(shown, format!("{scheme}host.example/acme/app.git"));
        }
    }
}
