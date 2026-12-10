//! `egregore hook <harness> secrets`: runs the secret guard on a pre-tool-use payload.

use std::fs;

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
        ToolInput::Shell(_) => ProjectConfig::load_from_repo(&call.cwd).ok(),
        ToolInput::Text(_) => None,
    };
    run_secrets(&call, project.as_ref(), &BetterleaksScanner, |path| fs::read_to_string(path))
}
