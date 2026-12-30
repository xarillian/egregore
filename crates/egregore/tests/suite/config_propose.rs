//! `egregore config propose` against a stand-in `claude`, which plays the agent inside a real `bwrap` sandbox. Needs
//! `bwrap` on `PATH`.

use std::env;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::thread;

use egregore_test_support::git::TempRepo;
use serde_json::{Value, json};

use crate::isolated;
use crate::support::{git, text, write_stand_in};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const QUESTIONS: &str = r#"[{"id": "tracker", "question": "Where do its issues live?", "answers": ["GitHub", "Linear"]},
    {"id": "spec", "question": "Should an agent write a spec?", "answers": ["Yes", "No"]}]"#;
const PROPOSED: &str =
    r#"{"proposals": [{"id": "tracker", "answer": "GitHub", "reason": "The origin is on GitHub."}]}"#;
const MANIFEST: &str = "default_branch = \"main\"\n";
/// Stands for a token in the address of the `origin` remote.
const PLACEHOLDER: &str = "placeholder";

/// A home with a machine config and a stand-in `claude`, and a project beside it.
struct Machine {
    dir: TempRepo,
}

impl Machine {
    /// Writes `config` as the machine config, and a `claude` that runs `script` for each prompt.
    fn new(config: &str, script: &str) -> TestResult<Self> {
        let machine = Self { dir: TempRepo::new("egregore-config-propose")? };
        write_stand_in(&machine.home().join(".local/bin/claude"), script)?;
        machine.dir.write("home/.config/egregore/config.toml", config)?;
        machine.dir.write("app/.agents/egregore.toml", MANIFEST)?;
        git(&machine.project(), &["init", "--quiet", "--initial-branch=main"])?;
        let origin = format!("https://{PLACEHOLDER}@github.com/acme/app.git");
        git(&machine.project(), &["remote", "add", "origin", &origin])?;
        Ok(machine)
    }

    fn home(&self) -> PathBuf {
        self.dir.path.join("home")
    }

    fn project(&self) -> PathBuf {
        self.dir.path.join("app")
    }

    fn manifest(&self) -> PathBuf {
        self.project().join(".agents/egregore.toml")
    }

    fn machine_config(&self) -> PathBuf {
        self.home().join(".config/egregore/config.toml")
    }

    /// Returns the folder that holds the agent's home, workspace, and sessions.
    fn agent_folder(&self) -> PathBuf {
        self.home().join(".local/state/egregore/archons/setup.agent")
    }

    /// Returns the folder that the agent starts in and can write.
    fn workspace(&self) -> PathBuf {
        self.agent_folder().join("workspace")
    }

    fn propose(&self) -> TestResult<Output> {
        self.propose_for(&self.project())
    }

    fn propose_for(&self, project: &Path) -> TestResult<Output> {
        let mut command = isolated::egregore(&self.home());
        let inherited = env::var_os("PATH").unwrap_or_default();
        let path = [self.home().join(".local/bin")].into_iter().chain(env::split_paths(&inherited));
        command.env("PATH", env::join_paths(path)?);
        Ok(command.args(["config", "propose"]).arg(project).args(["--questions", QUESTIONS]).output()?)
    }
}

/// Returns a machine config whose `claude` harness runs `models` for the spec role, in order.
fn config_with(models: &[&str]) -> String {
    let harness = "[harnesses.claude]\ndefault_model = \"sonnet\"\ndefault_effort = \"low\"\ndaytime_slots = 1\n\
                   nighttime_slots = 0\n";
    let slot = |model: &&str| {
        format!(
            "\n[[role_slots]]\nrole = \"spec\"\nharness = \"claude\"\nmodel = \"{model}\"\ndaytime_slots = 1\n\
             nighttime_slots = 0\n"
        )
    };
    format!("{harness}{}", models.iter().map(slot).collect::<String>())
}

/// Returns a shell command that prints the end of a turn as Claude Code does.
fn answers(result: &str) -> String {
    turn_end(&json!({"type": "result", "subtype": "success", "is_error": false, "session_id": "s", "result": result}))
}

fn fails(error: &str) -> String {
    turn_end(&json!({"type": "result", "subtype": "error", "is_error": true, "session_id": "s", "result": error}))
}

fn turn_end(message: &Value) -> String {
    format!("cat <<'END'\n{message}\nEND")
}

