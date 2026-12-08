//! Herdr (`hc`) terminal launcher adapter implementing [`HarnessLauncher`].

use std::collections::BTreeMap;
use std::env;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{AgentLaunchSpec, HarnessLauncher, LaunchOutcome, TerminalActivity, TerminalInfo};

const DEFAULT_START_TIMEOUT: Duration = Duration::from_secs(120);
const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Orchestrates agent terminals via the `hc` CLI.
#[derive(Debug, Clone)]
pub struct HerdrAdapter {
    hc_bin: String,
    start_timeout: Duration,
    poll_interval: Duration,
}

impl Default for HerdrAdapter {
    fn default() -> Self {
        Self { hc_bin: "hc".to_owned(), start_timeout: DEFAULT_START_TIMEOUT, poll_interval: POLL_INTERVAL }
    }
}

impl HerdrAdapter {
    /// Creates an adapter invoking a custom `hc` executable and polling timings (for integration tests).
    #[must_use]
    pub fn with_bin(hc_bin: impl Into<String>, start_timeout: Duration, poll_interval: Duration) -> Self {
        Self { hc_bin: hc_bin.into(), start_timeout, poll_interval }
    }

    fn get_terminal_detail(&self, id: &str) -> Option<HcTerminalDetail> {
        let output = Command::new(&self.hc_bin).args(["get", "--json", id]).output().ok()?;
        if !output.status.success() {
            return None;
        }
        serde_json::from_slice::<HcTerminalDetail>(&output.stdout).ok()
    }

    fn resolve_herdr_space(&self) -> Option<String> {
        let mut terminal = env::var("HC_TERMINAL_ID").ok().filter(|s| !s.is_empty());
        let mut depth = 0usize;
        while let Some(id) = terminal.take() {
            if depth >= 16 {
                break;
            }
            let Some(info) = self.get_terminal_detail(&id) else {
                break;
            };
            if let Some(space) = info.labels.get("herdr.space").filter(|s| !s.is_empty()) {
                return Some(space.clone());
            }
            terminal = info.parent.filter(|s| !s.is_empty());
            depth += 1;
        }
        None
    }

    fn build_agent_command(spec: &AgentLaunchSpec) -> Result<Vec<String>> {
        match spec.harness.as_str() {
            "claude" => {
                let mut cmd = vec!["claude".to_owned(), "--permission-mode".to_owned(), "auto".to_owned()];
                if !spec.model.trim().is_empty() {
                    cmd.extend(["--model".to_owned(), spec.model.clone()]);
                }
                cmd.push(spec.prompt.clone());
                Ok(cmd)
            }
            "antigravity" => {
                let settings = serde_json::json!({
                    "trustedWorkspaces": [spec.worktree.display().to_string()],
                })
                .to_string();
                let mut cmd = vec!["agy".to_owned(), "--mode".to_owned(), "auto".to_owned()];
                if !spec.model.trim().is_empty() {
                    cmd.extend(["--model".to_owned(), spec.model.clone()]);
                }
                if !spec.effort.trim().is_empty() {
                    cmd.extend(["--effort".to_owned(), spec.effort.clone()]);
                }
                cmd.extend(["--settings".to_owned(), settings, "--prompt-interactive".to_owned(), spec.prompt.clone()]);
                Ok(cmd)
            }
            "pi" => Ok(vec!["pi".to_owned(), spec.prompt.clone()]),
            other => Err(Error::Validation(format!("unsupported harness `{other}`"))),
        }
    }
}

