//! Client for the desktop window's CLI, `egregore-ui` or `herdr-app`, which names the tabs that agent terminals show
//! up in.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Command, Output};

use serde::Deserialize;

use egregore_contracts::TabNaming;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::window::is_window_program;

/// Runs the CLI against the window that is open now. It never opens a window itself.
#[derive(Debug, Clone)]
pub(super) struct HerdrApp {
    bin: PathBuf,
}

impl HerdrApp {
    pub(super) fn new(bin: impl Into<PathBuf>) -> Self {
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
            .map_err(|err| Error::Config(format!("invalid `{} ls` output: {err}", self.bin.display())))?;
        Ok(Some(listing.spaces.into_iter().flat_map(|space| space.tabs).collect()))
    }

    /// Focuses the pane showing terminal `address`.
    pub(super) fn focus_terminal(&self, address: &str) -> Result<()> {
        let args = serde_json::json!({ "terminal": address });
        self.run(&["do", "pane.focus", &args.to_string()]).map(drop).map_err(Error::Config)
    }

    /// Makes the pane showing terminal `address` the focused one of its tab. egregore's window keeps the tab it
    /// shows, and `herdr-app` also shows the pane's tab.
    pub(super) fn focus_in_tab(&self, address: &str) -> Result<()> {
        if !is_window_program(&self.bin) {
            return self.focus_terminal(address);
        }
        let args = serde_json::json!({ "terminal": address, "select": false });
        self.run(&["do", "pane.focus", &args.to_string()]).map(drop).map_err(Error::Config)
    }

    /// Gives terminal `address`, which runs without a pane, a pane `place` ("right" or "down") of the one showing
    /// terminal `anchor`, which [`Self::focus_in_tab`] focused.
    pub(super) fn keep_beside(&self, address: &str, anchor: &str, place: &str) -> Result<()> {
        let mut args = serde_json::json!({ "terminal": address, "place": place });
        if is_window_program(&self.bin) {
            args["beside"] = anchor.into();
        }
        self.run(&["do", "terminal.keep", &args.to_string()]).map(drop).map_err(Error::Config)
    }

    fn run(&self, args: &[&str]) -> std::result::Result<Vec<u8>, String> {
        let output = Command::new(&self.bin).args(args).output().map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                format!("{} is not installed", self.bin.display())
            } else {
                format!("{} did not start: {err}", self.bin.display())
            }
        })?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        Err(failure_reason(&output))
    }
}

/// Tab of a space as the window's `ls` lists it.
#[derive(Debug, Deserialize)]
pub(super) struct AppTab {
    pub(super) id: String,
    pub(super) name: String,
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

#[derive(Debug, Deserialize)]
struct AppError {
    error: String,
}

/// Returns the app's own `{"error": ...}` text, else what the CLI wrote to stderr, such as a missing window.
fn failure_reason(output: &Output) -> String {
    if let Ok(AppError { error }) = serde_json::from_slice(&output.stdout) {
        return error;
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    match stderr.trim() {
        "" => format!("the window's command exited with {}", output.status),
        text => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::process::{ExitStatus, Output};

    use egregore_contracts::TabNaming;
    use egregore_test_support::write_executable;

    use super::{AppListing, AppTab, HerdrApp, failure_reason};

    fn tab(name: &str) -> AppTab {
        AppTab { id: "tb1".to_owned(), name: name.to_owned() }
    }

    #[test]
    fn a_tab_named_only_by_its_position_counts_as_unnamed() {
        // Execute / Assert
        assert!(tab("12").has_positional_name());
        assert!(!tab("fix login").has_positional_name());
        assert!(!tab("hndvrycm").has_positional_name());
        assert!(!tab("").has_positional_name());
    }

    /// Returns a window whose CLI is the shell script `body`.
    fn window(name: &str, body: &str) -> std::io::Result<HerdrApp> {
        let bin = std::env::temp_dir().join(format!("egregore-app-{name}-{}", std::process::id()));
        write_executable(&bin, &format!("#!/bin/sh\n{body}\n"))?;
        Ok(HerdrApp::new(bin))
    }

    #[test]
    fn an_open_window_lists_the_tabs_of_every_space() {
        // Setup
        let listing = r#"{"spaces":[{"tabs":[{"id":"a","name":"1"}]},{"tabs":[{"id":"b","name":"2"}]}]}"#;
        let open = window("open", &format!("[ \"$*\" = ls ] && echo '{listing}'")).expect("fake window");
        let closed = window("closed", "exit 2").expect("fake window");

        // Execute
        let tabs = open.tabs().expect("a listing").expect("an open window");
        let none = closed.tabs().expect("a closed window is no error");

        // Assert
        assert_eq!(tabs.iter().map(|tab| tab.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert!(none.is_none());
    }

    #[test]
    fn a_window_that_is_not_installed_is_told_from_one_that_does_not_start() {
        // Setup
        let missing = HerdrApp::new("/nonexistent/egregore-ui");
        let directory = HerdrApp::new("/");

        // Execute
        let reasons = [missing, directory].map(|app| match app.rename_tab("tb1", "fxbg") {
            TabNaming::Pending { reason } => reason,
            named => format!("{named:?}"),
        });

        // Assert
        assert_eq!(reasons[0], "/nonexistent/egregore-ui is not installed");
        assert!(reasons[1].starts_with("/ did not start: "), "{}", reasons[1]);
    }

    fn failed(code: i32, stdout: &str, stderr: &str) -> Output {
        Output { status: ExitStatus::from_raw(code << 8), stdout: stdout.into(), stderr: stderr.into() }
    }

    #[test]
    fn a_failure_reads_the_app_error_then_stderr_then_the_exit_status() {
        // Setup
        let refused = failed(1, "{\n  \"error\": \"no tab \\\"tb1\\\"\"\n}\n", "");
        let closed = failed(2, "", "egregore-ui: no egregore window at /h/egregore-ui.sock\n");
        let silent = failed(3, "", "");

        // Execute / Assert
        assert_eq!(failure_reason(&refused), "no tab \"tb1\"");
        assert_eq!(failure_reason(&closed), "egregore-ui: no egregore window at /h/egregore-ui.sock");
        assert_eq!(failure_reason(&silent), "the window's command exited with exit status: 3");
    }

    #[test]
    fn parses_live_herdr_app_ls_json_schema() {
        // Setup
        let ls_json = r#"{"spaces":[{"id":"sp9a","name":"~","folder":"/tmp","machine":null,"active":false,"tabs":[{"id":"tbc4","name":"1","active":false,"settled":false,"terminals":[{"terminal":"t6x","pane":"p73","status":null,"app":null,"name":null,"sub_agents":[]}]},{"id":"tb-egregore-hndvrycm-1","name":"hndvrycm","active":true,"settled":false,"terminals":[]}]}]}"#;

        // Execute
        let listing: AppListing = serde_json::from_str(ls_json).expect("window ls schema");

        // Assert
        let tabs: Vec<(&str, &str)> =
            listing.spaces[0].tabs.iter().map(|tab| (tab.id.as_str(), tab.name.as_str())).collect();
        assert_eq!(tabs, [("tbc4", "1"), ("tb-egregore-hndvrycm-1", "hndvrycm")]);
    }
}
