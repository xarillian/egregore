//! `egregore hook`: lifecycle hook handler for Claude Code, Antigravity, and Pi.

use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, ValueEnum};

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_workflows::hooks::{run_commit_msg, run_preflight};
use egregore_factory_workflows::lint::LintDeps;
use egregore_harness_adapters::hooks::{
    extract_already_sent_back, extract_hook_directory, extract_hook_target, format_filter_reply, format_hook_reply,
};
use egregore_harness_core::{HarnessKind, HookEvent, HookVerdict};
use egregore_harness_env::guardrails::{run_guard, run_start, run_stop};
use egregore_harness_env::secret_guard::{BetterleaksScanner, ToolCall, ToolInput, run_secrets, unchecked_refusal};
use egregore_swarm_runtime::git::LocalGit;

use crate::wiring::{decision_model, lint_fallback};

#[derive(Args)]
pub(crate) struct HookArgs {
    #[arg(value_enum)]
    harness: CliHarness,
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
enum CliHarness {
    Claude,
    Antigravity,
    Pi,
}

impl From<CliHarness> for HarnessKind {
    fn from(value: CliHarness) -> Self {
        match value {
            CliHarness::Claude => Self::Claude,
            CliHarness::Antigravity => Self::Antigravity,
            CliHarness::Pi => Self::Pi,
        }
    }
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
        }
    }
}

pub(crate) fn handle_hook(args: HookArgs) -> Result<ExitCode> {
    let harness: HarnessKind = args.harness.into();
    let event: HookEvent = args.event.into();
    if event == HookEvent::Filter {
        return filter_hook(harness, args.payload);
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
        Some(arg) if !(event == HookEvent::CommitMsg && Path::new(&arg).is_file()) => arg,
        Some(path_str) if event == HookEvent::CommitMsg => {
            let msg = fs::read_to_string(path_str)?;
            return Ok(run_commit_msg(&msg));
        }
        None => read_stdin()?,
        Some(_) => String::new(),
    };

    let payload: serde_json::Value = if raw.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(&raw).map_err(|err| Error::Validation(format!("invalid hook JSON payload: {err}")))?
    };

    let directory = extract_hook_directory(harness, &payload);
    // Harnesses report the session's current directory, which follows a `cd`, so the project is found above it.
    let project = project_root(&directory).unwrap_or(&directory);
    let already_sent_back = extract_already_sent_back(harness, &payload);

    let verdict = match event {
        HookEvent::Start => run_start(project)?,
        HookEvent::Guard => {
            let target = file_arg.map(Path::to_path_buf).or_else(|| extract_hook_target(harness, &payload));
            match target {
                Some(path) => {
                    let config_path = project.join(".agents").join("egregore.toml");
                    let guard_cmd =
                        if config_path.is_file() { ProjectConfig::load_from_repo(project)?.guard_cmd } else { None };
                    run_guard(project, &directory.join(path), guard_cmd.as_deref())?
                }
                None => HookVerdict::Allow,
            }
        }
        HookEvent::CommitMsg => {
            let msg = match file_arg {
                Some(path) => fs::read_to_string(path)?,
                None => payload.get("message").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            };
            run_commit_msg(&msg)
        }
        HookEvent::Preflight => {
            let body = match file_arg {
                Some(path) => fs::read_to_string(path)?,
                None => payload.get("body").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            };
            let branch = payload.get("head_ref").and_then(serde_json::Value::as_str).unwrap_or(head_ref);
            let connect = decision_model(None, None);
            let fallback = lint_fallback(None, None);
            let lints = LintDeps { git: &LocalGit::default(), connect: &connect, fallback: &fallback };
            run_preflight(&directory, &body, branch, None, &lints)?
        }
        HookEvent::Stop => {
            if already_sent_back || !project.join(".agents").join("egregore.toml").is_file() {
                HookVerdict::Allow
            } else {
                let config = ProjectConfig::load_from_repo(project)?;
                run_stop(project, &config.verify_cmd, &config.default_branch)?
            }
        }
        HookEvent::Secrets => secrets_verdict(harness, &payload),
        // `handle_hook` answers `filter` before asking for a verdict, and an allow keeps the command's output.
        HookEvent::Filter => HookVerdict::Allow,
    };
    Ok(verdict)
}

fn secrets_verdict(harness: HarnessKind, payload: &serde_json::Value) -> HookVerdict {
    let call = match ToolCall::from_hook_payload(harness, payload) {
        Ok(call) => call,
        Err(reason) => return HookVerdict::Refuse(unchecked_refusal(&reason)),
    };
    // Only a shell command can reach the project's own forge host, so other calls skip reading the manifest.
    let project = match call.input {
        ToolInput::Shell(_) => match enclosing_project(&call.cwd) {
            Ok(project) => project,
            Err(reason) => return HookVerdict::Refuse(unchecked_refusal(&reason)),
        },
        ToolInput::Text(_) => None,
    };
    run_secrets(&call, project.as_ref().and_then(|p| p.forge.host.as_deref()), &BetterleaksScanner, read_lossily)
}

fn enclosing_project(dir: &Path) -> std::result::Result<Option<ProjectConfig>, String> {
    let Some(root) = project_root(dir) else {
        return Ok(None);
    };
    ProjectConfig::load_from_repo(root).map(Some).map_err(|err| format!("cannot read the project manifest: {err}"))
}

/// Returns the nearest directory at or above `dir` that holds `.agents/egregore.toml`.
fn project_root(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|ancestor| ancestor.join(".agents").join("egregore.toml").is_file())
}

fn read_lossily(path: &Path) -> std::io::Result<String> {
    fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use egregore_harness_core::{HarnessKind, HookEvent, HookVerdict};

    use super::{filter_reply, hook_verdict};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// A git checkout of a project whose agent works in `crates/cli`, removed on drop.
    struct Project {
        root: PathBuf,
    }

    impl Project {
        fn new(manifest: &str) -> Self {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!("egregore-hook-root-{}-{id}", std::process::id()));
            drop(fs::remove_dir_all(&root));
            let project = Self { root };
            project.write(".agents/egregore.toml", manifest);
            fs::create_dir_all(project.subdirectory()).expect("subdirectory");
            project.git(&["init", "--quiet"]);
            project
        }

        fn write(&self, relative: &str, content: &str) {
            let path = self.root.join(relative);
            fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            fs::write(path, content).expect("write");
        }

        fn subdirectory(&self) -> PathBuf {
            self.root.join("crates/cli")
        }

        fn git(&self, args: &[&str]) -> String {
            let output = Command::new("git").args(args).current_dir(&self.root).output().expect("git");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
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

    impl Drop for Project {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.root));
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
        let verdict = project.hook_from_subdirectory(HookEvent::Guard, Some(&project.root.join("AGENTS.md")));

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
}