impl HarnessLauncher for HerdrAdapter {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        let output = Command::new(&self.hc_bin).args(["ls", "--json"]).output().map_err(Error::Io)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Config(format!("`hc ls --json` failed: {}", stderr.trim())));
        }
        let parsed: HcListResponse = serde_json::from_slice(&output.stdout)
            .map_err(|err| Error::Config(format!("invalid `hc ls --json` output: {err}")))?;
        Ok(parsed
            .terminals
            .into_iter()
            .map(|t| {
                let mut status_state = t.status.as_ref().map(|s| s.state().to_owned()).unwrap_or_default();
                let mut labels = t.labels;
                let mut activity = TerminalActivity::default();
                // `hc ls --json` omits labels and timings, which only `hc get --json` reports.
                if let Some(detail) = self.get_terminal_detail(&t.address) {
                    if labels.is_empty() {
                        labels = detail.labels;
                    }
                    if status_state.is_empty() {
                        status_state = detail.status.as_ref().map(|s| s.state().to_owned()).unwrap_or_default();
                    }
                    activity = TerminalActivity {
                        started_at_epoch_secs: detail.created_ms.map(|ms| ms / 1000),
                        status_since_epoch_secs: detail.status_ms.map(|ms| ms / 1000),
                        status_message: detail.status.as_ref().and_then(HcStatusField::msg).map(str::to_owned),
                        foreground: detail.foreground.as_ref().and_then(HcForeground::command),
                    };
                }
                TerminalInfo {
                    address: t.address,
                    name: t.name,
                    cwd: PathBuf::from(t.cwd),
                    status_state,
                    labels,
                    activity,
                }
            })
            .collect())
    }

    fn launch(&self, spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        let agent_cmd = Self::build_agent_command(spec)?;
        let mut cmd = Command::new(&self.hc_bin);
        cmd.args([
            "run",
            "--bg",
            "--no-parent",
            "--name",
            &spec.name,
            "--cwd",
            &spec.worktree.display().to_string(),
            "--label",
            &format!("egregore.repo={}", spec.repo),
            "--label",
            &format!("egregore.harness={}", spec.harness),
            "--label",
            &format!("egregore.title={}", spec.title),
        ]);
        for (key, value) in spec.work.labels() {
            cmd.args(["--label", &format!("{key}={value}")]);
        }
        if !spec.model.trim().is_empty() {
            cmd.args(["--label", &format!("egregore.model={}", spec.model)]);
        }
        if let Some(space) = self.resolve_herdr_space() {
            cmd.args(["--label", &format!("herdr.space={space}")]);
        }
        if let Some(target_dir) = &spec.cargo_target_dir {
            cmd.env("CARGO_TARGET_DIR", target_dir);
        }
        cmd.arg("--").args(&agent_cmd);

        let output = cmd.output()?;
        if !output.status.success() {
            let combined =
                format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            if looks_rate_limited(&combined) {
                return Ok(LaunchOutcome::RateLimited { reason: combined.trim().to_owned() });
            }
            return Err(Error::Config(format!("`hc run` failed for {}: {}", spec.name, combined.trim())));
        }

        let start = Instant::now();
        while start.elapsed() < self.start_timeout {
            if let Some(detail) = self.get_terminal_detail(&spec.name) {
                let state = detail.status.as_ref().map_or("", HcStatusField::state);
                let msg = detail.status.as_ref().and_then(HcStatusField::msg).unwrap_or("");
                if state == "working" {
                    return Ok(LaunchOutcome::Launched { terminal_address: detail.address });
                }
                if state == "error" && looks_rate_limited(msg) {
                    return Ok(LaunchOutcome::RateLimited { reason: msg.to_owned() });
                }
            }
            thread::sleep(self.poll_interval);
        }

        Ok(LaunchOutcome::RateLimited {
            reason: format!("terminal {} did not enter `working` within {:?}", spec.name, self.start_timeout),
        })
    }

    fn send(&self, address: &str, text: &str) -> Result<()> {
        let output = Command::new(&self.hc_bin).args(["send", address, text]).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Config(format!("`hc send {address}` failed: {}", stderr.trim())));
        }
        Ok(())
    }

    fn kill_and_remove(&self, address: &str) -> Result<()> {
        let _kill = Command::new(&self.hc_bin).args(["kill", address]).output()?;
        let rm_out = Command::new(&self.hc_bin).args(["rm", address]).output()?;
        if !rm_out.status.success() {
            let stderr = String::from_utf8_lossy(&rm_out.stderr);
            return Err(Error::Config(format!("`hc rm {address}` failed: {}", stderr.trim())));
        }
        Ok(())
    }
}

