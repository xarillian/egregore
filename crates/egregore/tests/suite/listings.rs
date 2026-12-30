//! Runs `egregore hook`, `egregore prompt`, and `egregore verify` as an operator or a harness does.

use crate::board_agent_socket::serve_agent_with_desks;
use crate::isolated;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use capnp::capability::Rc;
use egregore_contracts::factory_capnp::issue_desk;
use egregore_contracts::xdg::BOARD_SOCKET_ENV;
use egregore_divining_server::AgentDesks;

const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn egregore(dir: &Path, args: &[&str]) -> io::Result<Output> {
    isolated::egregore(Path::new(env!("CARGO_TARGET_TMPDIR"))).args(args).current_dir(dir).output()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn hook_list_names_every_hook_whoever_answers_it() {
    // Setup
    let hooks = [
        "start",
        "guard",
        "preflight",
        "commit-msg",
        "stop",
        "secrets",
        "filter",
        "herdr",
        "mending",
        "oneironautics context",
        "oneironautics ingest",
        "pi compaction",
        "pi heading",
        "claude-status-line",
        "commit-attribution",
        "pre-commit",
    ];

    // Execute
    let output = egregore(Path::new(REPO), &["hook", "list"]).expect("egregore runs");

    // Assert
    let text = stdout(&output);
    let listed: Vec<&str> = text.lines().filter(|line| !line.is_empty() && !line.starts_with(' ')).collect();
    assert!(output.status.success());
    assert_eq!(listed, hooks);
}

#[test]
fn the_herdr_hook_prints_instructions_only_in_a_herdr_terminal() {
    // Setup
    let home = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let hook = || {
        let mut command = isolated::egregore(home);
        command.args(["hook", "claude", "herdr"]).env_remove("HC_TERMINAL_ID");
        command
    };

    // Execute
    let outside = hook().output().expect("egregore runs");
    let inside = hook().env("HC_TERMINAL_ID", "t1").output().expect("egregore runs");

    // Assert
    assert!(outside.status.success() && inside.status.success());
    assert_eq!(stdout(&outside), "");
    assert!(stdout(&inside).contains("hc run --bg"), "{}", stdout(&inside));
}

#[test]
fn the_mending_hook_prints_the_reminder_the_pi_package_adds_to_a_failed_call() {
    // Setup
    let mut hook = isolated::egregore(Path::new(env!("CARGO_TARGET_TMPDIR")));
    hook.args(["hook", "pi", "mending"]).stdin(Stdio::null());

    // Execute
    let output = hook.output().expect("egregore runs");

    // Assert
    assert!(output.status.success());
    assert!(stdout(&output).starts_with("SYSTEM INTERRUPT: A tool call just failed."), "{}", stdout(&output));
}

#[test]
fn prompt_show_prints_the_template() {
    // Execute
    let output = egregore(Path::new(REPO), &["prompt", "show", "ci_repair_failed_run"]).expect("egregore runs");

    // Assert
    assert_eq!(stdout(&output), "Failed run: {{run_url}}.\n");
}

#[test]
fn verify_outside_a_project_fails_and_names_the_manifest() {
    // Setup
    let elsewhere = std::env::temp_dir();

    // Execute
    let output = egregore(&elsewhere, &["verify"]).expect("egregore runs");

    // Assert
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("egregore.toml"));
}

/// A git repository whose `verify_cmd` adds a line to a log outside it, and exits with `exit_code`.
struct CountedProject {
    home: PathBuf,
    root: PathBuf,
}

impl CountedProject {
    fn new(label: &str, exit_code: u8) -> io::Result<Self> {
        let home = std::env::temp_dir().join(format!("egregore-counted-{label}-{}", std::process::id()));
        let root = home.join("project");
        fs::create_dir_all(root.join(".agents"))?;
        let log = home.join("runs");
        let manifest =
            format!("verify_cmd = [\"sh\", \"-c\", \"echo ran >> '{}'; exit {exit_code}\"]\n", log.display());
        fs::write(root.join(".agents/egregore.toml"), manifest)?;
        let init = Command::new("git").args(["init", "--quiet"]).current_dir(&root).status()?;
        assert!(init.success());
        Ok(Self { home, root })
    }

    fn verify(&self) -> io::Result<Output> {
        isolated::egregore(&self.home).arg("verify").current_dir(&self.root).output()
    }

