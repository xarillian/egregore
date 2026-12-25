//! Starts the programs behind each command, through a trait so tests can record them instead.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, ExitStatus};

/// Result of a command, whose error is the message to print.
pub(crate) type Result<T> = std::result::Result<T, String>;

/// A program with its arguments and extra environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Invocation {
    program: &'static str,
    args: Vec<OsString>,
    env: Vec<(&'static str, &'static str)>,
}

impl Invocation {
    pub(crate) fn new<const N: usize>(program: &'static str, args: [&str; N]) -> Self {
        Self { program, args: Vec::new(), env: Vec::new() }.args(args)
    }

    pub(crate) fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    pub(crate) fn args<A: AsRef<OsStr>>(mut self, args: impl IntoIterator<Item = A>) -> Self {
        self.args.extend(args.into_iter().map(|arg| arg.as_ref().to_owned()));
        self
    }

    /// Appends `invocation`'s program and arguments, for a program that runs another.
    pub(crate) fn command(self, invocation: &Self) -> Self {
        self.arg(invocation.program).args(&invocation.args)
    }

    pub(crate) fn env(mut self, name: &'static str, value: &'static str) -> Self {
        self.env.push((name, value));
        self
    }
}

impl fmt::Display for Invocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (name, value) in &self.env {
            write!(f, "{name}={value:?} ")?;
        }
        write!(f, "{}", self.program)?;
        for arg in &self.args {
            let arg = arg.to_string_lossy();
            if arg.is_empty() || arg.contains(char::is_whitespace) {
                write!(f, " {arg:?}")?;
            } else {
                write!(f, " {arg}")?;
            }
        }
        Ok(())
    }
}

/// What a program printed and the code it exited with.
#[derive(Debug, Clone, Default)]
pub(crate) struct Captured {
    pub(crate) code: i32,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

/// Runs programs from the workspace root. Both operations fail only when the program cannot start or a signal stops it.
pub(crate) trait Runner {
    /// Runs `invocation` with its output passed through and returns its exit code.
    fn status(&self, invocation: &Invocation) -> Result<i32>;

    /// Runs `invocation` and returns what it printed.
    fn capture(&self, invocation: &Invocation) -> Result<Captured>;
}

/// Runs `invocation` with its output passed through, and fails unless it exits with zero.
pub(crate) fn run(runner: &dyn Runner, invocation: &Invocation) -> Result<()> {
    match runner.status(invocation)? {
        0 => Ok(()),
        code => Err(format!("`{invocation}` exited with {code}")),
    }
}

/// Returns what `invocation` prints on stdout, and fails unless it exits with zero.
pub(crate) fn read(runner: &dyn Runner, invocation: &Invocation) -> Result<String> {
    let captured = runner.capture(invocation)?;
    if captured.code == 0 {
        return Ok(captured.stdout);
    }
    Err(format!("`{invocation}` exited with {}: {}", captured.code, captured.stderr.trim()))
}

/// Prints `line` on `out`.
pub(crate) fn report(out: &mut dyn Write, line: &str) -> Result<()> {
    writeln!(out, "{line}").map_err(|err| format!("cannot print: {err}"))
}

/// Runs programs for real.
#[derive(Debug)]
pub(crate) struct SystemRunner {
    root: PathBuf,
}

impl SystemRunner {
    pub(crate) const fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn command(&self, invocation: &Invocation) -> Command {
        let mut command = Command::new(invocation.program);
        for (name, _) in std::env::vars_os().filter(|(name, _)| describes_this_package(name)) {
            command.env_remove(name);
        }
        command.args(&invocation.args).envs(invocation.env.iter().copied()).current_dir(&self.root);
        command
    }
}

impl Runner for SystemRunner {
    fn status(&self, invocation: &Invocation) -> Result<i32> {
        let status = self.command(invocation).status().map_err(|err| cannot_start(invocation, &err))?;
        exit_code(invocation, status)
    }

