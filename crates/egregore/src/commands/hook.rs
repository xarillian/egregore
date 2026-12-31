//! `egregore hook`: lists the hooks, and handles them for Claude Code, Antigravity, and Pi.

use std::env;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Subcommand, ValueEnum};

use egregore_contracts::{ARCHON_ENV, CiCheck, HookKind, SHARED_TARGET_ENV};
use egregore_factory_rules::config::{ForgeConfig, ProjectConfig};
use egregore_factory_rules::daemon::roles::Role;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::hooks::{validate_commit_attribution, validate_commit_message};
use egregore_factory_rules::model_attribution::ModelAttribution;
use egregore_factory_workflows::ci_parity::git_hooks;
use egregore_factory_workflows::hooks::run_preflight;
use egregore_factory_workflows::lint::LintDeps;
use egregore_harness_adapters::hooks::{
    extract_already_sent_back, extract_hook_directory, extract_hook_target, format_filter_reply, format_hook_reply,
    format_tool_failure_note,
};
use egregore_harness_adapters::transcript::{antigravity, from_hook, quiet_reply, session_start_reply};
use egregore_harness_core::transcript::HookSession;
use egregore_harness_core::{HarnessKind, HookEvent, HookVerdict};
use egregore_harness_env::environment::{MENDING_NUDGE, herdr_instructions};
use egregore_harness_env::guardrails::{run_guard, run_start, run_stop};
use egregore_harness_env::secret_guard::{BetterleaksScanner, ToolCall, ToolInput, run_secrets, unchecked_refusal};
use egregore_harness_env::shared_units::{store_units, take_units};
use egregore_swarm_core::ReportedSession;
use egregore_swarm_core::launch::hook_events;
use egregore_swarm_runtime::git::LocalGit;

use super::listing::entry;
use super::status_line::draw_status_line;
use crate::issue_desk::ask_stop_asked;
use crate::rpc::agent_socket;
use crate::transcript_desk::report_session;
use crate::wiring::{body_rules, lint_fallback, lint_judge, manifest_defaults};

#[derive(Subcommand)]
pub(crate) enum HookAction {
    /// List every hook with its kind, when it runs, what it does, which roles run it, and where CI repeats it.
    List {
        /// Repository checkout whose git hooks to list.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
    },
    /// Answer a Claude Code hook.
    #[command(hide = true)]
    Claude(HookArgs),
    /// Answer an Antigravity hook.
    #[command(hide = true)]
    Antigravity(HookArgs),
    /// Answer a call from Egregore's pi extension.
    #[command(hide = true)]
    Pi(HookArgs),
    /// Report the usage limits that Claude Code passes to its status line, and draw the user's own status line.
    #[command(hide = true)]
    ClaudeStatusLine {
        /// The user's own status line command, run by `sh`.
        #[arg(long, allow_hyphen_values = true)]
        then: Option<String>,
    },
    /// Refuse model attribution in a commit message, as the git hook a launched agent is configured with.
    #[command(hide = true)]
    CommitAttribution {
        /// The message file git passes to a `commit-msg` hook.
        message_file: PathBuf,
    },
}

#[derive(Args)]
pub(crate) struct HookArgs {
    #[arg(value_enum)]
    event: CliHookEvent,
    /// Optional JSON payload or commit-message file path (reads stdin if omitted).
    payload: Option<String>,
    /// Target file path (for `guard` or `commit-msg`).
    #[arg(long)]
    file: Option<PathBuf>,
    /// Head branch name (for `preflight`).
    #[arg(long, default_value = "HEAD")]
    head_ref: String,
}

#[derive(Clone, Copy, ValueEnum)]
enum CliHookEvent {
    Start,
    Guard,
    Preflight,
    CommitMsg,
    Stop,
    Secrets,
    Filter,
    Herdr,
    Mending,
}

