//! Starts the daemon with secrets kept in Bitwarden, and a fake `bw` that records its calls, to check when egregore asks
//! to unlock it and what egregore does when the operator declines.

use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{Output, Stdio};

use egregore_contracts::files::write_if_changed;
use egregore_factory_rules::error::Error;
use egregore_swarm_runtime::build_stamp::BuildStamp;
use egregore_swarm_runtime::secrets::broker::{Startup, serve};
use egregore_test_support::{temp_socket_dir, write_executable};

use crate::isolated;
use crate::support::text;

const BW_REFUSES_AN_EMPTY_PASSWORD: &str = "echo 'Master password is required.' >&2\nexit 1\n";

/// A home whose `secrets.env` holds `secrets`, with one project `acme/billing` on the forge `kind`.
struct Machine {
    home: PathBuf,
}

impl Machine {
    fn new(kind: &str, secrets: &str) -> io::Result<Self> {
        // The credential socket's path has to stay short.
        let home = temp_socket_dir("secrets");
        let project = home.join("billing");
        fs::create_dir_all(project.join(".agents"))?;
        fs::write(
            project.join(".agents/egregore.toml"),
            format!(
                "default_branch = \"main\"\n\n[forge]\nkind = \"{kind}\"\nhost = \"http://127.0.0.1:9\"\n\n\
                 [tracker]\nkind = \"{kind}\"\nmaintainer = \"austin\"\n\n[classifier]\nbackend = \"harness\"\n\n[pickup]\nunfiltered = true\n"
            ),
        )?;
        fs::write(
            home.join("config.toml"),
            format!("[projects.\"acme/billing\"]\npath = \"{}\"\n", project.display()),
        )?;
        write_if_changed(&home.join(".config/egregore/secrets.env"), secrets, Some(Permissions::from_mode(0o600)))?;
        write_executable(&home.join("bin/hc"), "#!/bin/sh\necho 'hc daemon not running' >&2\nexit 1\n")?;
        let machine = Self { home };
        machine.install_bw(BW_REFUSES_AN_EMPTY_PASSWORD)?;
        Ok(machine)
    }

    /// Installs a `bw` that records its arguments and then runs `body`.
    fn install_bw(&self, body: &str) -> io::Result<()> {
        let script = format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}", self.home.join("bw-calls").display());
        write_executable(&self.home.join("bin/bw"), &script)
    }

    fn bw_calls(&self) -> Option<String> {
        fs::read_to_string(self.home.join("bw-calls")).ok()
    }

    /// Isolates `command` in this home, with no secret in its environment.
    fn isolate(&self, mut command: std::process::Command) -> std::process::Command {
        for name in egregore_factory_rules::secrets::Secret::variable_names() {
            command.env_remove(name);
        }
        command
            .env_remove("BW_SESSION")
            .env("PATH", format!("{}:/usr/bin:/bin", self.home.join("bin").display()))
            .current_dir(&self.home);
        command
    }

    fn egregore(&self, args: &[&str]) -> io::Result<Output> {
        self.isolate(isolated::egregore(&self.home)).args(args).stdin(Stdio::null()).output()
    }

    fn arg(&self, relative: &str) -> String {
        self.home.join(relative).display().to_string()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.home));
    }
}

#[test]
fn a_token_that_no_polled_project_needs_never_opens_bitwarden_and_is_never_named() {
    // Setup
    let machine = Machine::new("gitlab", "FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=glpat-x\n").expect("machine");

    // Execute
    let output = machine
        .egregore(&[
            "daemon",
            "run",
            "--once",
            "--config",
            &machine.arg("config.toml"),
            "--ledger",
            &machine.arg("ledger.db"),
        ])
        .expect("run egregore");

    // Assert
    let printed = text(&output);
    let log = fs::read_to_string(machine.home.join(".local/state/egregore/daemon.log")).expect("the daemon ran a pass");
    assert_eq!(machine.bw_calls(), None);
    assert!(!printed.contains("FORGEJO_TOKEN") && !printed.contains("Bitwarden"), "{printed}");
    assert!(!log.contains("FORGEJO_TOKEN"), "{log}");
}

#[test]
fn a_command_makes_the_credential_that_the_daemon_refuses_from_its_own_secrets() {
    // Setup
    let machine = Machine::new("gitlab", "FORGEJO_TOKEN=forgejo-own\n").expect("machine");
    let build = BuildStamp::current().expect("stamp");
    let refuses = Box::new(|_| Err(Error::Config("nothing needed it when egregore started".to_owned())));
    let _serving = serve(
        &machine.home.join(".run/egregore/broker/broker.sock"),
        refuses,
        &Startup { warnings: &[], build: &build },
    )
    .expect("serves");

    // Execute
    let output =
        machine.egregore(&["token", "forgejo", "--config", &machine.arg("config.toml")]).expect("run egregore");

    // Assert
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "forgejo-own",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(target_os = "linux")]
mod on_a_terminal {
    use std::io::{self, Read as _, Write as _};
    use std::process::{Child, Stdio};
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::Machine;
    use crate::isolated;
    use crate::processes::wait_for_exit;

