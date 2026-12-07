//! Runs the `egregore lint` binary against a temporary checkout judged by a fake local decision model.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

const LINT: &str =
    "instructions: Does a comment restate the code?\ncriteria:\n  clean: No.\n  restates: Yes.\nmerges_on: [clean]\n";

const LOCAL_PROJECT: &str = "[classifier]\nbackend = \"local\"\n";

/// Jev project whose lints fall back to the machine's local default.
const JEV_FALLING_BACK: &str = "[classifier]\nbackend = \"jev\"\n[lint]\nfallback = \"local\"\n";

/// Harness project running `{root}/harness`, whose lints fall back to the machine's local default.
const HARNESS_FALLING_BACK: &str =
    "[classifier]\nbackend = \"harness\"\ncommand = [\"{root}/harness\"]\nsamples = 1\n[lint]\nfallback = \"local\"\n";

/// A git checkout of a project with one lint and an uncommitted change, plus a machine config whose default model is
/// a fake `chorus-decide` running `decide`.
static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct Checkout {
    root: PathBuf,
}

impl Checkout {
    /// Builds a checkout of a `backend = "local"` project.
    fn new(name: &str, decide: &str) -> io::Result<Self> {
        Self::of(name, LOCAL_PROJECT, decide)
    }

    /// Builds a checkout whose manifest is `manifest`, with `{root}` standing for the checkout's temporary root.
    fn of(name: &str, manifest: &str, decide: &str) -> io::Result<Self> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
        let root = std::env::temp_dir().join(format!(
            "egregore-cli-lint-{name}-{nanos}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let checkout = Self { root };
        checkout
            .write("repo/.agents/egregore.toml", &manifest.replace("{root}", &checkout.root.display().to_string()))?;
        checkout.write("repo/.agents/lints/comments.yml", LINT)?;
        checkout.write("repo/src/lib.rs", "pub fn base() {}\n")?;
        checkout.git(&["init", "--quiet", "--initial-branch=main"])?;
        checkout.git(&["add", "--all"])?;
        checkout.git(&["commit", "--quiet", "-m", "base"])?;
        checkout.git(&["update-ref", "refs/remotes/origin/main", "HEAD"])?;
        checkout.write("repo/src/lib.rs", "pub fn base() {}\n// returns nothing\n")?;
        checkout.write("model.gguf", "weights")?;
        checkout.script("chorus-decide", decide)?;
        let machine = format!(
            "[decision]\ndefault = \"fake\"\n[decision.models.fake]\npath = \"{}\"\ncommand = [\"{}\"]\n",
            checkout.root.join("model.gguf").display(),
            checkout.root.join("chorus-decide").display()
        );
        checkout.write("config.toml", &machine)?;
        checkout.write("xdg/egregore/config.toml", &machine)?;
        Ok(checkout)
    }

    /// Writes an executable `sh` script at `rel` that reads its input, then runs `body`.
    fn script(&self, rel: &str, body: &str) -> io::Result<()> {
        self.write(rel, &format!("#!/bin/sh\ncat > /dev/null\n{body}\n"))?;
        make_executable(&self.root.join(rel))
    }

    /// Drops `[decision].default` from the machine config, keeping its models.
    fn without_machine_default(&self) -> io::Result<()> {
        let config = fs::read_to_string(self.root.join("config.toml"))?;
        self.write("config.toml", &config.replace("default = \"fake\"\n", ""))
    }

    fn write(&self, rel: &str, content: &str) -> io::Result<()> {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)
    }

    fn git(&self, args: &[&str]) -> io::Result<()> {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=Egregore Test",
                "-c",
                "user.email=test@egregore.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(self.root.join("repo"))
            .status()?;
        if status.success() { Ok(()) } else { Err(io::Error::other(format!("git {} failed", args.join(" ")))) }
    }