impl From<CliHookEvent> for HookEvent {
    fn from(value: CliHookEvent) -> Self {
        match value {
            CliHookEvent::Start => Self::Start,
            CliHookEvent::Guard => Self::Guard,
            CliHookEvent::Preflight => Self::Preflight,
            CliHookEvent::CommitMsg => Self::CommitMsg,
            CliHookEvent::Stop => Self::Stop,
            CliHookEvent::Secrets => Self::Secrets,
            CliHookEvent::Filter => Self::Filter,
            CliHookEvent::Herdr => Self::Herdr,
            CliHookEvent::Mending => Self::Mending,
        }
    }
}

pub(crate) fn handle_hook(action: HookAction) -> Result<ExitCode> {
    match action {
        HookAction::List { repo_path } => list_hooks(&repo_path),
        HookAction::Claude(args) => answer_hook(HarnessKind::Claude, args),
        HookAction::Antigravity(args) => answer_hook(HarnessKind::Antigravity, args),
        HookAction::Pi(args) => answer_hook(HarnessKind::Pi, args),
        HookAction::ClaudeStatusLine { then } => draw_status_line(then.as_deref()),
        HookAction::CommitAttribution { message_file } => {
            check_commit_attribution(&message_file, ModelAttribution::from_env())
        }
    }
}

/// Answers git's `commit-msg` call: exits non-zero, so that git creates no commit, when the message carries model
/// attribution that `attribution` does not allow.
fn check_commit_attribution(message_file: &Path, attribution: ModelAttribution) -> Result<ExitCode> {
    match validate_commit_attribution(&read_lossily(message_file)?, attribution) {
        HookVerdict::Refuse(reason) => {
            writeln!(
                io::stderr().lock(),
                "{reason}\n`model_attribution = true` in this agent's `[agents.<role>]` table allows it."
            )?;
            Ok(ExitCode::FAILURE)
        }
        HookVerdict::Allow | HookVerdict::AllowWithNotice(_) => Ok(ExitCode::SUCCESS),
    }
}

fn list_hooks(repo_path: &Path) -> Result<ExitCode> {
    let mut blocks: Vec<String> = every_event().map(describe_event).collect();
    blocks.extend(describe_other_session_hooks());
    blocks.push(describe_attribution_hook());
    blocks.extend(git_hooks(repo_path)?.iter().map(|name| describe_git_hook(name)));
    writeln!(io::stdout().lock(), "{}", blocks.join("\n\n"))?;
    Ok(ExitCode::SUCCESS)
}

fn every_event() -> impl Iterator<Item = HookEvent> {
    CliHookEvent::value_variants().iter().map(|event| HookEvent::from(*event))
}

/// Returns every check CI must repeat: the git hooks, and each hook event that checks code quality.
pub(crate) fn checks_ci_must_repeat() -> Vec<CiCheck> {
    let from_events = every_event().filter_map(|event| match event.summary().kind {
        HookKind::Quality(check) => Some(check),
        HookKind::Safety | HookKind::Authoring | HookKind::Support => None,
    });
    from_events.chain([CiCheck::GitHook]).collect()
}

fn describe_event(event: HookEvent) -> String {
    let summary = event.summary();
    let roles = sessions_running(event);
    entry(
        event.name(),
        &[
            ("Kind", kind_name(summary.kind)),
            ("When", summary.when),
            ("Purpose", summary.purpose),
            ("Roles", &roles),
            ("CI", ci_repeat(summary.kind)),
        ],
    )
}

/// Returns the roles whose launch wires `event`, or which other sessions run it.
fn sessions_running(event: HookEvent) -> String {
    let any_archon = Role::Archon("archon".to_owned());
    let roles: Vec<&str> = Role::ALL
        .iter()
        .chain([&any_archon])
        .filter(|role| hook_events(role.hook_profile()).contains(&event))
        .map(Role::as_str)
        .collect();
    if matches!(event, HookEvent::Herdr | HookEvent::Mending) {
        REGISTERED_BY_OPERATOR.to_owned()
    } else if roles.is_empty() {
        "none, since no agent session runs it".to_owned()
    } else {
        roles.join(", ")
    }
}

