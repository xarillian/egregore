//! `egregore hook`: lifecycle hook handler for Claude Code, Antigravity, and Pi.

use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, ValueEnum};

use egregore_domain::config::ProjectConfig;
use egregore_domain::error::{Error, Result};
use egregore_domain::hooks::{HarnessKind, HookEvent, HookVerdict};
use egregore_domain::secret_guard::{ToolCall, ToolInput, unchecked_refusal};
use egregore_engine::hooks::{run_commit_msg, run_guard, run_preflight, run_start, run_stop};
use egregore_engine::lint::LintDeps;
use egregore_engine::secret_guard::run_secrets;
use egregore_harnesses::hooks::{
    extract_already_sent_back, extract_hook_directory, extract_hook_target, format_hook_reply,
};
use egregore_runtime::betterleaks::BetterleaksScanner;
use egregore_runtime::git::LocalGit;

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
        }
    }
}

pub(crate) fn handle_hook(args: HookArgs) -> Result<ExitCode> {
    let harness: HarnessKind = args.harness.into();
    let event: HookEvent = args.event.into();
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
        None => {
            let mut buf = String::new();
            io::stdin().read_to_string(&mut buf)?;
            buf
        }
        Some(_) => String::new(),
    };

    let payload: serde_json::Value = if raw.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(&raw).map_err(|err| Error::Validation(format!("invalid hook JSON payload: {err}")))?
    };

    let directory = extract_hook_directory(harness, &payload);
    let already_sent_back = extract_already_sent_back(harness, &payload);

    let verdict = match event {
        HookEvent::Start => run_start(&directory)?,
        HookEvent::Guard => {
            let target = file_arg.map(Path::to_path_buf).or_else(|| extract_hook_target(harness, &payload));
            match target {
                Some(path) => run_guard(&directory, &path)?,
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
            if already_sent_back {
                HookVerdict::Allow
            } else {
                run_stop(&directory)?
            }
        }
        HookEvent::Secrets => secrets_verdict(harness, &payload),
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
    run_secrets(&call, project.as_ref(), &BetterleaksScanner, read_lossily)
}

fn enclosing_project(dir: &Path) -> std::result::Result<Option<ProjectConfig>, String> {
    let Some(root) = dir.ancestors().find(|ancestor| ancestor.join(".agents").join("egregore.toml").is_file()) else {
        return Ok(None);
    };
    ProjectConfig::load_from_repo(root).map(Some).map_err(|err| format!("cannot read the project manifest: {err}"))
}

fn read_lossily(path: &Path) -> std::io::Result<String> {
    fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}