    /// Sets the machine's default model to run with a context of `tokens`.
    fn with_context_size(&self, tokens: usize) -> io::Result<()> {
        let config = fs::read_to_string(self.root.join("config.toml"))?;
        self.write(
            "config.toml",
            &config.replace("chorus-decide\"]", &format!("chorus-decide\", \"--context-size\", \"{tokens}\"]")),
        )
    }

    /// Runs `egregore lint` with no Jev key in reach, so a run that tried Jev could not pass.
    fn lint(&self, extra: &[&str]) -> io::Result<Output> {
        self.lint_command(extra, &self.root.join("state")).output()
    }

    /// Builds `egregore lint` with no Jev key in reach, queueing for local models under `state`.
    fn lint_command(&self, extra: &[&str], state: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_egregore"));
        command
            .args(["lint", "--repo-path"])
            .arg(self.root.join("repo"))
            .arg("--config")
            .arg(self.root.join("config.toml"))
            .args(extra)
            .env("XDG_STATE_HOME", state)
            .env_remove("TYPESAFE_API_KEY");
        command
    }
}

impl Checkout {
    /// Runs the Claude `preflight` hook on `body`, with the fake model as the machine default, since the hook takes no
    /// `--config`.
    fn preflight_hook(&self, body: &str) -> io::Result<Output> {
        let payload =
            serde_json::json!({ "cwd": self.root.join("repo"), "head_ref": "egregore/9-feature", "body": body });
        Command::new(env!("CARGO_BIN_EXE_egregore"))
            .args(["hook", "claude", "preflight"])
            .arg(payload.to_string())
            .env("XDG_CONFIG_HOME", self.root.join("xdg"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("HOME", &self.root)
            .env_remove("TYPESAFE_API_KEY")
            .output()
    }
}

impl Checkout {
    /// Runs `egregore open` on `body` for `xarillian/gl-app`, with the fake model as the machine default, since
    /// `open` takes no `--config`.
    fn open(&self, body: &str) -> io::Result<Output> {
        self.write("pr.md", body)?;
        Command::new(env!("CARGO_BIN_EXE_egregore"))
            .args(["open", "xarillian/gl-app", "--title", "Add a feature", "--head", "egregore/9-feature"])
            .arg("--body-file")
            .arg(self.root.join("pr.md"))
            .arg("--repo-path")
            .arg(self.root.join("repo"))
            .env("XDG_CONFIG_HOME", self.root.join("xdg"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("HOME", &self.root)
            .env("GITLAB_TOKEN", "gl-tok")
            .env_remove("TYPESAFE_API_KEY")
            .output()
    }
}

/// GitLab that answers one request as a created merge request and keeps what it received.
struct OneShotGitLab {
    url: String,
    received: JoinHandle<io::Result<String>>,
}

impl OneShotGitLab {
    const CREATED: &str = r#"{"iid":9,"web_url":"https://gitlab.example/xarillian/gl-app/-/merge_requests/9"}"#;

    fn start() -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        let received = thread::spawn(move || {
            let (mut stream, _) = listener.accept()?;
            let request = read_request(&stream)?;
            write!(
                stream,
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                Self::CREATED.len(),
                Self::CREATED
            )?;
            Ok(request)
        });
        Ok(Self { url, received })
    }

    /// Returns the request line and body GitLab received, or an empty request when nothing called it.
    fn received(self) -> io::Result<String> {
        // Wake a listener still waiting, so a command that never called GitLab fails the test instead of hanging it.
        drop(TcpStream::connect(self.url.trim_start_matches("http://")));
        self.received.join().map_err(|panic| io::Error::other(format!("GitLab thread panicked: {panic:?}")))?
    }
}

/// Reads one HTTP request from `stream`, returning its request line followed by its body.
fn read_request(stream: &TcpStream) -> io::Result<String> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut content_length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().map_err(io::Error::other)?;
        }
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body)?;
    Ok(format!("{request_line}{}", String::from_utf8_lossy(&body)))
}

