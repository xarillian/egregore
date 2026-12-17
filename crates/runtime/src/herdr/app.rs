//! Client for the Herdr app's `herdr-app` CLI, which names the tabs that agent terminals show up in.

use std::io::ErrorKind;
use std::process::{Command, Output};

use serde::Deserialize;

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::TabNaming;

/// Runs `herdr-app` against the window that is open now. It never opens a window itself.
#[derive(Debug, Clone)]
pub(super) struct HerdrApp {
    bin: String,
}

impl HerdrApp {
    pub(super) fn new(bin: impl Into<String>) -> Self {
        Self { bin: bin.into() }
    }

    /// Names tab `id`, or says why the app did not.
    pub(super) fn rename_tab(&self, id: &str, name: &str) -> TabNaming {
        match self.run(&["do", "tab.rename", "--id", id, "--name", name]) {
            Ok(_) => TabNaming::Named,
            Err(reason) => TabNaming::Pending { reason },
        }
    }

    /// Returns the tabs of every space in the open window, or `None` when the app does not answer.
    pub(super) fn tabs(&self) -> Result<Option<Vec<AppTab>>> {
        let Ok(stdout) = self.run(&["ls"]) else {
            return Ok(None);
        };
        let listing: AppListing = serde_json::from_slice(&stdout)
            .map_err(|err| Error::Config(format!("invalid `{} ls` output: {err}", self.bin)))?;
        Ok(Some(listing.spaces.into_iter().flat_map(|space| space.tabs).collect()))
    }

    /// Returns the pane showing terminal `address` in the open window, or `None` when no pane shows it.
    pub(super) fn pane_of_terminal(&self, address: &str) -> Result<Option<String>> {
        let tabs =
            self.tabs()?.ok_or_else(|| Error::Config(format!("the Herdr window did not answer `{} ls`", self.bin)))?;
        Ok(tabs
            .into_iter()
            .flat_map(|tab| tab.terminals)
            .find(|terminal| terminal.terminal == address)
            .map(|terminal| terminal.pane))
    }

    /// Opens mod `name` with `props` in a new pane `direction` ("right" or "down") of `pane`, and returns the new pane.
    pub(super) fn split_pane(
        &self,
        pane: &str,
        direction: &str,
        name: &str,
        props: &serde_json::Value,
    ) -> Result<String> {
        let args = serde_json::json!({ "pane": pane, "direction": direction, "mod": name, "props": props });
        let stdout = self.run(&["do", "pane.split", &args.to_string()]).map_err(Error::Config)?;
        let made: SplitPane = serde_json::from_slice(&stdout)
            .map_err(|err| Error::Config(format!("invalid `{} do pane.split` output: {err}", self.bin)))?;
        Ok(made.pane)
    }

    /// Opens mod `name` with `props` as the only pane of a new tab called `tab`, and shows the tab.
    pub(super) fn open_mod_tab(&self, tab: &str, name: &str, props: &serde_json::Value) -> Result<()> {
        let args = serde_json::json!({ "name": tab, "mod": name, "props": props });
        self.run(&["do", "tab.new", &args.to_string()]).map(drop).map_err(Error::Config)
    }

    /// Names `pane`, or says why the app did not, such as that no pane has that id.
    pub(super) fn rename_pane(&self, pane: &str, name: &str) -> std::result::Result<(), String> {
        let args = serde_json::json!({ "pane": pane, "name": name });
        self.run(&["do", "pane.rename", &args.to_string()]).map(drop)
    }

    /// Focuses the pane showing terminal `address`.
    pub(super) fn focus_terminal(&self, address: &str) -> Result<()> {
        let args = serde_json::json!({ "terminal": address });
        self.run(&["do", "pane.focus", &args.to_string()]).map(drop).map_err(Error::Config)
    }

    /// Gives terminal `address`, which runs without a pane, a pane `place` ("right" or "down") of the focused pane.
    pub(super) fn keep_terminal(&self, address: &str, place: &str) -> Result<()> {
        let args = serde_json::json!({ "terminal": address, "place": place });
        self.run(&["do", "terminal.keep", &args.to_string()]).map(drop).map_err(Error::Config)
    }

    /// Trades the places of `pane` and `target`.
    pub(super) fn swap_panes(&self, pane: &str, target: &str) -> Result<()> {
        let args = serde_json::json!({ "pane": pane, "target": target });
        self.run(&["do", "pane.swap", &args.to_string()]).map(drop).map_err(Error::Config)
    }