const REGISTERED_BY_OPERATOR: &str = "every session whose harness config registers it";
const EVERY_LAUNCHED_CLAUDE_AGENT: &str = "spec, implementation, reviewer, aeon, archon, on Claude Code only";
const EVERY_LAUNCHED_PI_AGENT: &str = "spec, implementation, reviewer, aeon, archon, on pi only";

/// Describes the session hooks that are no [`HookEvent`]: two that `oneironautics` answers, which the operator's harness
/// config registers, two that Egregore's pi extensions handle themselves, and Claude Code's status line.
fn describe_other_session_hooks() -> [String; 5] {
    let describe = |name, when, purpose, roles| {
        entry(
            name,
            &[
                ("Kind", kind_name(HookKind::Support)),
                ("When", when),
                ("Purpose", purpose),
                ("Roles", roles),
                ("CI", ci_repeat(HookKind::Support)),
            ],
        )
    };
    [
        describe(
            "oneironautics context",
            "A session starts",
            "Gives the session the memory instructions",
            REGISTERED_BY_OPERATOR,
        ),
        describe(
            "oneironautics ingest",
            "The agent finishes",
            "Saves the session's transcript to `memory.db` with secrets masked",
            REGISTERED_BY_OPERATOR,
        ),
        describe(
            "pi compaction",
            "A turn completes",
            "Compacts the session at its `context_limit`. Claude Code and Antigravity take it as a launch setting",
            EVERY_LAUNCHED_PI_AGENT,
        ),
        describe(
            "pi heading",
            "A session starts or is renamed",
            "Sets the terminal title to the agent's heading",
            EVERY_LAUNCHED_PI_AGENT,
        ),
        describe(
            "claude-status-line",
            "Claude Code draws its status line",
            "Reports the usage limits to the daemon, then draws the user's own status line",
            EVERY_LAUNCHED_CLAUDE_AGENT,
        ),
    ]
}

/// Describes the git hook that a launch configures, which no harness event runs.
fn describe_attribution_hook() -> String {
    entry(
        "commit-attribution",
        &[
            ("Kind", kind_name(HookKind::Authoring)),
            ("When", "Git runs it on `commit-msg`, in every repository"),
            ("Purpose", "Refuses a commit message that carries model attribution"),
            ("Roles", "every launched agent whose `model_attribution` is off"),
            ("CI", ci_repeat(HookKind::Authoring)),
        ],
    )
}

fn describe_git_hook(name: &str) -> String {
    let kind = HookKind::Quality(CiCheck::GitHook);
    let purpose = format!("Runs `.githooks/{name}`");
    entry(
        name,
        &[
            ("Kind", kind_name(kind)),
            ("When", "Git runs it in any checkout whose `core.hooksPath` is `.githooks`"),
            ("Purpose", &purpose),
            ("Roles", "everyone who works in the checkout"),
            ("CI", ci_repeat(kind)),
        ],
    )
}

const fn kind_name(kind: HookKind) -> &'static str {
    match kind {
        HookKind::Quality(_) => "quality",
        HookKind::Safety => "safety",
        HookKind::Authoring => "authoring",
        HookKind::Support => "support",
    }
}

const fn ci_repeat(kind: HookKind) -> &'static str {
    match kind {
        HookKind::Quality(CiCheck::GitHook) => "must run the same script",
        HookKind::Quality(CiCheck::Verify) => "must run `egregore verify`, which runs the same `verify_cmd`",
        HookKind::Quality(CiCheck::Guardrails) => {
            "review triage must hold the pull request, and CI must run `guard_cmd`"
        }
        HookKind::Safety => "cannot repeat it, since the action has already happened",
        HookKind::Authoring | HookKind::Support => "need not repeat it",
    }
}