    fn capture(&self, invocation: &Invocation) -> Result<Captured> {
        let output = self.command(invocation).output().map_err(|err| cannot_start(invocation, &err))?;
        Ok(Captured {
            code: exit_code(invocation, output.status)?,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// Returns whether `cargo run` set the variable `name` to describe `xtask`. Some build scripts, such as ring's, rerun
/// when one of these changes, so a cargo command that inherited them would rebuild crates that plain cargo just built.
fn describes_this_package(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| name.starts_with("CARGO_PKG_") || name.starts_with("CARGO_MANIFEST_"))
}

fn cannot_start(invocation: &Invocation, err: &std::io::Error) -> String {
    format!("cannot start `{}`: {err}", invocation.program)
}

fn exit_code(invocation: &Invocation, status: ExitStatus) -> Result<i32> {
    status.code().ok_or_else(|| format!("`{invocation}` was stopped: {status}"))
}

#[cfg(test)]
pub(crate) mod fake {
    use std::cell::RefCell;

    use super::{Captured, Invocation, Result, Runner};

    /// Records every invocation. Each succeeds and prints nothing unless an answer covers it.
    #[derive(Debug, Default)]
    pub(crate) struct FakeRunner {
        answers: Vec<(&'static str, Option<Captured>)>,
        lines: RefCell<Vec<String>>,
    }

    impl FakeRunner {
        /// Makes each invocation that starts with `prefix` exit with `code` after printing `stdout`.
        pub(crate) fn answer(mut self, prefix: &'static str, code: i32, stdout: &str) -> Self {
            let captured = Captured { code, stdout: stdout.to_owned(), stderr: "fake stderr".to_owned() };
            self.answers.push((prefix, Some(captured)));
            self
        }

        /// Makes each invocation that starts with `prefix` fail to start.
        pub(crate) fn missing(mut self, prefix: &'static str) -> Self {
            self.answers.push((prefix, None));
            self
        }

        /// Returns the invocations so far as command lines.
        pub(crate) fn lines(&self) -> Vec<String> {
            self.lines.borrow().clone()
        }
    }

    impl Runner for FakeRunner {
        fn status(&self, invocation: &Invocation) -> Result<i32> {
            self.capture(invocation).map(|captured| captured.code)
        }

        fn capture(&self, invocation: &Invocation) -> Result<Captured> {
            let line = invocation.to_string();
            let answer = self.answers.iter().find(|(prefix, _)| line.starts_with(prefix));
            self.lines.borrow_mut().push(line);
            match answer {
                None => Ok(Captured::default()),
                Some((_, Some(captured))) => Ok(captured.clone()),
                Some((prefix, None)) => Err(format!("cannot start `{prefix}`")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{Invocation, Runner as _, SystemRunner, read, run};

    #[test]
    fn the_system_runner_starts_programs_in_its_root_with_their_environment() {
        // Setup
        let root = std::env::temp_dir().canonicalize().expect("temp dir");
        let runner = SystemRunner::new(root.clone());
        let script = Invocation::new("sh", ["-c", "pwd; echo \"$XTASK_PROBE\"; echo oops >&2; exit 3"]);

        // Execute
        let captured = runner.capture(&script.clone().env("XTASK_PROBE", "seen")).expect("sh starts");
        let code = runner.status(&Invocation::new("sh", ["-c", "exit 4"])).expect("sh starts");

        // Assert
        assert_eq!(captured.stdout, format!("{}\nseen\n", root.display()));
        assert_eq!((captured.code, captured.stderr.as_str(), code), (3, "oops\n", 4));
    }

    #[test]
    fn programs_do_not_inherit_the_variables_that_describe_xtask() {
        // Setup
        let runner = SystemRunner::new(PathBuf::from("/"));
        let script = Invocation::new("sh", ["-c", "echo \"[$CARGO_MANIFEST_DIR$CARGO_PKG_NAME]\"; test -n \"$CARGO\""]);

        // Execute
        let captured = runner.capture(&script).expect("sh starts");

        // Assert
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some(), "cargo sets it for tests");
        assert_eq!((captured.code, captured.stdout.as_str()), (0, "[]\n"));
    }

    #[test]
    fn a_failure_names_the_command_and_why_it_failed() {
        // Setup
        let runner = SystemRunner::new(PathBuf::from("/"));
        let failing = Invocation::new("sh", ["-c", "echo broken >&2; exit 3"]);
        let absent = Invocation::new("egregore-no-such-program", []);
        let killed = Invocation::new("sh", ["-c", "kill -9 $$"]);

        // Execute
        let ran = run(&runner, &Invocation::new("sh", ["-c", "exit 3"])).expect_err("exit 3");
        let printed = read(&runner, &failing).expect_err("exit 3");
        let unstarted = run(&runner, &absent).expect_err("not installed");
        let stopped = run(&runner, &killed).expect_err("killed");

        // Assert
        assert_eq!(ran, "`sh -c \"exit 3\"` exited with 3");
        assert!(printed.ends_with("exited with 3: broken"), "{printed}");
        assert!(unstarted.starts_with("cannot start `egregore-no-such-program`"), "{unstarted}");
        assert!(stopped.contains("was stopped"), "{stopped}");
    }
}