impl Drop for Checkout {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.root));
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

fn answering(clean: f64) -> String {
    format!(
        "echo '{{\"answers\":{{\"comments\":{{\"choice\":\"clean\",\"probabilities\":{{\"clean\":{clean},\"restates\":{}}}}}}}}}'",
        1.0 - clean
    )
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn passing_lints_exit_zero_judged_by_the_local_model() {
    let checkout = Checkout::new("pass", &answering(0.9)).expect("checkout");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(0), "{}{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).contains("[PASS] comments             clean; passing choices 0.90"), "{}", stdout(&output));
    assert!(stdout(&output).contains("judged by chorus:fake"), "{}", stdout(&output));
}

#[test]
fn failing_lint_exits_one() {
    let checkout = Checkout::new("fail", &answering(0.2)).expect("checkout");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(1), "{}{}", stdout(&output), stderr(&output));
    assert!(
        stdout(&output).contains("[FAIL] comments             clean; passing choices 0.20, needs 0.80"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn model_failure_exits_two_rather_than_failing_a_lint() {
    let checkout = Checkout::new("model-error", "echo 'model would not load' >&2\nexit 3").expect("checkout");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(2), "{}{}", stdout(&output), stderr(&output));
    assert!(stderr(&output).starts_with("Error: "), "{}", stderr(&output));
    assert!(stderr(&output).contains(CI_JUDGES), "{}", stderr(&output));
    assert!(stdout(&output).is_empty(), "{}", stdout(&output));
}

#[test]
fn local_project_refuses_jev_with_an_error_exit() {
    let checkout = Checkout::new("refuse-jev", &answering(0.9)).expect("checkout");

    let output = checkout.lint(&["--decision-model", "jev"]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(2), "{}{}", stdout(&output), stderr(&output));
    assert!(stderr(&output).contains("--decision-model jev is refused"), "{}", stderr(&output));
}

#[test]
fn checkout_without_lints_exits_zero_saying_so() {
    let checkout = Checkout::new("no-lints", "exit 3").expect("checkout");
    fs::remove_dir_all(checkout.root.join("repo/.agents/lints")).expect("remove lints");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(0), "{}{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).contains("no .agents/lints/ directory"), "{}", stdout(&output));
}

const CI_JUDGES: &str = "Review triage in CI will judge the lints, so the pull request need not wait";

const VALID_PR: &str = "Closes #9\n\n# Description\nAdd a feature.\n\n## Differences from the issue\nNone.\n\n# Reversion\nRevert the merge commit.\n";

#[test]
fn jev_project_falls_back_to_the_machine_default_when_jev_cannot_be_built() {
    let checkout = Checkout::of("fallback-build", JEV_FALLING_BACK, &answering(0.9)).expect("checkout");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(0), "{}{}", stdout(&output), stderr(&output));
    assert!(
        stdout(&output).contains(
            "1 of 1 lints pass, judged by chorus:fake as the [lint] fallback, because the project's decision model \
             failed: Configuration error: TYPESAFE_API_KEY must be set"
        ),
        "{}",
        stdout(&output)
    );
}

#[test]
fn project_model_failing_mid_call_falls_back_to_the_machine_default() {
    let checkout = Checkout::of("fallback-call", HARNESS_FALLING_BACK, &answering(0.2)).expect("checkout");
    checkout.script("harness", "echo 'rate limited' >&2\nexit 1").expect("harness script");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(1), "{}{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).contains("[FAIL] comments             clean; passing choices 0.20"), "{}", stdout(&output));
    assert!(stdout(&output).contains("judged by chorus:fake as the [lint] fallback"), "{}", stdout(&output));
    assert!(stdout(&output).contains("rate limited"), "{}", stdout(&output));
}

#[test]
fn failing_lint_from_the_project_model_never_falls_back() {
    let checkout = Checkout::of("fallback-fail", HARNESS_FALLING_BACK, &answering(0.9)).expect("checkout");
    checkout.script("harness", "echo '{\"answers\":{\"comments\":\"restates\"}}'").expect("harness script");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(1), "{}{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).contains("0 of 1 lints pass, judged by harness:claude\n"), "{}", stdout(&output));
}

#[test]
fn project_without_a_lint_fallback_exits_two_when_its_model_cannot_be_built() {
    let checkout = Checkout::of("no-fallback", "[classifier]\nbackend = \"jev\"\n", &answering(0.9)).expect("checkout");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(2), "{}{}", stdout(&output), stderr(&output));
    assert!(stderr(&output).contains("TYPESAFE_API_KEY must be set"), "{}", stderr(&output));
    assert!(stdout(&output).is_empty(), "{}", stdout(&output));
}