fn answer_hook(harness: HarnessKind, args: HookArgs) -> Result<ExitCode> {
    let event: HookEvent = args.event.into();
    match event {
        HookEvent::Filter => return filter_hook(harness, args.payload),
        HookEvent::Herdr => return print_reply(&herdr_reply(harness, env::var("HC_TERMINAL_ID").ok().as_deref())),
        HookEvent::Mending => return mending_hook(harness, args.payload),
        HookEvent::Start
        | HookEvent::Guard
        | HookEvent::Preflight
        | HookEvent::CommitMsg
        | HookEvent::Stop
        | HookEvent::Secrets => {}
    }
    let verdict = match hook_verdict(harness, event, args.payload, args.file.as_deref(), &args.head_ref) {
        // Harnesses run a tool call whose hook exits 1, so the secret guard refuses whatever went wrong.
        Err(err) if event == HookEvent::Secrets => HookVerdict::Refuse(unchecked_refusal(&err.to_string())),
        verdict => verdict?,
    };
    let reply = format_hook_reply(harness, event, &verdict);
    if let Some(out) = reply.stdout {
        writeln!(io::stdout().lock(), "{out}")?;
    }
    if let Some(err) = reply.stderr {
        writeln!(io::stderr().lock(), "{err}")?;
    }
    Ok(ExitCode::from(reply.exit_code))
}