fn proposals(output: &Output) -> TestResult<Value> {
    assert!(output.status.success(), "{}", text(output));
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn prints_the_proposals_of_the_agent() -> TestResult {
    // Setup
    let answer = answers(&format!("The project is on GitHub.\n```json\n{PROPOSED}\n```"));
    let machine = Machine::new(&config_with(&[]), &format!("read -r prompt\n{answer}"))?;

    // Execute
    let output = machine.propose()?;

    // Assert
    assert_eq!(proposals(&output)?, serde_json::from_str::<Value>(PROPOSED)?);
    Ok(())
}

#[test]
fn an_agent_that_writes_the_manifest_and_the_machine_config_changes_neither() -> TestResult {
    // Setup
    let machine = Machine::new(&config_with(&[]), "")?;
    let [manifest, config] = [machine.manifest(), machine.machine_config()].map(|path| path.display().to_string());
    let writes = format!(
        "read -r prompt\ncat '{manifest}' > seen\necho changed > '{manifest}'\necho changed > '{config}'\n\
         rm -f '{manifest}' '{config}'\n{}",
        answers(PROPOSED)
    );
    write_stand_in(&machine.home().join(".local/bin/claude"), &writes)?;

    // Execute
    let output = machine.propose()?;

    // Assert
    proposals(&output)?;
    assert_eq!(fs::read_to_string(machine.workspace().join("seen"))?, MANIFEST, "the agent can read the project");
    assert_eq!(fs::read_to_string(machine.manifest())?, MANIFEST);
    assert_eq!(fs::read_to_string(machine.machine_config())?, config_with(&[]));
    Ok(())
}

#[test]
fn a_model_at_its_rate_limit_hands_over_to_the_next_one() -> TestResult {
    // Setup
    let script = format!(
        "read -r prompt\ncase \"$*\" in\n*haiku*)\n{}\n;;\n*)\n{}\n;;\nesac",
        fails("Claude usage limit reached"),
        answers(PROPOSED)
    );
    let machine = Machine::new(&config_with(&["haiku", "opus"]), &script)?;
    let limited = Machine::new(&config_with(&["haiku"]), &script)?;

    // Execute
    let output = machine.propose()?;
    let refused = limited.propose()?;

    // Assert
    assert_eq!(proposals(&output)?, serde_json::from_str::<Value>(PROPOSED)?);
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(text(&refused).contains("Claude usage limit reached"), "{}", text(&refused));
    Ok(())
}

#[test]
fn a_machine_without_a_harness_says_where_to_add_one() -> TestResult {
    // Setup
    let machine = Machine::new("", "")?;

    // Execute
    let output = machine.propose()?;

    // Assert
    assert!(!output.status.success(), "{}", text(&output));
    let message = "No harness is set up. Add one on the Harnesses page of Global.";
    assert!(text(&output).contains(message), "{}", text(&output));
    Ok(())
}

#[test]
fn the_prompt_names_the_remote_without_its_user_information() -> TestResult {
    // Setup
    let script = format!("read -r prompt\nprintf '%s' \"$prompt\" > prompt.json\n{}", answers(PROPOSED));
    let machine = Machine::new(&config_with(&[]), &script)?;

    // Execute
    let output = machine.propose()?;

    // Assert
    proposals(&output)?;
    let prompt = fs::read_to_string(machine.workspace().join("prompt.json"))?;
    assert!(prompt.contains("https://github.com/acme/app.git"), "{prompt}");
    assert!(!prompt.contains(PLACEHOLDER), "{prompt}");
    Ok(())
}

#[test]
fn a_harness_without_slots_does_not_get_the_project_whatever_slots_a_role_has_on_it() -> TestResult {
    for models in [&[][..], &["opus"]] {
        // Setup
        let config = config_with(models).replacen("daytime_slots = 1", "daytime_slots = 0", 1);
        let machine = Machine::new(&config, &answers(PROPOSED))?;

        // Execute
        let output = machine.propose()?;

        // Assert
        let refused = !output.status.success() && text(&output).contains("No harness is set up");
        assert!(refused, "{models:?}: {}", text(&output));
    }
    Ok(())
}

#[test]
fn a_second_run_waits_until_the_first_one_leaves_the_folder_of_the_agent() -> TestResult {
    // Setup
    // `rmdir` fails when another run deletes the workspace during the sleep, and the turn then has no answer.
    let script = format!("read -r prompt\nmkdir busy && sleep 0.5 && rmdir busy && {}", answers(PROPOSED));
    let machine = Machine::new(&config_with(&[]), &script)?;

    // Execute
    let outputs = thread::scope(|scope| {
        [(); 2]
            .map(|()| scope.spawn(|| machine.propose().map_err(|err| err.to_string())))
            .map(thread::ScopedJoinHandle::join)
    });

    // Assert
    for output in outputs {
        proposals(&output.map_err(|_panic| "a run panicked")??)?;
    }
    Ok(())
}

#[test]
fn a_second_run_finds_nothing_of_the_first() -> TestResult {
    // Setup
    let planted = "\"$HOME/planted\" planted ../sessions/planted";
    let script = format!(
        "read -r prompt\nfor file in {planted}; do [ ! -e \"$file\" ] || exit 1; done\ntouch {planted} || exit 1\n{}",
        answers(PROPOSED)
    );
    let machine = Machine::new(&config_with(&[]), &script)?;

    // Execute
    let outputs = [machine.propose()?, machine.propose()?];

    // Assert
    for output in &outputs {
        proposals(output)?;
    }
    for dir in ["home", "workspace", "sessions"] {
        assert!(machine.agent_folder().join(dir).join("planted").exists(), "the agent can write its {dir}");
    }
    Ok(())
}

#[test]
fn a_model_that_takes_over_finds_nothing_of_the_one_before() -> TestResult {
    // Setup
    let script = format!(
        "read -r prompt\ncase \"$*\" in\n*haiku*)\ntouch planted\n{}\n;;\n*)\n[ ! -e planted ] || exit 1\n{}\n;;\nesac",
        fails("Claude usage limit reached"),
        answers(PROPOSED)
    );
    let machine = Machine::new(&config_with(&["haiku", "opus"]), &script)?;

    // Execute
    let output = machine.propose()?;

    // Assert
    proposals(&output)?;
    Ok(())
}

#[test]
fn the_agent_reads_its_own_sign_in_and_none_of_another_harness_or_role() -> TestResult {
    // Setup
    let machine = Machine::new(&config_with(&[]), "")?;
    let own = ".claude/.credentials.json";
    let others = [
        ".pi/agent/auth.json",
        ".gemini/oauth_creds.json",
        ".gemini/antigravity-cli/antigravity-oauth-token",
        ".local/state/egregore/environments/acme__app/implementation/claude/0123456789abcdef/mcp.json",
    ];
    for file in [own].iter().chain(&others) {
        machine.dir.write(&format!("home/{file}"), "{}")?;
    }
    let is_hidden = |file: &&str| format!("[ ! -r \"$HOME/{file}\" ] || exit 1\n");
    let script = format!(
        "read -r prompt\ncat \"$HOME/{own}\" > /dev/null || exit 1\n\
         while [ \"$1\" != --settings ]; do shift || exit 1; done\ncat \"$2\" > /dev/null || exit 1\n{}{}",
        others.iter().map(is_hidden).collect::<String>(),
        answers(PROPOSED)
    );
    write_stand_in(&machine.home().join(".local/bin/claude"), &script)?;

    // Execute
    let output = machine.propose()?;

    // Assert
    proposals(&output)?;
    Ok(())
}

#[test]
fn a_mounted_directory_that_holds_the_sign_in_of_another_harness_hides_it() -> TestResult {
    // Setup
    let machine = Machine::new(&config_with(&[]), "")?;
    let dotfiles = machine.dir.path.join("dotfiles");
    machine.dir.write("dotfiles/notes.md", "shared")?;
    machine.dir.write("dotfiles/auth.json", "{}")?;
    machine.dir.write("home/.pi/agent/README.md", "pi")?;
    machine.dir.write("home/.pi/agent/extensions/tool.ts", "pi")?;
    machine.dir.write("home/.claude/.credentials.json", "{}")?;
    symlink(&dotfiles, machine.home().join(".claude/shared"))?;
    symlink(dotfiles.join("auth.json"), machine.home().join(".pi/agent/auth.json"))?;
    let project = machine.home().join(".pi");
    git(&project, &["init", "--quiet", "--initial-branch=main"])?;
    let script = format!(
        "read -r prompt\ncd '{}' || exit 1\n[ -s notes.md ] && [ ! -s auth.json ] || exit 1\n\
         cd '{}/agent' || exit 1\n[ -s README.md ] && [ ! -s auth.json ] && [ ! -e extensions/tool.ts ] || exit 1\n{}",
        dotfiles.display(),
        project.display(),
        answers(PROPOSED)
    );
    write_stand_in(&machine.home().join(".local/bin/claude"), &script)?;

    // Execute
    let output = machine.propose_for(&project)?;

    // Assert
    proposals(&output)?;
    Ok(())
}
