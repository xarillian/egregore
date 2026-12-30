//! Bidirectional stdio NDJSON command builders and codecs for `claude`, `agy`, and `pi`.

use serde_json::{Value, json};

use egregore_contracts::error::Result;
use egregore_harness_core::HarnessKind;
use egregore_harness_core::stdio::{StdioCodec, StdioLaunchSpec, TurnOutcome, TurnUsage, WorkerEvent};
use egregore_harness_env::environment::{self, LaunchEnvironment, Machine};
use egregore_harness_env::identity::{AgentIdentityConfig, AttributionCheck, wrap_with_identity};

use crate::allowance::claude_stream_limits;
use crate::launch::{push_flag_if_set, resolve_antigravity_model_and_mode, start};

/// Returns the wire-protocol codec for `harness`.
#[must_use]
pub fn codec_for(harness: HarnessKind) -> Box<dyn StdioCodec> {
    match harness {
        HarnessKind::Claude => Box::new(ClaudeStdioCodec),
        HarnessKind::Antigravity => Box::new(AntigravityStdioCodec),
        HarnessKind::Pi => Box::new(PiStdioCodec),
    }
}

/// Returns the argv that starts `spec.harness` in persistent stdio mode, wrapped with `identity`.
///
/// # Errors
///
/// Returns an error if preparing the harness environment or wrapping the identity fails.
pub fn build_stdio_command(
    spec: &StdioLaunchSpec,
    identity: &AgentIdentityConfig,
    machine: &Machine,
) -> Result<Vec<String>> {
    let inner = harness_stdio_command(spec, machine)?;
    let attribution = AttributionCheck::for_setting(spec.environment.declared.model_attribution())?;
    wrap_with_identity(inner, identity, &attribution)
}

/// Returns the argv that starts `spec.harness` in persistent stdio mode without identity wrapping.
///
/// # Errors
///
/// Returns an error if preparing the harness environment fails.
pub fn harness_stdio_command(spec: &StdioLaunchSpec, machine: &Machine) -> Result<Vec<String>> {
    let extra_context = match (spec.harness, spec.system_prompt.as_deref()) {
        (HarnessKind::Antigravity | HarnessKind::Pi, Some(text)) if !text.trim().is_empty() => Some(text),
        _ => None,
    };
    let launch = environment::prepare(&spec.environment, spec.harness, machine, extra_context)?;
    match spec.harness {
        HarnessKind::Claude => Ok(claude_stdio_command(spec, &launch)),
        HarnessKind::Antigravity => Ok(antigravity_stdio_command(spec, &launch)),
        HarnessKind::Pi => Ok(pi_stdio_command(spec, &launch)),
    }
}

fn claude_stdio_command(spec: &StdioLaunchSpec, launch: &LaunchEnvironment) -> Vec<String> {
    let mode = spec.mode.as_deref().map(str::trim).filter(|m| !m.is_empty()).unwrap_or("auto");
    let mut cmd = start(launch, "claude");
    cmd.extend([
        "-p".to_owned(),
        "--input-format".to_owned(),
        "stream-json".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--verbose".to_owned(),
        "--permission-prompts".to_owned(),
        "none".to_owned(),
        "--system-prompt-snapshot".to_owned(),
        "on".to_owned(),
        "--permission-mode".to_owned(),
        mode.to_owned(),
        "--autocompact".to_owned(),
        spec.environment.compaction.claude_autocompact(),
    ]);
    push_flag_if_set(&mut cmd, "--model", &spec.model);
    push_flag_if_set(&mut cmd, "--effort", &spec.effort);
    if spec.confinement.is_read_only() {
        // Keep Bash available so the agent can run `egregore` CLI commands; `bwrap` enforces read-only mounts.
        cmd.extend(["--disallowedTools".to_owned(), "Edit,Write,NotebookEdit".to_owned()]);
    }
    if let Some(session_id) = spec.resume_session_id.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
        cmd.extend(["--resume".to_owned(), session_id.to_owned()]);
    }
    if let Some(prompt) = spec.system_prompt.as_deref().filter(|p| !p.trim().is_empty()) {
        cmd.extend(["--append-system-prompt".to_owned(), prompt.to_owned()]);
    }
    cmd
}

fn antigravity_stdio_command(spec: &StdioLaunchSpec, launch: &LaunchEnvironment) -> Vec<String> {
    let (cli_model, cli_mode) = resolve_antigravity_model_and_mode(&spec.model, spec.mode.as_deref());
    let settings = json!({
        "trustedWorkspaces": [spec.cwd.display().to_string()],
    })
    .to_string();
    let mut cmd = start(launch, "agy");
    // `--input-format` and `--output-format` must precede `--print ""` because `--print` takes an optional prompt.
    cmd.extend([
        "--input-format".to_owned(),
        "stream-json".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--no-server".to_owned(),
        "--mode".to_owned(),
        cli_mode,
    ]);
    push_flag_if_set(&mut cmd, "--model", &cli_model);
    push_flag_if_set(&mut cmd, "--effort", &spec.effort);
    cmd.extend(["--settings".to_owned(), settings]);
    if let Some(session_id) = spec.resume_session_id.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
        cmd.extend(["--resume".to_owned(), session_id.to_owned()]);
    }
    cmd.extend(["--print".to_owned(), String::new()]);
    cmd
}