    /// Runs the `stop` hook as Claude Code does when a session in this project finishes.
    fn finish_session(&self) -> io::Result<Output> {
        self.run_stop_hook(isolated::egregore(&self.home), Ending::First)
    }

    /// Runs the `stop` hook for a session that the hook has already sent back once.
    fn finish_sent_back_session(&self) -> io::Result<Output> {
        self.run_stop_hook(isolated::egregore(&self.home), Ending::SentBack)
    }

    /// Runs the `stop` hook as for a servitor whose daemon answers on a board socket, saying it was asked to stop from
    /// the `asked_from`th time the hook asks.
    fn finish_servitor_session(&self, asked_from: usize) -> io::Result<Output> {
        let socket = self.home.join("board.sock");
        let desks = move || AgentDesks {
            issue: Some(capnp_rpc::new_client(StopDesk { asked_from, questions: Cell::new(0) })),
            usage: None,
            worktree: None,
        };
        let (stop, served) = serve_agent_with_desks(&self.home.join("board.db"), &socket, "servitor", desks)?;
        let mut command = isolated::egregore(&self.home);
        command.env(BOARD_SOCKET_ENV, &socket);
        let finished = self.run_stop_hook(command, Ending::First);
        drop(stop);
        drop(served.join());
        finished
    }

    fn run_stop_hook(&self, mut command: Command, ending: Ending) -> io::Result<Output> {
        let mut hook = command
            .args(["hook", "claude", "stop"])
            .current_dir(&self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = hook.stdin.take().ok_or_else(|| io::Error::other("the hook took no stdin"))?;
        write!(stdin, r#"{{"cwd":"{}","stop_hook_active":{}}}"#, self.root.display(), ending == Ending::SentBack)?;
        drop(stdin);
        hook.wait_with_output()
    }

    fn runs(&self) -> io::Result<usize> {
        Ok(fs::read_to_string(self.home.join("runs"))?.lines().count())
    }
}

/// Which of a session's turn ends the `stop` hook is run for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    First,
    SentBack,
}

/// An issue desk that says its servitor was asked to stop from the `asked_from`th question on.
struct StopDesk {
    asked_from: usize,
    questions: Cell<usize>,
}

impl issue_desk::Server for StopDesk {
    async fn stop_asked(
        self: Rc<Self>,
        _params: issue_desk::StopAskedParams,
        mut results: issue_desk::StopAskedResults,
    ) -> capnp::Result<()> {
        self.questions.set(self.questions.get() + 1);
        results.get().set_asked(self.questions.get() >= self.asked_from);
        Ok(())
    }
}

impl Drop for CountedProject {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.home));
    }
}

#[test]
fn a_session_that_verified_its_work_finishes_without_checking_again_until_it_edits_a_file() {
    // Setup
    let project = CountedProject::new("pass", 0).expect("project");
    let verified = project.verify().expect("egregore runs");

    // Execute
    let unchanged = project.finish_session().expect("egregore runs");
    let runs_unchanged = project.runs().expect("log");
    fs::write(project.root.join("edited.txt"), "new").expect("edit");
    let edited = project.finish_session().expect("egregore runs");
    let runs_edited = project.runs().expect("log");

    // Assert
    assert!(verified.status.success() && unchanged.status.success() && edited.status.success());
    assert_eq!((runs_unchanged, runs_edited), (1, 2));
}

#[test]
fn a_session_whose_verify_failed_is_checked_again_when_it_finishes() {
    // Setup
    let project = CountedProject::new("fail", 1).expect("project");
    let verified = project.verify().expect("egregore runs");

    // Execute
    let finished = project.finish_session().expect("egregore runs");

    // Assert
    assert!(!verified.status.success());
    assert_eq!(project.runs().expect("log"), 2);
    let shown = format!("{}{}", stdout(&finished), String::from_utf8_lossy(&finished.stderr));
    assert!(shown.contains("Checks failed in"), "{shown}");
}

/// Every event a pi extension handles, and the listed hook that covers it.
const PI_HANDLERS: &[(&str, &str, &str)] = &[
    ("crates/egregore/pi/index.ts", "tool_result", "mending"),
    ("crates/harness/adapters/src/pi_heading.ts", "session_start", "pi heading"),
    ("crates/harness/adapters/src/pi_heading.ts", "session_info_changed", "pi heading"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "session_start", "start"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "tool_call", "secrets"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "tool_result", "filter"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "input", "stop"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "turn_end", "pi compaction"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "agent_end", "stop"),
];