#[test]
fn machine_without_a_default_model_leaves_nothing_to_fall_back_to() {
    let checkout = Checkout::of("fallback-no-default", JEV_FALLING_BACK, &answering(0.9)).expect("checkout");
    checkout.without_machine_default().expect("drop default");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(2), "{}{}", stdout(&output), stderr(&output));
    assert!(stderr(&output).contains("TYPESAFE_API_KEY must be set"), "{}", stderr(&output));
}

#[test]
fn explicit_decision_model_never_falls_back() {
    let checkout = Checkout::of("fallback-flag", JEV_FALLING_BACK, &answering(0.9)).expect("checkout");

    let output = checkout.lint(&["--decision-model", "jev"]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(2), "{}{}", stdout(&output), stderr(&output));
    assert!(stderr(&output).contains("TYPESAFE_API_KEY must be set"), "{}", stderr(&output));
}

#[test]
fn local_project_whose_model_fails_never_reaches_jev() {
    let manifest = format!("{LOCAL_PROJECT}[lint]\nfallback = \"local\"\n");
    let checkout =
        Checkout::of("local-no-jev", &manifest, "echo 'model would not load' >&2\nexit 3").expect("checkout");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(2), "{}{}", stdout(&output), stderr(&output));
    assert!(stderr(&output).contains("model would not load"), "{}", stderr(&output));
    assert!(!stderr(&output).contains("TYPESAFE_API_KEY"), "{}", stderr(&output));
    assert!(!stderr(&output).contains("fallback"), "{}", stderr(&output));
}