fn pi_stdio_command(spec: &StdioLaunchSpec, launch: &LaunchEnvironment) -> Vec<String> {
    let mut cmd = start(launch, "pi");
    cmd.extend(["--mode".to_owned(), "rpc".to_owned()]);
    push_flag_if_set(&mut cmd, "--model", &spec.model);
    push_flag_if_set(&mut cmd, "--thinking", &spec.effort);
    if let Some(dir) = &spec.session_dir {
        cmd.extend(["--session-dir".to_owned(), dir.display().to_string()]);
    }
    if let Some(session_id) = spec.resume_session_id.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
        cmd.extend(["--session".to_owned(), session_id.to_owned()]);
    }
    if spec.confinement.is_offline() {
        cmd.push("--offline".to_owned());
    }
    if spec.confinement.is_read_only() {
        // Keep `bash` so the agent can run `egregore` CLI commands while omitting file-editing tools.
        cmd.extend(["--tools".to_owned(), "read,grep,find,ls,bash".to_owned()]);
    }
    cmd
}

/// NDJSON codec for Claude Code (`claude -p --input-format stream-json --output-format stream-json --verbose`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaudeStdioCodec;

impl StdioCodec for ClaudeStdioCodec {
    fn harness(&self) -> HarnessKind {
        HarnessKind::Claude
    }

    fn encode_turn(&self, prompt: &str) -> String {
        json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": prompt,
            },
        })
        .to_string()
    }

    fn decode_line(&self, line: &str) -> Vec<WorkerEvent> {
        let Ok(doc) = serde_json::from_str::<Value>(line.trim()) else {
            return Vec::new();
        };
        let Some(kind) = doc.get("type").and_then(Value::as_str) else {
            return Vec::new();
        };
        match kind {
            "system" => decode_claude_system(&doc),
            "assistant" => decode_claude_assistant(&doc),
            "rate_limit_event" => decode_claude_rate_limit(&doc),
            "result" => decode_claude_result(&doc),
            _ => Vec::new(),
        }
    }
}

fn decode_claude_system(doc: &Value) -> Vec<WorkerEvent> {
    let subtype = doc.get("subtype").and_then(Value::as_str).unwrap_or("");
    let Some(session_id) = non_empty_str(doc.get("session_id")) else {
        return Vec::new();
    };
    if subtype != "init" && !subtype.is_empty() {
        return Vec::new();
    }
    let mut events = vec![WorkerEvent::SessionStarted { session_id: session_id.to_owned() }];
    if let Some(model) = non_empty_str(doc.get("model")) {
        events.push(WorkerEvent::ModelStarted { model: model.to_owned() });
    }
    events
}

fn decode_claude_assistant(doc: &Value) -> Vec<WorkerEvent> {
    let mut events = Vec::new();
    let Some(message) = doc.get("message") else {
        return events;
    };
    if let Some(blocks) = message.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = non_empty_str(block.get("text")) {
                        events.push(WorkerEvent::TextDelta { text: text.to_owned() });
                    }
                }
                Some("tool_use") => {
                    if let Some(name) = non_empty_str(block.get("name")) {
                        events.push(WorkerEvent::ToolCall { name: name.to_owned() });
                    }
                }
                _ => {}
            }
        }
    }
    // A subagent's usage says nothing about the session's own context.
    let own = doc.get("parent_tool_use_id").is_none_or(Value::is_null);
    if let Some(usage) = message.get("usage").map(parse_claude_usage)
        && own
        && !usage.is_empty()
    {
        events.push(WorkerEvent::Usage { usage });
    }
    events
}

fn decode_claude_rate_limit(doc: &Value) -> Vec<WorkerEvent> {
    let Some(info) = doc.get("rate_limit_info") else {
        return Vec::new();
    };
    let limits = claude_stream_limits(info);
    let mut events = Vec::new();
    if !limits.is_empty() {
        events.push(WorkerEvent::AllowanceRead { limits });
    }
    let status = info.get("status").and_then(Value::as_str).unwrap_or("");
    if status == "allowed" || status.is_empty() {
        return events;
    }
    let resets_at = info.get("resetsAt").and_then(Value::as_u64);
    let detail = info
        .get("rateLimitType")
        .and_then(Value::as_str)
        .map_or_else(|| status.to_owned(), |kind| format!("{status} ({kind})"));
    events.push(WorkerEvent::RateLimited { resets_at, detail });
    events
}

fn decode_claude_result(doc: &Value) -> Vec<WorkerEvent> {
    let session_id = non_empty_str(doc.get("session_id")).map(str::to_owned);
    let is_error = doc.get("is_error").and_then(Value::as_bool).unwrap_or(false);
    let subtype = doc.get("subtype").and_then(Value::as_str).unwrap_or("");
    let final_text = doc.get("result").and_then(Value::as_str).unwrap_or("").to_owned();
    let usage = doc.get("usage").map_or_else(TurnUsage::default, parse_claude_usage);
    let cost_microusd = doc.get("total_cost_usd").and_then(Value::as_f64).map_or(0, usd_to_microusd);
    let error_text = if is_error {
        let detail = if final_text.is_empty() { subtype.to_owned() } else { final_text.clone() };
        Some(detail)
    } else {
        None
    };
    let outcome = if error_text.as_deref().is_some_and(looks_rate_limited) || looks_rate_limited(subtype) {
        TurnOutcome::RateLimited
    } else if is_error {
        TurnOutcome::Error
    } else {
        TurnOutcome::Success
    };
    let mut events: Vec<WorkerEvent> = claude_context_windows(doc).collect();
    events.push(WorkerEvent::TurnCompleted { session_id, final_text, usage, cost_microusd, outcome, error_text });
    events
}