fn listed_hooks() -> io::Result<BTreeSet<String>> {
    let text = stdout(&egregore(Path::new(REPO), &["hook", "list"])?);
    Ok(text.lines().filter(|line| !line.is_empty() && !line.starts_with(' ')).map(str::to_owned).collect())
}

/// Returns the path, relative to the repository, and text of each TypeScript file under `dir`.
fn typescript_files(dir: &Path) -> io::Result<Vec<(String, String)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            found.extend(typescript_files(&path)?);
        } else if path.extension().is_some_and(|extension| extension == "ts") {
            let relative = path.strip_prefix(REPO).map_err(io::Error::other)?.display().to_string();
            found.push((relative, fs::read_to_string(&path)?));
        }
    }
    Ok(found)
}

#[test]
fn every_event_a_pi_extension_handles_belongs_to_a_listed_hook() {
    // Setup
    let extensions = typescript_files(&Path::new(REPO).join("crates")).expect("pi extensions");
    let listed = listed_hooks().expect("hook list");

    // Execute
    let handled: BTreeSet<(&str, &str)> = extensions
        .iter()
        .flat_map(|(file, text)| {
            text.split("pi.on(\"").skip(1).filter_map(|rest| Some((file.as_str(), rest.split_once('"')?.0)))
        })
        .collect();

    // Assert
    assert_eq!(handled, PI_HANDLERS.iter().map(|(file, event, _)| (*file, *event)).collect());
    assert!(PI_HANDLERS.iter().all(|(_, _, hook)| listed.contains(*hook)), "{listed:?}");
}

#[test]
fn every_memory_command_that_answers_a_hook_is_listed() {
    // Setup
    let cli = fs::read_to_string(Path::new(REPO).join("oneironautics/src/cli.rs")).expect("memory CLI");
    let listed: BTreeSet<String> =
        listed_hooks().expect("hook list").into_iter().filter(|hook| hook.starts_with("oneironautics ")).collect();

    // Execute
    let answering: BTreeSet<String> = cli
        .split("/// Hook handler:")
        .skip(1)
        .filter_map(|rest| rest.lines().nth(1)?.trim().split([' ', '{', ',']).next())
        .map(|variant| format!("oneironautics {}", variant.to_lowercase()))
        .collect();

    // Assert
    assert_eq!(answering, listed);
}

#[test]
fn a_servitor_asked_to_stop_ends_its_turn_without_the_checks() {
    // Setup
    let project = CountedProject::new("asked", 1).expect("project");
    fs::write(project.home.join("runs"), "").expect("log");

    // Execute
    let finished = project.finish_servitor_session(1).expect("egregore runs");

    // Assert
    assert!(finished.status.success());
    assert_eq!(project.runs().expect("log"), 0);
    assert_eq!(stdout(&finished), "");
}

#[test]
fn a_servitor_asked_to_stop_while_its_checks_run_is_not_sent_back() {
    // Setup
    let project = CountedProject::new("midway", 1).expect("project");

    // Execute
    let finished = project.finish_servitor_session(2).expect("egregore runs");

    // Assert
    assert_eq!(project.runs().expect("log"), 1);
    let shown = format!("{}{}", stdout(&finished), String::from_utf8_lossy(&finished.stderr));
    assert!(!shown.contains("Checks failed in"), "{shown}");
}

#[test]
fn a_servitor_not_asked_to_stop_is_sent_back_to_a_failed_check() {
    // Setup
    let project = CountedProject::new("unasked", 1).expect("project");

    // Execute
    let finished = project.finish_servitor_session(usize::MAX).expect("egregore runs");

    // Assert
    let shown = format!("{}{}", stdout(&finished), String::from_utf8_lossy(&finished.stderr));
    assert!(shown.contains("Checks failed in"), "{shown}");
}

#[test]
fn a_session_already_sent_back_ends_without_the_checks_running_again() {
    // Setup
    let project = CountedProject::new("sent-back", 1).expect("project");

    // Execute
    let finished = project.finish_sent_back_session().expect("egregore runs");

    // Assert
    assert!(finished.status.success(), "{}", stdout(&finished));
    assert_eq!(project.runs().ok().unwrap_or(0), 0);
}
