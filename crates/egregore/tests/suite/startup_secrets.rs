//! Checks that a secret which egregore does not need opens no password manager, and that a command makes a credential
//! which the daemon refuses. A fake `bw` records its calls.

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
                 [tracker]\nkind = \"{kind}\"\nmaintainer = \"austin\"\n\n[classifier]\nbackend = \"harness\"\n\n[queue]\nunfiltered = true\n"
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
        .isolate(isolated::daemon(&machine.home).expect("window"))
        .args(["--once", "--config", &machine.arg("config.toml"), "--ledger", &machine.arg("ledger.db")])
        .stdin(Stdio::null())
        .output()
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
