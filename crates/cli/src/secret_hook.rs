//! `egregore hook <harness> secrets`: runs the secret guard on a pre-tool-use payload.

use std::fs;
use std::path::Path;

use egregore_adapters::betterleaks::BetterleaksScanner;
use egregore_domain::config::ProjectConfig;
use egregore_domain::hooks::{HarnessKind, HookVerdict};
use egregore_domain::secret_guard::{ToolCall, ToolInput, unchecked_refusal};
use egregore_engine::secret_guard::run_secrets;

/// Decides whether the tool call in `payload` may run. A payload it cannot read is refused.
pub(crate) fn secrets_verdict(harness: HarnessKind, payload: &serde_json::Value) -> HookVerdict {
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

/// Returns the manifest of the nearest project around `dir`, if any, so an agent in a subdirectory keeps its
/// project's `[forge].host`.
fn enclosing_project(dir: &Path) -> Result<Option<ProjectConfig>, String> {
    let Some(root) = dir.ancestors().find(|ancestor| ancestor.join(".agents").join("egregore.toml").is_file()) else {
        return Ok(None);
    };
    ProjectConfig::load_from_repo(root).map(Some).map_err(|err| format!("cannot read the project manifest: {err}"))
}

/// Reads a file as text, keeping what is not UTF-8 as replacement characters, so a binary upload is scanned too.
fn read_lossily(path: &Path) -> std::io::Result<String> {
    fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}
