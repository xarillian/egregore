//! Herdr (`hc`) terminal launcher adapter implementing [`HarnessLauncher`].

use std::collections::BTreeMap;
use std::env;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{AgentLaunchSpec, HarnessLauncher, LaunchOutcome, TerminalInfo};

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

    fn resolve_herdr_space(&self) -> Option<String> {
        let mut terminal = env::var("HC_TERMINAL_ID").ok().filter(|s| !s.is_empty());
        let mut depth = 0usize;
        while let Some(id) = terminal.take() {
            if depth >= 16 {
                break;
            }
            let Ok(output) = Command::new(&self.hc_bin).args(["get", &id]).output() else {
                break;
            };
            if !output.status.success() {
                break;
            }
            let Ok(info) = serde_json::from_slice::<HcTerminalDetail>(&output.stdout) else {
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
            .map(|t| TerminalInfo {
                address: t.address,
                cwd: PathBuf::from(t.cwd),
                status_state: t.status.state,
                labels: t.labels,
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
            &format!("egregore.issue={}", spec.issue_id),
        ]);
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
            let status_out = Command::new(&self.hc_bin).args(["get", &spec.name]).output()?;
            if status_out.status.success()
                && let Ok(detail) = serde_json::from_slice::<HcTerminalDetail>(&status_out.stdout)
            {
                let msg = detail.status.msg.as_deref().unwrap_or("");
                if detail.status.state == "working" {
                    return Ok(LaunchOutcome::Launched { terminal_address: spec.name.clone() });
                }
                if detail.status.state == "error" && looks_rate_limited(msg) {
                    return Ok(LaunchOutcome::RateLimited { reason: msg.to_owned() });
                }
            }
            thread::sleep(self.poll_interval);
        }

        Ok(LaunchOutcome::RateLimited {
            reason: format!("terminal {} did not enter `working` within {:?}", spec.name, self.start_timeout),
        })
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
    cwd: String,
    #[serde(default)]
    status: HcStatus,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct HcTerminalDetail {
    parent: Option<String>,
    #[serde(default)]
    status: HcStatus,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

#[derive(Debug, Default, Deserialize)]
struct HcStatus {
    #[serde(default)]
    state: String,
    msg: Option<String>,
}
