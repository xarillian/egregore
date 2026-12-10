//! `egregore hook <harness> secrets`: reads a pre-tool-use payload and runs the secret guard on it.
//!
//! Every failure becomes a refusal here. Claude Code and agy run the tool call when a hook exits with anything but a
//! refusal, so an error that reached `main` would let the call through.

use std::fs;
use std::io::{self, Read as _};

use egregore_adapters::betterleaks::BetterleaksScanner;
use egregore_domain::config::ProjectConfig;
use egregore_domain::hooks::{HarnessKind, HookVerdict};
use egregore_domain::secret_guard::{ToolCall, unchecked_refusal};
use egregore_engine::secret_guard::run_secrets;

/// Decides whether the tool call in `payload` (stdin when `None`) may run.
pub(crate) fn secrets_verdict(harness: HarnessKind, payload: Option<String>) -> HookVerdict {
    match read_tool_call(harness, payload) {
        Ok(call) => {
            let project = ProjectConfig::load_from_repo(&call.cwd).ok();
            run_secrets(&call, project.as_ref(), &BetterleaksScanner, |path| fs::read_to_string(path))
        }
        Err(reason) => HookVerdict::Refuse(unchecked_refusal(&reason)),
    }
}

fn read_tool_call(harness: HarnessKind, payload: Option<String>) -> Result<ToolCall, String> {
    let raw = match payload {
        Some(raw) => raw,
        None => {
            let mut raw = String::new();
            io::stdin().read_to_string(&mut raw).map_err(|err| format!("cannot read the payload: {err}"))?;
            raw
        }
    };
    let payload = serde_json::from_str(&raw).map_err(|err| format!("the payload is not JSON: {err}"))?;
    ToolCall::from_hook_payload(harness, &payload)
}