fn looks_rate_limited(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("rate limit") || lower.contains("429") || lower.contains("quota") || lower.contains("usage limit")
}

#[derive(Debug, Deserialize)]
struct HcListResponse {
    #[serde(default)]
    terminals: Vec<HcTerminalEntry>,
}

#[derive(Debug, Deserialize)]
struct HcTerminalEntry {
    address: String,
    #[serde(default)]
    name: Option<String>,
    cwd: String,
    #[serde(default)]
    status: Option<HcStatusField>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct HcTerminalDetail {
    address: String,
    parent: Option<String>,
    created_ms: Option<u64>,
    status_ms: Option<u64>,
    #[serde(default)]
    status: Option<HcStatusField>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    foreground: Option<HcForeground>,
}

/// Process in a terminal's foreground. `hc` sometimes reports its name without its `argv`.
#[derive(Debug, Deserialize)]
struct HcForeground {
    #[serde(default)]
    argv: Vec<String>,
    name: Option<String>,
}

impl HcForeground {
    fn command(&self) -> Option<String> {
        if self.argv.is_empty() { self.name.clone() } else { Some(self.argv.join(" ")) }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum HcStatusField {
    Object(HcStatus),
    State(String),
}

impl HcStatusField {
    fn state(&self) -> &str {
        match self {
            Self::Object(s) => &s.state,
            Self::State(s) => s,
        }
    }

    fn msg(&self) -> Option<&str> {
        match self {
            Self::Object(s) => s.msg.as_deref(),
            Self::State(_) => None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct HcStatus {
    #[serde(default)]
    state: String,
    msg: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{HcForeground, HcListResponse, HcStatusField, HcTerminalDetail};

    #[test]
    fn parses_live_hc_ls_and_get_json_schemas() {
        let ls_json = r#"{"hidden_finished":1,"terminals":[{"address":"t4m","agent":"bash","cwd":"/tmp/a","state":"live"},{"address":"t61","agent":"antigravity","cwd":"/tmp/b","state":"live","status":"working"}]}"#;
        let list: HcListResponse = serde_json::from_str(ls_json).expect("hc ls schema");
        assert_eq!(list.terminals.len(), 2);
        assert!(list.terminals[0].status.is_none());
        assert_eq!(list.terminals[1].status.as_ref().map(HcStatusField::state), Some("working"));

        let get_null_json = r#"{"address":"t4m","parent":null,"status":null,"labels":{"where":"~ / 1"}}"#;
        let shell_detail: HcTerminalDetail = serde_json::from_str(get_null_json).expect("hc get null status");
        assert!(shell_detail.status.is_none());
        assert_eq!(shell_detail.labels.get("where").map(String::as_str), Some("~ / 1"));

        let get_obj_json = r#"{"address":"t61","parent":"t1","status":{"app":"antigravity","state":"working"},"labels":{"egregore.repo":"xarillian/egregore"}}"#;
        let agent_detail: HcTerminalDetail = serde_json::from_str(get_obj_json).expect("hc get object status");
        assert_eq!(agent_detail.status.as_ref().map(HcStatusField::state), Some("working"));
        assert_eq!(agent_detail.parent.as_deref(), Some("t1"));
    }

    #[test]
    fn the_foreground_command_is_its_argv_or_else_its_name() {
        let with_argv = r#"{"address":"t62","parent":null,"foreground":{"argv":["cargo","test","--workspace"],"name":"cargo","pid":7,"cwd":"/w"}}"#;
        let name_only = r#"{"address":"t63","parent":null,"foreground":{"name":"2.1.339","pid":8}}"#;
        let absent = r#"{"address":"t64","parent":null}"#;

        let command = |json: &str| {
            let detail: HcTerminalDetail = serde_json::from_str(json).expect("hc get schema");
            detail.foreground.as_ref().and_then(HcForeground::command)
        };

        assert_eq!(command(with_argv).as_deref(), Some("cargo test --workspace"));
        assert_eq!(command(name_only).as_deref(), Some("2.1.339"));
        assert_eq!(command(absent), None);
    }
}