/// Returns the context window of each model that the turn ran, from the `result` frame's `modelUsage`.
fn claude_context_windows(doc: &Value) -> impl Iterator<Item = WorkerEvent> + '_ {
    doc.get("modelUsage").and_then(Value::as_object).into_iter().flatten().filter_map(|(model, usage)| {
        let tokens = usage.get("contextWindow").and_then(Value::as_u64)?;
        Some(WorkerEvent::ContextWindow { model: model.clone(), tokens })
    })
}

fn parse_claude_usage(val: &Value) -> TurnUsage {
    TurnUsage {
        input_tokens: val.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_creation_tokens: val.get("cache_creation_input_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_read_tokens: val.get("cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0),
        output_tokens: val.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        thinking_tokens: 0,
    }
}

/// NDJSON codec for Antigravity (`agy --input-format stream-json --output-format stream-json --no-server --print ""`).
#[derive(Debug, Clone, Copy, Default)]
pub struct AntigravityStdioCodec;

impl StdioCodec for AntigravityStdioCodec {
    fn harness(&self) -> HarnessKind {
        HarnessKind::Antigravity
    }

    fn encode_turn(&self, prompt: &str) -> String {
        json!({
            "event": "user",
            "message": {
                "role": "user",
                "content": prompt,
            },
        })
        .to_string()
    }

    fn decode_line(&self, line: &str) -> Vec<WorkerEvent> {
        let Ok(doc) = serde_json::from_str::<Value>(line.trim()) else {
            return Vec::new();
        };
        let Some(event) = doc.get("event").and_then(Value::as_str) else {
            return Vec::new();
        };
        match event {
            "init" => non_empty_str(doc.get("conversation_id"))
                .map(|id| vec![WorkerEvent::SessionStarted { session_id: id.to_owned() }])
                .unwrap_or_default(),
            "step_update" => decode_agy_step_update(&doc),
            "result" => decode_agy_result(&doc),
            _ => Vec::new(),
        }
    }
}

fn decode_agy_step_update(doc: &Value) -> Vec<WorkerEvent> {
    let mut events = Vec::new();
    let Some(step) = doc.get("step_update") else {
        return events;
    };
    let step_type = step.get("step_type").and_then(Value::as_str).unwrap_or("");
    let state = step.get("state").and_then(Value::as_str).unwrap_or("");
    if step_type == "user_input" && state == "ACTIVE" {
        events.push(WorkerEvent::TurnStarted);
    }
    if let Some(delta) = non_empty_str(step.get("text_delta")) {
        events.push(WorkerEvent::TextDelta { text: delta.to_owned() });
    }
    if let Some(name) = non_empty_str(step.get("tool_name")).or_else(|| non_empty_str(step.pointer("/tool_call/name")))
    {
        events.push(WorkerEvent::ToolCall { name: name.to_owned() });
    }
    if let Some(usage) = step.get("usage").map(parse_agy_usage)
        && !usage.is_empty()
    {
        events.push(WorkerEvent::Usage { usage });
    }
    events
}

fn decode_agy_result(doc: &Value) -> Vec<WorkerEvent> {
    let Some(result) = doc.get("result") else {
        return Vec::new();
    };
    let session_id = non_empty_str(result.get("conversation_id"))
        .or_else(|| non_empty_str(doc.get("conversation_id")))
        .map(str::to_owned);
    let status = result.get("status").and_then(Value::as_str).unwrap_or("");
    let final_text = result.get("response").and_then(Value::as_str).unwrap_or("").to_owned();
    let error = non_empty_str(result.get("error")).map(str::to_owned);
    let usage = result.get("usage").map_or_else(TurnUsage::default, parse_agy_usage);
    let outcome = if status.eq_ignore_ascii_case("SUCCESS") && error.is_none() {
        TurnOutcome::Success
    } else if error.as_deref().is_some_and(looks_rate_limited) {
        TurnOutcome::RateLimited
    } else {
        TurnOutcome::Error
    };
    let error_text = match outcome {
        TurnOutcome::Success => None,
        TurnOutcome::Error | TurnOutcome::RateLimited | TurnOutcome::Refused => {
            Some(error.unwrap_or_else(|| status.to_owned()))
        }
    };
    vec![WorkerEvent::TurnCompleted { session_id, final_text, usage, cost_microusd: 0, outcome, error_text }]
}

fn parse_agy_usage(val: &Value) -> TurnUsage {
    TurnUsage {
        input_tokens: val.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_creation_tokens: 0,
        cache_read_tokens: val.get("cache_read_tokens").and_then(Value::as_u64).unwrap_or(0),
        output_tokens: val.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        thinking_tokens: val.get("thinking_tokens").and_then(Value::as_u64).unwrap_or(0),
    }
}

/// NDJSON RPC codec for Pi (`pi --mode rpc`).
#[derive(Debug, Clone, Copy, Default)]
pub struct PiStdioCodec;

impl StdioCodec for PiStdioCodec {
    fn harness(&self) -> HarnessKind {
        HarnessKind::Pi
    }