/// Answers `filter`. It fails open, the opposite of `secrets`: an unreadable payload gets no reply, so the harness
/// keeps the command's original output. A filter that cannot run costs the agent some context, while a failing hook
/// could cost it the result.
fn filter_hook(harness: HarnessKind, payload_arg: Option<String>) -> Result<ExitCode> {
    let reply = payload_arg.map_or_else(read_stdin, Ok).ok().and_then(|raw| filter_reply(harness, &raw));
    // Print the reply as it is: pi takes stdout as the command's new output, so a trailing newline would change it.
    if let Some(out) = reply {
        write!(io::stdout().lock(), "{out}")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Returns the `filter` reply to the raw payload `raw`, or `None` when it is not JSON.
fn filter_reply(harness: HarnessKind, raw: &str) -> Option<String> {
    serde_json::from_str(raw).ok().and_then(|payload| format_filter_reply(harness, payload))
}

fn print_reply(reply: &str) -> Result<ExitCode> {
    if !reply.is_empty() {
        writeln!(io::stdout().lock(), "{reply}")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Answers `herdr` for a session in the Herdr terminal `terminal`. A session outside Herdr has no `hc` to use, so it
/// hears nothing of it.
fn herdr_reply(harness: HarnessKind, terminal: Option<&str>) -> String {
    if terminal.is_none_or(str::is_empty) {
        return quiet_reply(harness, &serde_json::json!({}));
    }
    session_start_reply(harness, herdr_instructions(harness).trim_end())
}

fn mending_hook(harness: HarnessKind, payload_arg: Option<String>) -> Result<ExitCode> {
    let payload = parse_payload(&payload_arg.map_or_else(read_stdin, Ok)?)?;
    print_reply(&mending_reply(harness, &payload)?)
}

/// Answers `mending`. Claude Code and Egregore's pi package run it only when a tool call failed. agy has no such event,
/// and it drops what a `PostToolUse` hook says about a call that errored. Its hook therefore runs before each model
/// call and looks for the failure in the transcript.
fn mending_reply(harness: HarnessKind, payload: &serde_json::Value) -> Result<String> {
    Ok(match harness {
        HarnessKind::Claude => format_tool_failure_note(MENDING_NUDGE),
        HarnessKind::Pi => MENDING_NUDGE.trim_end().to_owned(),
        HarnessKind::Antigravity if antigravity::tool_call_failed(payload)? => {
            session_start_reply(harness, MENDING_NUDGE.trim_end())
        }
        HarnessKind::Antigravity => quiet_reply(harness, payload),
    })
}

/// Parses a hook's JSON payload. An empty one is an empty object.
fn parse_payload(raw: &str) -> Result<serde_json::Value> {
    if raw.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str(raw).map_err(|err| Error::Validation(format!("invalid hook JSON payload: {err}")))
}

fn read_stdin() -> io::Result<String> {
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf)?;
    Ok(buf)
}

fn hook_verdict(
    harness: HarnessKind,
    event: HookEvent,
    payload_arg: Option<String>,
    file_arg: Option<&Path>,
    head_ref: &str,
) -> Result<HookVerdict> {
    let raw = match payload_arg {
        Some(path) if event == HookEvent::CommitMsg && Path::new(&path).is_file() => {
            return Ok(validate_commit_message(&fs::read_to_string(path)?, ModelAttribution::from_env()));
        }
        Some(arg) => arg,
        None => read_stdin()?,
    };

    let payload = parse_payload(&raw)?;
    if matches!(event, HookEvent::Start | HookEvent::Secrets) {
        report_transcript(harness, &payload);
    }

    let directory = extract_hook_directory(harness, &payload);
    // Harnesses report the session's current directory, which follows a `cd`, so the project is found above it.
    let root = project_root(&directory);
    let project = root.unwrap_or(&directory);

    let verdict = match event {
        // The session of an archon can move into the operator's own checkout, whose git config stays as it is.
        HookEvent::Start if env::var_os(ARCHON_ENV).is_some() => HookVerdict::Allow,
        HookEvent::Start => {
            let verdict = run_start(project)?;
            share_units(|worktree, shared| take_units(worktree, shared, TAKE_LIMIT), root)?;
            verdict
        }
        HookEvent::Guard => {
            let target = file_arg.map(Path::to_path_buf).or_else(|| extract_hook_target(harness, &payload));
            match target {
                Some(path) => {
                    let guard_cmd =
                        root.map(ProjectConfig::load_from_repo).transpose()?.and_then(|config| config.guard_cmd);
                    run_guard(project, &directory.join(path), guard_cmd.as_deref())?
                }
                None => HookVerdict::Allow,
            }
        }
        HookEvent::CommitMsg => {
            validate_commit_message(&file_or_field(file_arg, &payload, "message")?, ModelAttribution::from_env())
        }
        HookEvent::Preflight => {
            let body = file_or_field(file_arg, &payload, "body")?;
            let branch = payload.get("head_ref").and_then(serde_json::Value::as_str).unwrap_or(head_ref);
            let connect = lint_judge(None, None);
            let fallback = lint_fallback(None, None);
            let lints = LintDeps { git: &LocalGit::default(), connect: &connect, fallback: &fallback };
            let config = ProjectConfig::load_layered_or_default(project, &manifest_defaults(None)?)?;
            let rules = body_rules(&directory, config.forge.kind)?;
            run_preflight(&directory, &config, &body, branch, None, &rules, &lints)
        }
        HookEvent::Stop => {
            let verdict = match root {
                Some(root) if !extract_already_sent_back(harness, &payload) => stop_verdict(root)?,
                _ => HookVerdict::Allow,
            };
            share_units(store_units, root)?;
            verdict
        }
        HookEvent::Secrets => secrets_verdict(harness, &payload),
        // `answer_hook` answers these before asking for a verdict, and an allow changes nothing in the session.
        HookEvent::Filter | HookEvent::Herdr | HookEvent::Mending => HookVerdict::Allow,
    };
    Ok(verdict)
}

/// Reports the session that `payload` names to the daemon, which reads its transcript to see that the agent acts. It does
/// nothing outside an agent, or when the payload names no transcript. A failed report goes to stderr, because an error
/// here would make `secrets` refuse the call.
fn report_transcript(harness: HarnessKind, payload: &serde_json::Value) {
    let HookSession { session_id, root_session_id, transcript, .. } = from_hook(harness, payload);
    let Some(socket) = agent_socket().filter(|_| !transcript.as_os_str().is_empty()) else {
        return;
    };
    let session = ReportedSession { harness, session_id, root_session_id, transcript };
    if let Err(err) = report_session(&socket, &session) {
        // The verdict must stand even when stderr takes nothing.
        drop(writeln!(io::stderr().lock(), "egregore: the session's transcript was not reported: {err}"));
    }
}

/// How long `start` copies compiled dependencies. A harness stops the hook after 30 seconds, and a file system that cannot
/// share blocks between files, such as ext4, copies every byte.
const TAKE_LIMIT: Duration = Duration::from_secs(20);

/// Copies compiled dependencies with `copy` between the worktree at `root` and the shared directory that the launch
/// named, if any. A failed copy costs the agent only build time, so it goes to stderr and changes no verdict.
///
/// # Errors
///
/// Returns [`Error::Io`] if stderr cannot take the failure.
fn share_units(copy: fn(&Path, &Path) -> Result<()>, root: Option<&Path>) -> Result<()> {
    let (Some(root), Some(shared_target)) = (root, env::var_os(SHARED_TARGET_ENV)) else {
        return Ok(());
    };
    copy(root, Path::new(&shared_target)).or_else(|err| {
        writeln!(
            io::stderr().lock(),
            "egregore: not every compiled dependency was shared, so Cargo compiles it: {err}"
        )?;
        Ok(())
    })
}

/// Runs the project's checks before the agent ends its turn. A servitor that was asked to stop ends it unchecked,
/// since its work is unfinished. Its next turn end after it continues runs the checks.
fn stop_verdict(root: &Path) -> Result<HookVerdict> {
    if stop_asked()? {
        return Ok(HookVerdict::Allow);
    }
    let config = ProjectConfig::load_from_repo(root)?;
    let verdict = run_stop(root, &config.verify_cmd, &config.default_branch)?;
    // Ask again, since a stop request can arrive while the checks run.
    if matches!(verdict, HookVerdict::Refuse(_)) && stop_asked()? {
        return Ok(HookVerdict::Allow);
    }
    Ok(verdict)
}

/// Returns whether the daemon asked the agent this hook runs in to stop. Without an agent socket, or when the daemon
/// cannot say, it returns `false`, so the checks run.
///
/// # Errors
///
/// Returns [`Error::Io`] if stderr cannot take the warning that the daemon could not say.
fn stop_asked() -> Result<bool> {
    let Some(socket) = agent_socket() else {
        return Ok(false);
    };
    ask_stop_asked(&socket).or_else(|err| {
        writeln!(io::stderr().lock(), "egregore: {err}, so the checks run")?;
        Ok(false)
    })
}

/// Returns the text of `file`, or else the payload's string field `key`.
fn file_or_field(file: Option<&Path>, payload: &serde_json::Value, key: &str) -> Result<String> {
    match file {
        Some(path) => Ok(fs::read_to_string(path)?),
        None => Ok(payload.get(key).and_then(serde_json::Value::as_str).unwrap_or("").to_owned()),
    }
}

fn secrets_verdict(harness: HarnessKind, payload: &serde_json::Value) -> HookVerdict {
    let call = match ToolCall::from_hook_payload(harness, payload) {
        Ok(call) => call,
        Err(reason) => return HookVerdict::Refuse(unchecked_refusal(&reason)),
    };
    // Only a shell command can reach the project's own forge host, so other calls skip reading the manifest.
    let forge = match call.input {
        ToolInput::Shell(_) => match enclosing_forge(&call.cwd) {
            Ok(forge) => forge,
            Err(reason) => return HookVerdict::Refuse(unchecked_refusal(&reason)),
        },
        ToolInput::Text(_) => None,
    };
    run_secrets(&call, forge.as_ref().and_then(|forge| forge.host.as_deref()), &BetterleaksScanner, read_lossily)
}

fn enclosing_forge(dir: &Path) -> std::result::Result<Option<ForgeConfig>, String> {
    let Some(root) = project_root(dir) else {
        return Ok(None);
    };
    manifest_defaults(None)
        .and_then(|defaults| ProjectConfig::load_forge(root, &defaults))
        .map(Some)
        .map_err(|err| format!("cannot read the project manifest: {err}"))
}

/// Returns the nearest directory at or above `dir` that holds `.agents/egregore.toml`.
fn project_root(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|ancestor| ProjectConfig::manifest_path(ancestor).is_file())
}

fn read_lossily(path: &Path) -> std::io::Result<String> {
    fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use egregore_contracts::CiCheck;
    use egregore_harness_core::{HarnessKind, HookEvent, HookVerdict};
    use egregore_test_support::git::{TempRepo, git_in};

    use super::{
        checks_ci_must_repeat, describe_event, describe_git_hook, filter_reply, herdr_reply, hook_verdict,
        mending_reply,
    };

    /// A git checkout of a project whose agent works in `crates/cli`.
    struct Project {
        checkout: TempRepo,
    }

    impl Project {
        fn new(manifest: &str) -> Self {
            let project = Self { checkout: TempRepo::new("hook-root").expect("directory") };
            project.write(".agents/egregore.toml", manifest);
            fs::create_dir_all(project.subdirectory()).expect("subdirectory");
            project.git(&["init", "--quiet"]);
            project
        }

        fn write(&self, relative: &str, content: &str) {
            self.checkout.write(relative, content).expect("write");
        }

        fn subdirectory(&self) -> PathBuf {
            self.checkout.path.join("crates/cli")
        }

        fn git(&self, args: &[&str]) -> String {
            git_in(&self.checkout.path, args).expect("git")
        }

        /// Runs `event` the way Claude Code does from an agent that ran `cd crates/cli`.
        fn hook_from_subdirectory(&self, event: HookEvent, edited: Option<&Path>) -> HookVerdict {
            let mut payload = serde_json::json!({ "cwd": self.subdirectory() });
            if let Some(path) = edited {
                payload["tool_input"] = serde_json::json!({ "file_path": path });
            }
            hook_verdict(HarnessKind::Claude, event, Some(payload.to_string()), None, "HEAD").expect("hook runs")
        }
    }

    #[test]
    fn start_from_a_subdirectory_points_the_project_at_its_githooks() {
        // Setup
        let project = Project::new("");
        project.write(".githooks/commit-msg", "#!/bin/sh\n");

        // Execute
        let verdict = project.hook_from_subdirectory(HookEvent::Start, None);

        // Assert
        assert_eq!(verdict, HookVerdict::Allow);
        assert_eq!(project.git(&["config", "core.hooksPath"]), ".githooks");
    }

    #[test]
    fn guard_from_a_subdirectory_refuses_an_edit_to_a_guardrail_at_the_project_root() {
        // Setup
        let project = Project::new("");
        project.write(".agents/guardrails", "AGENTS.md\n");

        // Execute
        let verdict = project.hook_from_subdirectory(HookEvent::Guard, Some(&project.checkout.path.join("AGENTS.md")));

        // Assert
        assert!(matches!(verdict, HookVerdict::Refuse(reason) if reason.contains("AGENTS.md is a guardrail file")));
    }

    #[test]
    fn stop_from_a_subdirectory_runs_the_projects_verify_cmd() {
        // Setup
        let project = Project::new("verify_cmd = [\"false\"]\n");
        project.write("crates/cli/src/lib.rs", "pub fn changed() {}\n");

        // Execute
        let verdict = project.hook_from_subdirectory(HookEvent::Stop, None);

        // Assert
        assert!(matches!(verdict, HookVerdict::Refuse(reason) if reason.starts_with("Checks failed")));
    }

    #[test]
    fn filter_keeps_the_original_output_when_the_payload_is_not_json() {
        // Setup
        let payload = "{not json";

        // Execute
        let replies = [HarnessKind::Claude, HarnessKind::Antigravity, HarnessKind::Pi]
            .map(|harness| filter_reply(harness, payload));

        // Assert
        assert_eq!(replies, [None, None, None]);
    }

    #[test]
    fn a_session_in_a_herdr_terminal_learns_to_start_subagents_and_any_other_hears_nothing() {
        // Execute
        let [inside, outside, unset] =
            [Some("t1"), None, Some("")].map(|terminal| HarnessKind::ALL.map(|harness| herdr_reply(harness, terminal)));

        // Assert
        let claude: serde_json::Value = serde_json::from_str(&inside[0]).expect("JSON");
        let context = claude["hookSpecificOutput"]["additionalContext"].as_str().expect("context");
        assert!(context.starts_with("The environment is Herdr"), "{context}");
        assert!(inside[1].contains("injectSteps") && inside[1].contains("agy -i"), "{}", inside[1]);
        assert!(inside[2].contains("hc run --bg"), "{}", inside[2]);
        assert_eq!(outside, ["", "{}", ""]);
        assert_eq!(unset, outside);
    }

    #[test]
    fn a_failed_tool_call_brings_up_the_mending_skill_in_every_harness() {
        // Setup
        let project = Project::new("");
        project.write("failed.jsonl", r#"{"type":"GENERIC","status":"ERROR","error":"file does not exist"}"#);
        project.write("passed.jsonl", r#"{"type":"GENERIC","status":"DONE","exit_code":0}"#);
        let after = |transcript| serde_json::json!({ "transcriptPath": project.checkout.path.join(transcript) });

        // Execute
        let [claude, agy, pi] =
            HarnessKind::ALL.map(|harness| mending_reply(harness, &after("failed.jsonl")).expect("a reply"));
        let agy_after_a_pass = mending_reply(HarnessKind::Antigravity, &after("passed.jsonl")).expect("a reply");

        // Assert
        let claude: serde_json::Value = serde_json::from_str(&claude).expect("JSON");
        let agy: serde_json::Value = serde_json::from_str(&agy).expect("JSON");
        assert_eq!(claude["hookSpecificOutput"]["hookEventName"], "PostToolUseFailure");
        assert_eq!(claude["hookSpecificOutput"]["additionalContext"], pi);
        assert_eq!(agy["injectSteps"][0]["systemMessage"]["systemMessage"], pi);
        assert!(pi.contains("`egregore snag`"), "{pi}");
        assert_eq!(agy_after_a_pass, "{}");
    }

    #[test]
    fn a_listed_hook_names_the_roles_that_launch_with_it_and_where_ci_repeats_it() {
        // Execute
        let [guard, secrets, commit_msg] =
            [HookEvent::Guard, HookEvent::Secrets, HookEvent::CommitMsg].map(describe_event);

        // Assert
        assert!(guard.starts_with("guard\n  Kind:    quality\n"), "{guard}");
        assert!(guard.contains("  Roles:   spec, implementation\n"), "{guard}");
        assert!(guard.contains("  CI:      review triage must hold"), "{guard}");
        assert!(secrets.contains("  Kind:    safety\n"), "{secrets}");
        assert!(secrets.contains("  Roles:   spec, implementation, reviewer, aeon, archon\n"), "{secrets}");
        assert!(commit_msg.contains("  Roles:   none"), "{commit_msg}");
    }

    #[test]
    fn a_listed_git_hook_names_its_script() {
        // Execute
        let block = describe_git_hook("pre-commit");

        // Assert
        assert!(block.starts_with("pre-commit\n  Kind:    quality\n"), "{block}");
        assert!(block.contains("`.githooks/pre-commit`") && block.contains("must run the same script"), "{block}");
    }

    #[test]
    fn ci_must_repeat_the_guard_the_stop_checks_and_the_git_hooks() {
        // Execute
        let checks = checks_ci_must_repeat();

        // Assert
        assert_eq!(checks, [CiCheck::Guardrails, CiCheck::Verify, CiCheck::GitHook]);
    }
}