#[test]
fn preflight_hook_allows_a_pull_request_whose_lint_fails_showing_the_advisory() {
    let checkout = Checkout::new("hook-fail", &answering(0.2)).expect("checkout");

    let output = checkout.preflight_hook(VALID_PR).expect("run preflight hook");

    assert_eq!(output.status.code(), Some(0), "{}{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).starts_with("Lints failed. Lints are advisory here"), "{}", stdout(&output));
    assert!(
        stdout(&output).contains("[FAIL] comments             clean; passing choices 0.20, needs 0.80"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn preflight_hook_allows_a_pull_request_whose_lints_cannot_run_saying_why() {
    let checkout = Checkout::new("hook-error", "echo 'model would not load' >&2\nexit 3").expect("checkout");

    let output = checkout.preflight_hook(VALID_PR).expect("run preflight hook");

    assert_eq!(output.status.code(), Some(0), "{}{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).starts_with("Lints could not run: "), "{}", stdout(&output));
    assert!(stdout(&output).contains("model would not load"), "{}", stdout(&output));
    assert!(stdout(&output).contains(CI_JUDGES), "{}", stdout(&output));
}

#[test]
fn open_files_the_pull_request_when_its_lints_cannot_run_saying_ci_will_judge_them() {
    let gitlab = OneShotGitLab::start().expect("fake GitLab");
    let manifest = format!("{LOCAL_PROJECT}[forge]\nkind = \"gitlab\"\nhost = \"{}\"\n", gitlab.url);
    let checkout =
        Checkout::of("open-lint-error", &manifest, "echo 'model would not load' >&2\nexit 3").expect("checkout");

    let output = checkout.open(VALID_PR).expect("run egregore open");

    assert_eq!(output.status.code(), Some(0), "{}{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).starts_with("Lints could not run: "), "{}", stdout(&output));
    assert!(stdout(&output).contains(CI_JUDGES), "{}", stdout(&output));
    assert!(
        stdout(&output).ends_with("Opened PR #9: https://gitlab.example/xarillian/gl-app/-/merge_requests/9\n"),
        "{}",
        stdout(&output)
    );
    let request = gitlab.received().expect("GitLab request");
    let (request_line, body) = request.split_once('\n').expect("request line");
    assert!(request_line.starts_with("POST /api/v4/projects/xarillian%2Fgl-app/merge_requests "), "{request}");
    let merge_request: serde_json::Value = serde_json::from_str(body).expect("JSON body");
    assert_eq!(merge_request["source_branch"], "egregore/9-feature", "{request}");
}

#[test]
fn preflight_hook_still_refuses_a_bad_pull_request_body() {
    let checkout = Checkout::new("hook-bad-body", &answering(0.9)).expect("checkout");

    let output = checkout.preflight_hook(&VALID_PR.replace("# Reversion", "# Rollback")).expect("run preflight hook");

    assert_eq!(output.status.code(), Some(2), "{}{}", stdout(&output), stderr(&output));
    assert!(stderr(&output).contains("PR validation failed"), "{}", stderr(&output));
    assert!(stdout(&output).is_empty(), "{}", stdout(&output));
}

#[test]
fn preflight_hook_allows_a_pull_request_whose_lints_pass() {
    let checkout = Checkout::new("hook-pass", &answering(0.9)).expect("checkout");

    let output = checkout.preflight_hook(VALID_PR).expect("run preflight hook");

    assert_eq!(output.status.code(), Some(0), "{}{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).starts_with("Lints passed."), "{}", stdout(&output));
}

#[test]
fn two_lints_at_once_run_the_local_model_one_at_a_time() {
    let first = Checkout::new("queue-first", "").expect("checkout");
    let second = Checkout::new("queue-second", "").expect("checkout");
    let running = first.root.join("running");
    let overlapped = first.root.join("overlapped");
    let decide = format!(
        "mkdir '{}' 2>/dev/null || touch '{}'\nsleep 1\nrmdir '{}'\n{}",
        running.display(),
        overlapped.display(),
        running.display(),
        answering(0.9)
    );
    first.script("chorus-decide", &decide).expect("first script");
    second.script("chorus-decide", &decide).expect("second script");
    let state = first.root.join("state");

    let runs = [&first, &second].map(|checkout| {
        checkout.lint_command(&[], &state).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("start lint")
    });

    for run in runs {
        let output = run.wait_with_output().expect("lint finishes");
        assert_eq!(output.status.code(), Some(0), "{}{}", stdout(&output), stderr(&output));
    }
    assert!(!overlapped.exists(), "two model processes ran at once");
}

#[test]
fn diff_too_large_for_the_context_exits_two_without_starting_the_model() {
    let checkout = Checkout::of("too-big", JEV_FALLING_BACK, "").expect("checkout");
    let started = checkout.root.join("started");
    checkout.script("chorus-decide", &format!("touch '{}'\n{}", started.display(), answering(0.9))).expect("script");
    checkout.with_context_size(1024).expect("context size");
    checkout.write("repo/src/lib.rs", &"// one line of a diff the model cannot hold\n".repeat(200)).expect("big diff");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(2), "{}{}", stdout(&output), stderr(&output));
    assert!(
        stderr(&output)
            .contains("tokens, more than the model's 1024-token context, so egregore did not start the model"),
        "{}",
        stderr(&output)
    );
    assert!(!started.exists(), "the model started");
}