    fn initial_handshake(&self) -> Option<String> {
        Some(r#"{"id":"init","type":"get_state"}"#.to_owned())
    }

    fn encode_turn(&self, prompt: &str) -> String {
        json!({
            "id": "turn",
            "type": "prompt",
            "message": prompt,
        })
        .to_string()
    }

    fn encode_abort(&self) -> Option<String> {
        Some(r#"{"id":"abort","type":"abort"}"#.to_owned())
    }

    fn decode_line(&self, line: &str) -> Vec<WorkerEvent> {
        let Ok(doc) = serde_json::from_str::<Value>(line.trim()) else {
            return Vec::new();
        };
        let Some(kind) = doc.get("type").and_then(Value::as_str) else {
            return Vec::new();
        };
        match kind {
            "response" => decode_pi_response(&doc),
            "agent_start" | "turn_start" => vec![WorkerEvent::TurnStarted],
            "message_update" => decode_pi_message_update(&doc),
            "message_end" => decode_pi_message_end(&doc),
            "agent_end" => decode_pi_agent_end(&doc),
            _ => Vec::new(),
        }
    }
}

fn decode_pi_response(doc: &Value) -> Vec<WorkerEvent> {
    let command = doc.get("command").and_then(Value::as_str).unwrap_or("");
    let success = doc.get("success").and_then(Value::as_bool).unwrap_or(true);
    if !success {
        let detail = non_empty_str(doc.get("error")).unwrap_or("pi RPC command failed").to_owned();
        let outcome = if looks_rate_limited(&detail) { TurnOutcome::RateLimited } else { TurnOutcome::Error };
        return vec![WorkerEvent::TurnCompleted {
            session_id: None,
            final_text: String::new(),
            usage: TurnUsage::default(),
            cost_microusd: 0,
            outcome,
            error_text: Some(detail),
        }];
    }
    if command == "get_state"
        && let Some(session_id) = non_empty_str(doc.pointer("/data/sessionId"))
    {
        let mut events = vec![WorkerEvent::SessionStarted { session_id: session_id.to_owned() }];
        events.extend(pi_model_events(doc));
        return events;
    }
    Vec::new()
}

/// Returns the session's model and its context window, from a `get_state` response.
fn pi_model_events(doc: &Value) -> Vec<WorkerEvent> {
    let Some(model) = non_empty_str(doc.pointer("/data/model/id")) else {
        return Vec::new();
    };
    let mut events = vec![WorkerEvent::ModelStarted { model: model.to_owned() }];
    if let Some(tokens) = doc.pointer("/data/model/contextWindow").and_then(Value::as_u64) {
        events.push(WorkerEvent::ContextWindow { model: model.to_owned(), tokens });
    }
    events
}

fn decode_pi_message_update(doc: &Value) -> Vec<WorkerEvent> {
    let Some(ev) = doc.get("assistantMessageEvent") else {
        return Vec::new();
    };
    match ev.get("type").and_then(Value::as_str) {
        Some("text_delta") => non_empty_str(ev.get("delta"))
            .map(|delta| vec![WorkerEvent::TextDelta { text: delta.to_owned() }])
            .unwrap_or_default(),
        Some("toolcall_start" | "tool_use") => non_empty_str(ev.get("toolName"))
            .or_else(|| non_empty_str(ev.pointer("/partial/name")))
            .map(|name| vec![WorkerEvent::ToolCall { name: name.to_owned() }])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn decode_pi_message_end(doc: &Value) -> Vec<WorkerEvent> {
    let Some(msg) = doc.get("message") else {
        return Vec::new();
    };
    if msg.get("role").and_then(Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    let mut events = Vec::new();
    if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
        for block in blocks {
            if matches!(block.get("type").and_then(Value::as_str), Some("toolCall" | "tool_use"))
                && let Some(name) = non_empty_str(block.get("name"))
            {
                events.push(WorkerEvent::ToolCall { name: name.to_owned() });
            }
        }
    }
    if let Some(usage) = msg.get("usage").map(parse_pi_usage)
        && !usage.is_empty()
    {
        events.push(WorkerEvent::Usage { usage });
    }
    events
}

fn decode_pi_agent_end(doc: &Value) -> Vec<WorkerEvent> {
    let messages = doc.get("messages").and_then(Value::as_array);
    let last_assistant =
        messages.into_iter().flatten().rev().find(|msg| msg.get("role").and_then(Value::as_str) == Some("assistant"));
    let mut final_text = String::new();
    let mut usage = TurnUsage::default();
    let mut error_text = None;
    let mut is_error = false;
    if let Some(msg) = last_assistant {
        if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
            for block in blocks {
                if block.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = block.get("text").and_then(Value::as_str)
                {
                    final_text.push_str(text);
                }
            }
        }
        if let Some(u) = msg.get("usage") {
            usage = parse_pi_usage(u);
        }
        if msg.get("stopReason").and_then(Value::as_str) == Some("error") {
            is_error = true;
            error_text = non_empty_str(msg.get("errorMessage")).map(str::to_owned);
        }
    }
    let outcome = if error_text.as_deref().is_some_and(looks_rate_limited) {
        TurnOutcome::RateLimited
    } else if is_error {
        TurnOutcome::Error
    } else {
        TurnOutcome::Success
    };
    vec![WorkerEvent::TurnCompleted { session_id: None, final_text, usage, cost_microusd: 0, outcome, error_text }]
}

fn parse_pi_usage(val: &Value) -> TurnUsage {
    TurnUsage {
        input_tokens: val.get("input").and_then(Value::as_u64).unwrap_or(0),
        cache_creation_tokens: val.get("cacheWrite").and_then(Value::as_u64).unwrap_or(0),
        cache_read_tokens: val.get("cacheRead").and_then(Value::as_u64).unwrap_or(0),
        output_tokens: val.get("output").and_then(Value::as_u64).unwrap_or(0),
        thinking_tokens: 0,
    }
}

fn non_empty_str(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn usd_to_microusd(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        return 0;
    }
    let scaled = (usd * 1_000_000.0).round();
    format!("{scaled:.0}").parse::<u64>().unwrap_or(u64::MAX)
}

fn looks_rate_limited(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("429")
        || lower.contains("quota")
        || lower.contains("usage limit")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use egregore_contracts::model_attribution::ModelAttribution;
    use egregore_harness_core::environment::{
        CodeIntelligence, Compaction, DeclaredEnvironment, EnvironmentSpec, Subagents, ToolRestrictions,
    };
    use egregore_harness_core::stdio::{
        StdioCodec, StdioConfinement, StdioLaunchSpec, TurnOutcome, TurnUsage, WorkerEvent,
    };
    use egregore_harness_core::{HarnessKind, HookEvent};
    use egregore_harness_env::environment::{LaunchEnvironment, Machine};
    use egregore_harness_env::identity::AgentIdentityConfig;

    use super::{
        AntigravityStdioCodec, ClaudeStdioCodec, PiStdioCodec, antigravity_stdio_command, build_stdio_command,
        claude_stdio_command, codec_for, pi_stdio_command, usd_to_microusd,
    };
    use egregore_contracts::usage::{AllowanceLimit, LimitWindow};

    fn sample_spec(harness: HarnessKind) -> StdioLaunchSpec {
        StdioLaunchSpec {
            harness,
            model: "sonnet".to_owned(),
            effort: "medium".to_owned(),
            mode: None,
            cwd: PathBuf::from("/state/egregore/archons/herald/workspace"),
            system_prompt: Some("You are the herald.".to_owned()),
            environment: EnvironmentSpec {
                scope_label: "machine".to_owned(),
                profile_label: "herald".to_owned(),
                repo_root: None,
                declared: DeclaredEnvironment::default(),
                baseline_skills: Vec::new(),
                hook_events: vec![HookEvent::Secrets, HookEvent::Filter],
                removed_tools: ToolRestrictions::default(),
                code_intelligence: CodeIntelligence::Disabled,
                subagents: Subagents::Unavailable,
                compaction: Compaction::At(400_000),
                limits: None,
            },
            resume_session_id: Some("sess-42".to_owned()),
            session_dir: Some(PathBuf::from("/state/egregore/archons/herald/sessions")),
            confinement: StdioConfinement::ReadOnlyOffline,
        }
    }

    #[test]
    fn every_harness_checks_commits_for_model_attribution_in_stdio_mode_until_its_archon_allows_it() {
        // Setup
        let root = std::env::temp_dir().join(format!("egregore-stdio-attribution-{}", std::process::id()));
        let machine = Machine::new(&root.join("home"), &root.join("state"));
        let identity = AgentIdentityConfig::operator(["TYPESAFE_API_KEY"]);
        let script = |harness, model_attribution| {
            let mut spec = sample_spec(harness);
            spec.environment.declared.model_attribution = model_attribution;
            build_stdio_command(&spec, &identity, &machine).expect("cmd").swap_remove(2)
        };

        for harness in HarnessKind::ALL {
            // Execute
            let refused = script(harness, None);
            let allowed = script(harness, Some(ModelAttribution::Allowed));

            // Assert
            assert!(refused.contains("hook commit-attribution"), "{refused}");
            assert!(!allowed.contains("hook commit-attribution"), "{allowed}");
        }
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn claude_stdio_command_includes_stream_json_snapshot_resume_budget_and_restricted() {
        // Setup
        let spec = sample_spec(HarnessKind::Claude);

        // Execute
        let cmd = claude_stdio_command(&spec, &LaunchEnvironment::default());

        // Assert
        assert_eq!(cmd[0], "claude");
        assert!(cmd.windows(2).any(|w| w == ["--input-format", "stream-json"]));
        assert!(cmd.windows(2).any(|w| w == ["--output-format", "stream-json"]));
        assert!(cmd.iter().any(|w| w == "--verbose"));
        assert!(cmd.windows(2).any(|w| w == ["--permission-prompts", "none"]));
        assert!(cmd.windows(2).any(|w| w == ["--system-prompt-snapshot", "on"]));
        assert!(cmd.windows(2).any(|w| w == ["--disallowedTools", "Edit,Write,NotebookEdit"]));
        assert!(!cmd.iter().any(|w| w == "--restricted"));
        assert!(!cmd.iter().any(|w| w == "--max-budget-usd"));
        assert!(cmd.windows(2).any(|w| w == ["--resume", "sess-42"]));
        assert!(cmd.windows(2).any(|w| w == ["--append-system-prompt", "You are the herald."]));
    }

    #[test]
    fn antigravity_stdio_command_places_stream_json_before_print_and_uses_no_server() {
        // Setup
        let spec = sample_spec(HarnessKind::Antigravity);

        // Execute
        let cmd = antigravity_stdio_command(&spec, &LaunchEnvironment::default());

        // Assert
        let input_idx = cmd.iter().position(|w| w == "--input-format").expect("input-format");
        let output_idx = cmd.iter().position(|w| w == "--output-format").expect("output-format");
        let print_idx = cmd.iter().position(|w| w == "--print").expect("print");
        assert!(input_idx < print_idx && output_idx < print_idx, "flags must precede --print: {cmd:?}");
        assert_eq!(cmd.get(print_idx + 1).map(String::as_str), Some(""));
        assert!(cmd.iter().any(|w| w == "--no-server"));
        assert!(!cmd.iter().any(|w| w == "--print-timeout"));
        assert!(cmd.windows(2).any(|w| w == ["--resume", "sess-42"]));
    }

    #[test]
    fn pi_stdio_command_sets_rpc_mode_session_dir_offline_and_readonly_tools() {
        // Setup
        let spec = sample_spec(HarnessKind::Pi);

        // Execute
        let cmd = pi_stdio_command(&spec, &LaunchEnvironment::default());

        // Assert
        assert_eq!(cmd[0], "pi");
        assert!(cmd.windows(2).any(|w| w == ["--mode", "rpc"]));
        assert!(cmd.windows(2).any(|w| w == ["--session-dir", "/state/egregore/archons/herald/sessions"]));
        assert!(cmd.windows(2).any(|w| w == ["--session", "sess-42"]));
        assert!(cmd.iter().any(|w| w == "--offline"));
        assert!(cmd.windows(2).any(|w| w == ["--tools", "read,grep,find,ls,bash"]));
    }

    #[test]
    fn claude_stdio_command_says_where_claude_compacts() {
        // Setup
        let spec = |compaction| {
            let mut spec = sample_spec(HarnessKind::Claude);
            spec.environment.compaction = compaction;
            spec
        };
        let cases = [(Compaction::At(250_000), "250000"), (Compaction::AtModelWindow, "1000000")];

        for (compaction, expected) in cases {
            // Execute
            let claude = claude_stdio_command(&spec(compaction), &LaunchEnvironment::default());

            // Assert
            assert!(claude.windows(2).any(|w| w == ["--autocompact", expected]), "{claude:?}");
        }
    }

    #[test]
    fn claude_codec_reports_the_sessions_model_and_each_models_window_but_not_a_subagents_usage() {
        // Setup
        let codec = ClaudeStdioCodec;
        let init = r#"{"type":"system","subtype":"init","session_id":"c-1","model":"claude-sonnet-5-6"}"#;
        let subagent = r#"{"type":"assistant","parent_tool_use_id":"toolu_1","message":{"content":[],"usage":{"input_tokens":900000,"output_tokens":5}}}"#;
        let result = r#"{"type":"result","subtype":"success","session_id":"c-1","result":"Done","modelUsage":{"claude-haiku-5-5":{"inputTokens":2,"contextWindow":200000},"claude-sonnet-5-6":{"inputTokens":4,"contextWindow":1000000}}}"#;

        let notice = r#"{"type":"system","subtype":"compact_boundary","session_id":"c-1","model":"claude-sonnet-5-6"}"#;

        // Execute
        let init_events = codec.decode_line(init);
        let notice_events = codec.decode_line(notice);
        let subagent_events = codec.decode_line(subagent);
        let result_events = codec.decode_line(result);

        // Assert
        assert_eq!(init_events[1], WorkerEvent::ModelStarted { model: "claude-sonnet-5-6".to_owned() });
        assert!(notice_events.is_empty(), "only an init frame starts a session: {notice_events:?}");
        assert!(subagent_events.is_empty(), "{subagent_events:?}");
        assert_eq!(
            result_events[..2],
            [
                WorkerEvent::ContextWindow { model: "claude-haiku-5-5".to_owned(), tokens: 200_000 },
                WorkerEvent::ContextWindow { model: "claude-sonnet-5-6".to_owned(), tokens: 1_000_000 },
            ]
        );
        assert!(matches!(result_events[2], WorkerEvent::TurnCompleted { .. }), "{result_events:?}");
    }

    #[test]
    fn a_rate_limit_event_gives_its_limits_and_warns_only_when_the_status_is_not_allowed() {
        // Setup
        let frame = |status: &str| {
            format!(
                r#"{{"type":"rate_limit_event","rate_limit_info":{{"status":"{status}","resetsAt":90,"rateLimitType":"five_hour","unifiedWindows":{{"five_hour":{{"utilization":0.31,"resetsAt":90}}}}}}}}"#
            )
        };

        // Execute
        let [allowed, rejected] = ["allowed", "rejected"].map(|status| ClaudeStdioCodec.decode_line(&frame(status)));

        // Assert
        let limit =
            AllowanceLimit { window: LimitWindow::FiveHour, group: None, used_percent: 31, resets_at: Some(90) };
        let read = WorkerEvent::AllowanceRead { limits: vec![limit] };
        let warned = WorkerEvent::RateLimited { resets_at: Some(90), detail: "rejected (five_hour)".to_owned() };
        assert_eq!(allowed, std::slice::from_ref(&read));
        assert_eq!(rejected, [read, warned]);
    }

    #[test]
    fn pi_codec_reports_the_sessions_model_and_window_from_its_state() {
        // Setup
        let state = r#"{"id":"init","type":"response","command":"get_state","success":true,"data":{"sessionId":"pi-78","model":{"id":"gpt-6-sol","provider":"openai-codex","contextWindow":272000}}}"#;

        // Execute
        let events = PiStdioCodec.decode_line(state);

        // Assert
        assert_eq!(
            events,
            [
                WorkerEvent::SessionStarted { session_id: "pi-78".to_owned() },
                WorkerEvent::ModelStarted { model: "gpt-6-sol".to_owned() },
                WorkerEvent::ContextWindow { model: "gpt-6-sol".to_owned(), tokens: 272_000 },
            ]
        );
    }

    #[test]
    fn claude_codec_encodes_turns_and_decodes_captured_frames() {
        // Setup
        let codec = ClaudeStdioCodec;
        let init = r#"{"type":"system","subtype":"init","session_id":"c-123"}"#;
        let assistant = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Working"},{"type":"tool_use","name":"Bash"}],"usage":{"input_tokens":100,"cache_creation_input_tokens":50,"cache_read_input_tokens":400,"output_tokens":20}}}"#;
        let rate_ok = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}"#;
        let rate_hit = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1797650000,"rateLimitType":"five_hour"}}"#;
        let result = r#"{"type":"result","subtype":"success","is_error":false,"session_id":"c-123","result":"Done","total_cost_usd":0.0125,"usage":{"input_tokens":100,"cache_creation_input_tokens":50,"cache_read_input_tokens":400,"output_tokens":20}}"#;

        // Execute
        let encoded = codec.encode_turn("hello");
        let init_events = codec.decode_line(init);
        let assistant_events = codec.decode_line(assistant);
        let rate_ok_events = codec.decode_line(rate_ok);
        let rate_hit_events = codec.decode_line(rate_hit);
        let result_events = codec.decode_line(result);

        // Assert
        assert_eq!(encoded, r#"{"message":{"content":"hello","role":"user"},"type":"user"}"#);
        assert_eq!(init_events, vec![WorkerEvent::SessionStarted { session_id: "c-123".to_owned() }]);
        assert_eq!(
            assistant_events,
            vec![
                WorkerEvent::TextDelta { text: "Working".to_owned() },
                WorkerEvent::ToolCall { name: "Bash".to_owned() },
                WorkerEvent::Usage {
                    usage: TurnUsage {
                        input_tokens: 100,
                        cache_creation_tokens: 50,
                        cache_read_tokens: 400,
                        output_tokens: 20,
                        thinking_tokens: 0,
                    },
                },
            ]
        );
        assert!(rate_ok_events.is_empty());
        assert_eq!(
            rate_hit_events,
            vec![WorkerEvent::RateLimited {
                resets_at: Some(1_797_650_000),
                detail: "rejected (five_hour)".to_owned()
            }]
        );
        assert_eq!(
            result_events,
            vec![WorkerEvent::TurnCompleted {
                session_id: Some("c-123".to_owned()),
                final_text: "Done".to_owned(),
                usage: TurnUsage {
                    input_tokens: 100,
                    cache_creation_tokens: 50,
                    cache_read_tokens: 400,
                    output_tokens: 20,
                    thinking_tokens: 0,
                },
                cost_microusd: 12_500,
                outcome: TurnOutcome::Success,
                error_text: None,
            }]
        );
    }

    #[test]
    fn antigravity_codec_uses_event_field_and_decodes_init_step_and_result() {
        // Setup
        let codec = AntigravityStdioCodec;
        let init = r#"{"event":"init","conversation_id":"agy-9","init":{"model":"gemini"}}"#;
        let step = r#"{"event":"step_update","step_update":{"step_type":"user_input","state":"ACTIVE","text_delta":"Hi","usage":{"input_tokens":50,"output_tokens":10,"thinking_tokens":5,"cache_read_tokens":200}}}"#;
        let result = r#"{"event":"result","result":{"conversation_id":"agy-9","status":"SUCCESS","response":"All good","usage":{"input_tokens":50,"output_tokens":10,"thinking_tokens":5,"cache_read_tokens":200}}}"#;
        let quota_err =
            r#"{"event":"result","result":{"conversation_id":"agy-9","status":"ERROR","error":"429 quota exceeded"}}"#;

        // Execute
        let encoded = codec.encode_turn("ping");
        let init_ev = codec.decode_line(init);
        let step_ev = codec.decode_line(step);
        let result_ev = codec.decode_line(result);
        let quota_ev = codec.decode_line(quota_err);

        // Assert
        assert_eq!(encoded, r#"{"event":"user","message":{"content":"ping","role":"user"}}"#);
        assert_eq!(init_ev, vec![WorkerEvent::SessionStarted { session_id: "agy-9".to_owned() }]);
        assert_eq!(
            step_ev,
            vec![
                WorkerEvent::TurnStarted,
                WorkerEvent::TextDelta { text: "Hi".to_owned() },
                WorkerEvent::Usage {
                    usage: TurnUsage {
                        input_tokens: 50,
                        cache_creation_tokens: 0,
                        cache_read_tokens: 200,
                        output_tokens: 10,
                        thinking_tokens: 5,
                    },
                },
            ]
        );
        assert_eq!(
            result_ev,
            vec![WorkerEvent::TurnCompleted {
                session_id: Some("agy-9".to_owned()),
                final_text: "All good".to_owned(),
                usage: TurnUsage {
                    input_tokens: 50,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 200,
                    output_tokens: 10,
                    thinking_tokens: 5,
                },
                cost_microusd: 0,
                outcome: TurnOutcome::Success,
                error_text: None,
            }]
        );
        assert!(matches!(quota_ev.as_slice(), [WorkerEvent::TurnCompleted { outcome: TurnOutcome::RateLimited, .. }]));
    }

    #[test]
    fn pi_codec_supports_handshake_abort_deltas_and_agent_end() {
        // Setup
        let codec = PiStdioCodec;
        let state =
            r#"{"id":"init","type":"response","command":"get_state","success":true,"data":{"sessionId":"pi-77"}}"#;
        let delta = r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"hel"}}"#;
        let end = r#"{"type":"agent_end","messages":[{"role":"assistant","content":[{"type":"text","text":"hello"}],"usage":{"input":30,"cacheRead":90,"cacheWrite":10,"output":5}}]}"#;

        // Execute
        let handshake = codec.initial_handshake();
        let abort = codec.encode_abort();
        let prompt = codec.encode_turn("wake");
        let state_ev = codec.decode_line(state);
        let delta_ev = codec.decode_line(delta);
        let end_ev = codec.decode_line(end);

        // Assert
        assert_eq!(handshake.as_deref(), Some(r#"{"id":"init","type":"get_state"}"#));
        assert_eq!(abort.as_deref(), Some(r#"{"id":"abort","type":"abort"}"#));
        assert_eq!(prompt, r#"{"id":"turn","message":"wake","type":"prompt"}"#);
        assert_eq!(state_ev, vec![WorkerEvent::SessionStarted { session_id: "pi-77".to_owned() }]);
        assert_eq!(delta_ev, vec![WorkerEvent::TextDelta { text: "hel".to_owned() }]);
        assert_eq!(
            end_ev,
            vec![WorkerEvent::TurnCompleted {
                session_id: None,
                final_text: "hello".to_owned(),
                usage: TurnUsage {
                    input_tokens: 30,
                    cache_creation_tokens: 10,
                    cache_read_tokens: 90,
                    output_tokens: 5,
                    thinking_tokens: 0,
                },
                cost_microusd: 0,
                outcome: TurnOutcome::Success,
                error_text: None,
            }]
        );
    }

    #[test]
    fn codec_factory_and_microusd_conversion_handle_every_harness_and_edge_case() {
        // Setup / Execute / Assert
        assert_eq!(codec_for(HarnessKind::Claude).harness(), HarnessKind::Claude);
        assert_eq!(codec_for(HarnessKind::Antigravity).harness(), HarnessKind::Antigravity);
        assert_eq!(codec_for(HarnessKind::Pi).harness(), HarnessKind::Pi);
        assert_eq!(usd_to_microusd(0.0), 0);
        assert_eq!(usd_to_microusd(-2.0), 0);
        assert_eq!(usd_to_microusd(f64::NAN), 0);
        assert_eq!(usd_to_microusd(1.234_567), 1_234_567);
    }

    #[test]
    fn build_stdio_command_prepares_environments_for_all_harnesses_and_decodes_error_and_tool_frames() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-stdio-build-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let machine = egregore_harness_env::environment::Machine::new(&dir.join("home"), &dir.join("state"));
        let identity = egregore_harness_env::identity::AgentIdentityConfig::operator(Vec::<String>::new());
        let mut agy_spec = sample_spec(HarnessKind::Antigravity);
        agy_spec.system_prompt = Some("   ".to_owned());
        let mut claude_blank_mode = sample_spec(HarnessKind::Claude);
        claude_blank_mode.mode = Some("   ".to_owned());

        // Execute
        let claude_cmd = super::build_stdio_command(&claude_blank_mode, &identity, &machine).expect("claude cmd");
        let agy_cmd = super::harness_stdio_command(&agy_spec, &machine).expect("agy cmd");
        let pi_cmd = super::harness_stdio_command(&sample_spec(HarnessKind::Pi), &machine).expect("pi cmd");
        let claude_rate_err = ClaudeStdioCodec.decode_line(
            r#"{"type":"result","subtype":"error_rate_limit","is_error":true,"result":"usage limit hit"}"#,
        );
        let agy_done_step = AntigravityStdioCodec.decode_line(
            r#"{"event":"step_update","step_update":{"step_type":"user_input","state":"DONE","tool_name":"Read"}}"#,
        );
        let pi_start = PiStdioCodec.decode_line(r#"{"type":"turn_start"}"#);
        let pi_tool = PiStdioCodec.decode_line(
            r#"{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","toolName":"bash"}}"#,
        );
        let pi_user_end = PiStdioCodec.decode_line(r#"{"type":"message_end","message":{"role":"user","content":[]}}"#);
        let pi_asst_end = PiStdioCodec.decode_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"toolCall","name":"read"}],"usage":{"input":10,"output":2}}}"#,
        );

        // Assert
        assert!(claude_cmd.iter().any(|w| w == "claude"));
        assert!(claude_cmd.windows(2).any(|w| w == ["--permission-mode", "auto"]));
        assert!(agy_cmd.iter().any(|w| w == "agy"));
        assert!(!agy_cmd.iter().any(|w| w == "--add-dir"), "blank system prompt must not add extra context dir");
        assert!(pi_cmd.iter().any(|w| w == "pi"));
        assert!(matches!(
            claude_rate_err.as_slice(),
            [WorkerEvent::TurnCompleted { outcome: TurnOutcome::RateLimited, .. }]
        ));
        assert_eq!(agy_done_step, vec![WorkerEvent::ToolCall { name: "Read".to_owned() }]);
        assert_eq!(pi_start, vec![WorkerEvent::TurnStarted]);
        assert_eq!(pi_tool, vec![WorkerEvent::ToolCall { name: "bash".to_owned() }]);
        assert!(pi_user_end.is_empty());
        assert_eq!(pi_asst_end.len(), 2);
        assert!(super::looks_rate_limited("hit 429"));
        assert!(super::looks_rate_limited("rate limit exceeded"));
        assert!(super::looks_rate_limited("quota exhausted"));
        assert!(super::looks_rate_limited("usage limit"));
        assert!(!super::looks_rate_limited("all good"));

        drop(std::fs::remove_dir_all(&dir));
    }
}