    const QUESTION_END: &str = "or press Enter to skip it:";
    const TIMEOUT: Duration = Duration::from_secs(30);

    /// `egregore daemon run --once` on a pseudo-terminal that `script` opens.
    struct Session {
        child: Child,
        output: Receiver<Vec<u8>>,
        seen: String,
    }

    impl Session {
        fn start(machine: &Machine) -> io::Result<Self> {
            let daemon = format!(
                "{} daemon run --once --config {} --ledger {}",
                env!("CARGO_BIN_EXE_egregore"),
                machine.arg("config.toml"),
                machine.arg("ledger.db")
            );
            let mut child = machine
                .isolate(isolated::binary("/usr/bin/script", &machine.home))
                .args(["-qec", &daemon, "/dev/null"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            let mut stdout = child.stdout.take().ok_or_else(|| io::Error::other("no stdout"))?;
            let (sender, output) = mpsc::channel();
            thread::spawn(move || {
                let mut bytes = [0; 4096];
                while let Ok(read @ 1..) = stdout.read(&mut bytes) {
                    if sender.send(bytes[..read].to_vec()).is_err() {
                        return;
                    }
                }
            });
            Ok(Self { child, output, seen: String::new() })
        }

        /// Types `keys` once the terminal shows the question.
        ///
        /// # Errors
        ///
        /// Returns what the terminal showed when no question appears within 30 seconds.
        fn answer(&mut self, keys: &str) -> io::Result<()> {
            let deadline = Instant::now() + TIMEOUT;
            while !self.seen.contains(QUESTION_END) {
                let left = deadline.saturating_duration_since(Instant::now());
                let Ok(bytes) = self.output.recv_timeout(left) else {
                    return Err(io::Error::other(format!("no question in: {}", self.seen)));
                };
                self.seen.push_str(&String::from_utf8_lossy(&bytes));
            }
            let stdin = self.child.stdin.as_mut().ok_or_else(|| io::Error::other("no stdin"))?;
            stdin.write_all(keys.as_bytes())?;
            stdin.flush()
        }

        /// Returns the exit code and everything the terminal showed, once egregore exits. Kills it after 30 seconds.
        fn finish(mut self) -> io::Result<(Option<i32>, String)> {
            let status = wait_for_exit(&mut self.child, TIMEOUT)?;
            while let Ok(bytes) = self.output.recv_timeout(Duration::from_secs(1)) {
                self.seen.push_str(&String::from_utf8_lossy(&bytes));
            }
            Ok((status.and_then(|status| status.code()), self.seen))
        }
    }

    #[test]
    fn enter_at_the_question_skips_bitwarden_and_egregore_goes_on_without_the_project() {
        // Setup
        let machine = Machine::new("forgejo", "FORGEJO_TOKEN=bw://forgejo\n").expect("machine");
        let mut session = Session::start(&machine).expect("start");

        // Execute
        session.answer("\n").expect("answer");
        let (_code, seen) = session.finish().expect("finish");

        // Assert
        assert!(
            seen.contains("FORGEJO_TOKEN: acme/billing is on Forgejo. Without it, agents cannot work on it."),
            "{seen}"
        );
        let warning = "Agents cannot work on acme/billing: FORGEJO_TOKEN is not set, because Bitwarden stayed locked. \
                       Unlock Bitwarden in Config, under Keys, or restart egregore.";
        assert_eq!(seen.matches(warning).count(), 1, "{seen}");
        assert!(machine.home.join("ledger.db").exists(), "egregore starts past the project: {seen}");
        assert!(!seen.contains("Master password is required"), "{seen}");
        assert_eq!(machine.bw_calls(), None);
    }

    #[test]
    fn y_at_the_question_starts_bitwarden() {
        // Setup
        let machine = Machine::new("forgejo", "FORGEJO_TOKEN=bw://forgejo\n").expect("machine");
        let mut session = Session::start(&machine).expect("start");

        // Execute
        session.answer("y\n").expect("answer");
        let (_code, seen) = session.finish().expect("finish");

        // Assert
        assert_eq!(machine.bw_calls().as_deref(), Some("unlock --raw\n"), "{seen}");
    }

    #[test]
    fn ctrl_c_at_the_question_ends_the_start_without_opening_bitwarden() {
        // Setup
        let machine = Machine::new("forgejo", "FORGEJO_TOKEN=bw://forgejo\n").expect("machine");
        let mut session = Session::start(&machine).expect("start");

        // Execute
        session.answer("\u{3}").expect("answer");
        let (code, seen) = session.finish().expect("finish");

        // Assert
        assert_eq!(code, Some(0), "{seen}");
        assert!(!seen.contains("stayed locked"), "egregore does not go on to connect the project: {seen}");
        assert_eq!(machine.bw_calls(), None);
        assert!(!machine.home.join("ledger.db").exists(), "the start ends before the ledger opens");
    }
}