    fn run(&self, args: &[&str]) -> std::result::Result<Vec<u8>, String> {
        let output = Command::new(&self.bin).args(args).output().map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                format!("{} is not installed", self.bin)
            } else {
                format!("{} did not start: {err}", self.bin)
            }
        })?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        Err(failure_reason(&output))
    }
}

/// Tab of a Herdr space as `herdr-app ls` lists it.
#[derive(Debug, Deserialize)]
pub(super) struct AppTab {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(default)]
    terminals: Vec<AppTerminal>,
}

impl AppTab {
    /// Checks whether the tab still carries Herdr's fallback name, its position in the space, rather than a name
    /// someone gave it.
    pub(super) fn has_positional_name(&self) -> bool {
        !self.name.is_empty() && self.name.bytes().all(|byte| byte.is_ascii_digit())
    }
}

#[derive(Debug, Deserialize)]
struct AppListing {
    #[serde(default)]
    spaces: Vec<AppSpace>,
}

#[derive(Debug, Deserialize)]
struct AppSpace {
    #[serde(default)]
    tabs: Vec<AppTab>,
}

/// Terminal pane of a tab as `herdr-app ls` lists it.
#[derive(Debug, Deserialize)]
struct AppTerminal {
    terminal: String,
    pane: String,
}

#[derive(Debug, Deserialize)]
struct SplitPane {
    pane: String,
}

#[derive(Debug, Deserialize)]
struct AppError {
    error: String,
}

/// Returns the app's own `{"error": ...}` text, else what `herdr-app` wrote to stderr, such as a missing window.
fn failure_reason(output: &Output) -> String {
    if let Ok(AppError { error }) = serde_json::from_slice(&output.stdout) {
        return error;
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    match stderr.trim() {
        "" => format!("herdr-app exited with {}", output.status),
        text => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::process::{ExitStatus, Output};

    use super::{AppListing, AppTab, failure_reason};

    fn tab(name: &str) -> AppTab {
        AppTab { id: "tb1".to_owned(), name: name.to_owned(), terminals: Vec::new() }
    }

    #[test]
    fn a_tab_named_only_by_its_position_counts_as_unnamed() {
        assert!(tab("12").has_positional_name());
        assert!(!tab("fix login").has_positional_name());
        assert!(!tab("hndvrycm").has_positional_name());
        assert!(!tab("").has_positional_name());
    }

    fn failed(code: i32, stdout: &str, stderr: &str) -> Output {
        Output { status: ExitStatus::from_raw(code << 8), stdout: stdout.into(), stderr: stderr.into() }
    }

    #[test]
    fn a_failure_reads_the_app_error_then_stderr_then_the_exit_status() {
        let refused = failed(1, "{\n  \"error\": \"no tab \\\"tb1\\\"\"\n}\n", "");
        let closed = failed(2, "", "herdr-app: no Herdr window at /h/herdr-app.sock\n");
        let silent = failed(3, "", "");

        assert_eq!(failure_reason(&refused), "no tab \"tb1\"");
        assert_eq!(failure_reason(&closed), "herdr-app: no Herdr window at /h/herdr-app.sock");
        assert_eq!(failure_reason(&silent), "herdr-app exited with exit status: 3");
    }

    #[test]
    fn parses_live_herdr_app_ls_json_schema() {
        let ls_json = r#"{"spaces":[{"id":"sp9a","name":"~","folder":"/tmp","machine":null,"active":false,"tabs":[{"id":"tbc4","name":"1","active":false,"settled":false,"terminals":[{"terminal":"t6x","pane":"p73","status":null,"app":null,"name":null,"sub_agents":[]}]},{"id":"tb-egregore-hndvrycm-1","name":"hndvrycm","active":true,"settled":false,"terminals":[]}]}]}"#;

        let listing: AppListing = serde_json::from_str(ls_json).expect("herdr-app ls schema");

        let tabs: Vec<(&str, &str)> =
            listing.spaces[0].tabs.iter().map(|tab| (tab.id.as_str(), tab.name.as_str())).collect();
        assert_eq!(tabs, [("tbc4", "1"), ("tb-egregore-hndvrycm-1", "hndvrycm")]);
    }
}
