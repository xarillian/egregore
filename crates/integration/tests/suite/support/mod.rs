pub(crate) mod pickup_fakes;
pub(crate) mod repair_factory;
pub(crate) mod spec_store;

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use egregore_contracts::ContextLimit;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::environment::{AgentEnvironment, AgentsConfig};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::model_attribution::MODEL_ATTRIBUTION_ENV;
use egregore_factory_rules::ports::{
    AeonLaunchSpec, ClassificationRequest, ClassificationResponse, ClassifierAnswer, ClassifierBackend, ClassifierUsage,
};
use egregore_factory_rules::text::one_line;
use egregore_factory_workflows::lint::LintDeps;
use egregore_swarm_runtime::daemon_log::StructuredLogWriter;
use egregore_swarm_runtime::git::LocalGit;
use egregore_swarm_runtime::herdr::HerdrAdapter;

/// What an integration test returns, so its body can use `?` on any error.
pub(crate) type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Test helper implementing [`egregore_factory_rules::daemon_log::DaemonLog`] over [`StructuredLogWriter`].
pub(crate) type DaemonLogWriter<W> = TestDaemonLog<W>;

pub(crate) struct TestDaemonLog<W>(StructuredLogWriter<W>);

impl<W: Write> TestDaemonLog<W> {
    pub(crate) fn new(console: W, path: PathBuf) -> Result<Self> {
        Ok(Self(StructuredLogWriter::new(console, path)?))
    }

    pub(crate) fn console_only(console: W) -> Self {
        Self(StructuredLogWriter::console_only(console))
    }
}

impl<W: Write> egregore_contracts::StructuredLog for TestDaemonLog<W> {
    fn emit(&self, record: &egregore_contracts::LogRecord) -> Result<()> {
        egregore_contracts::StructuredLog::emit(&self.0, record)
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        egregore_contracts::StructuredLog::local_time(&self.0, epoch_secs)
    }

    fn path(&self) -> Option<&Path> {
        egregore_contracts::StructuredLog::path(&self.0)
    }
}

impl<W: Write> egregore_factory_rules::daemon_log::DaemonLog for TestDaemonLog<W> {
    fn record(&self, event: &egregore_factory_rules::daemon_log::DaemonEvent<'_>) -> Result<()> {
        egregore_factory_rules::daemon_log::StructuredDaemonLog::new(&self.0).record(event)
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        egregore_contracts::StructuredLog::local_time(&self.0, epoch_secs)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RecordedRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) body: String,
    pub(crate) authorization: Option<String>,
}

/// GitHub's issue statuses as the fakes number them: (status id, name).
pub(crate) const GITHUB_STATUSES: [(&str, &str); 5] = [
    ("S_backlog", "Backlog"),
    ("S_todo", "Todo"),
    ("S_progress", "In progress"),
    ("S_review", "In review"),
    ("S_done", "Done"),
];

/// Answers the GraphQL calls that read the repository's issue statuses, look up an issue's node id, or move an issue
/// to a status. Returns `None` for every other request, so a fake can try it first and fall through.
///
/// An issue numbered `n` has the node id `I_n`.
pub(crate) fn github_status_reply(req: &RecordedRequest) -> Option<(u16, String)> {
    if req.method != "POST" || !req.path.ends_with("graphql") {
        return None;
    }
    let body: serde_json::Value = serde_json::from_str(&req.body).ok()?;
    let query = body["query"].as_str()?;
    if query.contains("setIssueStatus") {
        return Some((
            200,
            serde_json::json!({ "data": { "setIssueStatus": { "clientMutationId": null } } }).to_string(),
        ));
    }
    if query.contains("planningStatuses") {
        let nodes: Vec<_> =
            GITHUB_STATUSES.iter().map(|(id, name)| serde_json::json!({ "id": id, "name": name })).collect();
        return Some((
            200,
            serde_json::json!({ "data": { "repository": { "planningStatuses": { "nodes": nodes } } } }).to_string(),
        ));
    }
    if query.contains("issue(number: $number) { id }") {
        let number = body["variables"]["number"].as_u64()?;
        return Some((
            200,
            serde_json::json!({ "data": { "repository": { "issue": { "id": format!("I_{number}") } } } }).to_string(),
        ));
    }
    None
}

/// Returns each status move in `requests` as (issue number, status name), in the order they were made.
pub(crate) fn github_status_moves(requests: &[RecordedRequest]) -> Vec<(u64, String)> {
    requests
        .iter()
        .filter_map(|req| {
            let body: serde_json::Value = serde_json::from_str(&req.body).ok()?;
            if !body["query"].as_str()?.contains("setIssueStatus") {
                return None;
            }
            let number = body["variables"]["issueId"].as_str()?.strip_prefix("I_")?.parse().ok()?;
            let status_id = body["variables"]["statusId"].as_str()?;
            let (_, name) = GITHUB_STATUSES.iter().find(|(id, _)| *id == status_id)?;
            Some((number, (*name).to_owned()))
        })
        .collect()
}

/// Returns the string at JSON `pointer` in a recorded request's body, such as `/base`.
pub(crate) fn written_field(req: &RecordedRequest, pointer: &str) -> Option<String> {
    let body: serde_json::Value = serde_json::from_str(&req.body).ok()?;
    body.pointer(pointer)?.as_str().map(str::to_owned)
}

/// Login of the user a [`MockServer::github`] fake's credentials belong to.
pub(crate) const GITHUB_LOGIN: &str = "egregore-operator";

pub(crate) struct MockServer {
    pub(crate) base_url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockServer {
    pub(crate) fn start<F>(handler: F) -> io::Result<Self>
    where
        F: Fn(&RecordedRequest) -> (u16, String) + Send + Sync + 'static,
    {
        Self::start_on("127.0.0.1:0", handler)
    }

    /// Starts a GitHub fake whose credentials belong to [`GITHUB_LOGIN`]: it answers `GET /user`, which listing issues
    /// asks to resolve `@daemon`, and hands every other request to `handler`.
    pub(crate) fn github<F>(handler: F) -> io::Result<Self>
    where
        F: Fn(&RecordedRequest) -> (u16, String) + Send + Sync + 'static,
    {
        Self::start(move |req| {
            if req.method == "GET" && req.path == "/user" {
                return (200, format!(r#"{{"login":"{GITHUB_LOGIN}","type":"User"}}"#));
            }
            handler(req)
        })
    }

    /// Starts the server on `addr`, such as a port a test reserved for a server that starts later.
    pub(crate) fn start_on<F>(addr: &str, handler: F) -> io::Result<Self>
    where
        F: Fn(&RecordedRequest) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://{addr}");

        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reqs_ref = Arc::clone(&requests);
        let stop_ref = Arc::clone(&stop);
        let handler = Arc::new(handler);

        let handle = thread::spawn(move || {
            while !stop_ref.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ignored = handle_connection(stream, &reqs_ref, &*handler);
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self { base_url, requests, stop, handle: Some(handle) })
    }

    pub(crate) fn requests(&self) -> Vec<RecordedRequest> {
        match self.requests.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        drop(TcpStream::connect(self.base_url.trim_start_matches("http://")));
        if let Some(handle) = self.handle.take() {
            drop(handle.join());
        }
    }
}

fn handle_connection(
    stream: TcpStream,
    requests: &Arc<Mutex<Vec<RecordedRequest>>>,
    handler: &(impl Fn(&RecordedRequest) -> (u16, String) + ?Sized),
) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let path = parts.next().unwrap_or("").to_owned();

    let mut content_length: usize = 0;
    let mut authorization = None;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        if header == "\r\n" || header == "\n" || header.is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else { continue };
        if name.trim().eq_ignore_ascii_case("Content-Length") {
            content_length = value.trim().parse().map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        } else if name.trim().eq_ignore_ascii_case("Authorization") {
            authorization = Some(value.trim().to_owned());
        }
    }

    let mut body_bytes = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body_bytes)?;
    }
    let body = String::from_utf8(body_bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

    let recorded = RecordedRequest { method, path, body, authorization };
    let (status, resp_body) = handler(&recorded);
    match requests.lock() {
        Ok(mut guard) => guard.push(recorded),
        Err(poisoned) => poisoned.into_inner().push(recorded),
    }

    let reason = match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        404 => "Not Found",
        _ => "Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    writer.write_all(response.as_bytes())?;
    writer.flush()?;
    Ok(())
}

static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) struct TempRepo {
    pub(crate) path: PathBuf,
}

impl TempRepo {
    pub(crate) fn new(prefix: &str) -> io::Result<Self> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "egregore-it-{prefix}-{nanos}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub(crate) fn write(&self, rel: &str, content: &str) -> io::Result<()> {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(full, content)
    }

    pub(crate) fn init_git_with_base(&self, branch: &str) -> io::Result<String> {
        self.git(&["init", "--quiet", &format!("--initial-branch={branch}")])?;
        self.git(&["add", "--all"])?;
        self.git(&["commit", "--quiet", "-m", "base"])?;
        self.git(&["rev-parse", "HEAD"])
    }

    pub(crate) fn commit_branch(&self, branch: &str, msg: &str) -> io::Result<String> {
        self.git(&["checkout", "--quiet", "-b", branch])?;
        self.git(&["add", "--all"])?;
        self.git(&["commit", "--quiet", "-m", msg])?;
        self.git(&["rev-parse", "HEAD"])
    }

    pub(crate) fn git(&self, args: &[&str]) -> io::Result<String> {
        let output = Command::new("git")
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
            // An agent running these tests carries a git hook that refuses the attributed commits they make.
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove(MODEL_ATTRIBUTION_ENV)
            .current_dir(&self.path)
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        if self.path.exists() {
            drop(fs::remove_dir_all(&self.path));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClassifierSet {
    IssuesOnly,
    IssuesAndReview,
}

pub(crate) fn write_standard_classifiers(repo: &TempRepo, set: ClassifierSet) -> io::Result<()> {
    repo.write(
        ".agents/egregore.toml",
        "default_branch = \"main\"\nverify_cmd = [\"cargo\", \"test\"]\n\n[review]\nmax_diff_lines = 500\nmin_probability = 0.8\nauto_merge = \"off\"\n",
    )?;
    repo.write(
        ".agents/guardrails",
        ".agents/classifiers/\n.agents/guardrails\n.agents/protected\n.agents/egregore.toml\n.github/workflows/\n",
    )?;
    repo.write(".agents/protected", ".agents/protected\n**/AGENTS.md\nCargo.toml\n")?;
    repo.write(
        ".agents/classifiers/issues/scope.yml",
        "instructions: Is scope bounded?\ncriteria:\n  bounded: Bounded.\n  unbounded: Unbounded.\nstarts_on: [bounded]\n",
    )?;
    if set == ClassifierSet::IssuesAndReview {
        repo.write(
            ".agents/classifiers/review/diff.yml",
            "instructions: Does diff match the issue?\ncriteria:\n  trivial: No behavior change.\n  same_intent: Matches issue.\n  different: Diverges.\nmerges_on: [trivial, same_intent]\n",
        )?;
    }
    Ok(())
}

/// Writes `body` to `rel` under `repo_path` as an executable script.
/// Returns what `git args` prints in `dir`, trimmed.
pub(crate) fn git_in(dir: &Path, args: &[&str]) -> TestResult<String> {
    let out = Command::new("git").args(args).current_dir(dir).output()?;
    if !out.status.success() {
        return Err(format!("git {args:?}: {}", String::from_utf8_lossy(&out.stderr)).into());
    }
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

pub(crate) fn create_executable_script(repo_path: &Path, rel: &str, body: &str) -> io::Result<()> {
    egregore_test_support::write_executable(&repo_path.join(rel), body)
}

/// Daemon log under `dir` whose console is the file `stdout` and whose log file is `state/egregore/daemon.log`.
pub(crate) fn daemon_log_in(dir: &Path) -> Result<DaemonLogWriter<fs::File>> {
    let console = fs::File::create(dir.join("stdout"))?;
    DaemonLogWriter::new(console, dir.join("state/egregore/daemon.log"))
}

/// Returns the message after the local time on each line of the `daemon.log` that [`daemon_log_in`] writes under `dir`,
/// with the padding after its subject collapsed. A daemon that logged nothing wrote no file.
pub(crate) fn logged_messages(dir: &Path) -> std::io::Result<Vec<String>> {
    let text = match fs::read_to_string(dir.join("state/egregore/daemon.log")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        read => read?,
    };
    Ok(stamped_lines(&text).into_iter().map(|(_, message)| one_line(&message)).collect())
}

/// Splits each line of `text` into its leading local time and the message after it.
pub(crate) fn stamped_lines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(|line| {
            let (stamp, message) = line.split_once(' ').unwrap_or((line, ""));
            (stamp.to_owned(), message.to_owned())
        })
        .collect()
}

/// Returns whether `stamp` is an RFC 3339 local time with its UTC offset, such as `2026-12-07T15:45:46-06:00`.
pub(crate) fn is_local_time(stamp: &str) -> bool {
    let shape = stamp.chars().map(|c| if c.is_ascii_digit() { 'd' } else { c }).collect::<String>();
    shape == "dddd-dd-ddTdd:dd:dd-dd:dd" || shape == "dddd-dd-ddTdd:dd:dd+dd:dd"
}

/// Lint dependencies for a checkout whose lints must never reach a decision model.
pub(crate) fn lint_deps_without_model(git: &LocalGit) -> LintDeps<'_> {
    LintDeps { git, connect: &no_model, fallback: &no_fallback }
}

/// Fallback connector for a project with no `[lint]` fallback.
pub(crate) fn no_fallback(_: &ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> {
    Ok(None)
}

/// Connector that fails, standing in for a decision model a test must never reach.
pub(crate) fn no_model(_: &ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> {
    Err(Error::Config("this test has no decision model".to_owned()))
}

/// Decision model answering every request with one fixed choice per question; clones share the record of requests.
#[derive(Clone, Default)]
pub(crate) struct FixedModel {
    answers: BTreeMap<String, ClassifierAnswer>,
    pub(crate) requests: Arc<Mutex<Vec<ClassificationRequest>>>,
}

impl FixedModel {
    /// Answers `question` with `choice` at `probability`, leaving the rest of the mass on `other`.
    pub(crate) fn answering(question: &str, choice: &str, probability: f64, other: &str) -> Self {
        let probabilities = BTreeMap::from([(choice.to_owned(), probability), (other.to_owned(), 1.0 - probability)]);
        let answer = ClassifierAnswer { choice: choice.to_owned(), probabilities };
        Self { answers: BTreeMap::from([(question.to_owned(), answer)]), requests: Arc::default() }
    }

    /// Also answers `question` with `choice` at `probability`, leaving the rest of the mass on `other`.
    pub(crate) fn and_answering(mut self, question: &str, choice: &str, probability: f64, other: &str) -> Self {
        let Self { answers, .. } = Self::answering(question, choice, probability, other);
        self.answers.extend(answers);
        self
    }

    /// Returns every request the model was sent, in order.
    pub(crate) fn requests_seen(&self) -> Vec<ClassificationRequest> {
        match self.requests.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    pub(crate) fn diffs_seen(&self) -> Vec<String> {
        let requests = match self.requests.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        requests.iter().map(|r| r.state["diff"].as_str().unwrap_or_default().to_owned()).collect()
    }
}

impl ClassifierBackend for FixedModel {
    fn label(&self) -> &str {
        "fixed"
    }

    fn evaluate(&self, request: &ClassificationRequest) -> Result<ClassificationResponse> {
        match self.requests.lock() {
            Ok(mut guard) => guard.push(request.clone()),
            Err(poisoned) => poisoned.into_inner().push(request.clone()),
        }
        Ok(ClassificationResponse {
            model: "fixed-model".to_owned(),
            usage: ClassifierUsage::default(),
            answers: self.answers.clone(),
        })
    }
}

pub(crate) const COMMENTS_LINT: &str = "instructions: Does a comment restate the code?\ncriteria:\n  clean: No comment restates code.\n  restates: A comment restates code.\nmerges_on: [clean]\n";

/// Commits `COMMENTS_LINT` and a source file on `main`, points `origin/main` there as a fetch would, then commits one
/// change on a feature branch and leaves another uncommitted.
pub(crate) fn linted_repo_with_change(prefix: &str) -> io::Result<TempRepo> {
    let repo = TempRepo::new(prefix)?;
    repo.write(".agents/egregore.toml", "default_branch = \"main\"\n")?;
    repo.write(".agents/lints/comments.yml", COMMENTS_LINT)?;
    repo.write("src/lib.rs", "pub fn base() {}\n")?;
    repo.init_git_with_base("main")?;
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"])?;
    repo.write("src/committed.rs", "pub fn committed() {}\n")?;
    repo.commit_branch("egregore/9-feature", "committed change")?;
    repo.write("src/lib.rs", "pub fn base() {}\n// uncommitted edit\n")?;
    Ok(repo)
}

/// Test implementation of [`egregore_factory_rules::ports::HarnessCommandBuilder`] backed by `crates/harness/*`.
#[derive(Debug, Clone)]
pub(crate) struct TestHarnessBuilder {
    machine: egregore_harness_env::environment::Machine,
    zone: jiff::tz::TimeZone,
}

impl TestHarnessBuilder {
    /// Builds commands for a machine whose home is `dir/home` and whose XDG state is `dir/xdg-state`.
    pub(crate) fn under(dir: &Path) -> Self {
        Self {
            machine: egregore_harness_env::environment::Machine::new(&dir.join("home"), &dir.join("xdg-state")),
            zone: jiff::tz::TimeZone::system(),
        }
    }

    pub(crate) fn in_time_zone(mut self, zone: jiff::tz::TimeZone) -> Self {
        self.zone = zone;
        self
    }
}

impl egregore_factory_rules::ports::HarnessCommandBuilder for TestHarnessBuilder {
    fn preflight(&self) -> Result<()> {
        Ok(())
    }

    fn build_agent_command(&self, spec: &egregore_factory_rules::ports::AgentLaunchSpec) -> Result<Vec<String>> {
        let identity = egregore_harness_env::identity::AgentIdentityConfig::Untouched;
        egregore_harness_adapters::launch::build_command(
            &egregore_swarm_core::launch::agent_to_launch_spec(spec)?,
            &identity,
            &self.machine,
        )
    }

    fn build_aeon_command(&self, spec: &egregore_factory_rules::ports::AeonLaunchSpec) -> Result<Vec<String>> {
        let identity = egregore_harness_env::identity::AgentIdentityConfig::Untouched;
        egregore_harness_adapters::launch::build_command(
            &egregore_swarm_core::launch::aeon_to_launch_spec(spec)?,
            &identity,
            &self.machine,
        )
    }

    fn looks_rate_limited(&self, text: &str) -> bool {
        egregore_harness_env::usage_limit::looks_rate_limited(text)
    }

    fn usage_limit_on_screen(&self, screen: &str, rested_at: u64) -> Option<egregore_factory_rules::ports::UsageLimit> {
        egregore_harness_env::usage_limit::usage_limit_on_screen(screen, rested_at, &self.zone)
    }
}

/// Returns a Herdr adapter that drives the fake `hc` script at `bin` and builds commands for a machine under the
/// directory that holds `bin`, which must be a test's temporary directory.
pub(crate) fn fake_hc_launcher(bin: &Path) -> HerdrAdapter {
    fake_hc_launcher_with(bin, TestHarnessBuilder::under(bin.parent().unwrap_or(bin)))
}

/// Returns a Herdr adapter that drives the fake `hc` script at `bin` and builds commands with `builder`.
pub(crate) fn fake_hc_launcher_with(bin: &Path, builder: TestHarnessBuilder) -> HerdrAdapter {
    HerdrAdapter::with_bin(bin.display().to_string(), Duration::from_secs(2), Duration::from_millis(20))
        .with_command_builder(Arc::new(builder))
}

/// Builds `claude --task` for every agent and `claude` for the aeon, whatever the spec says.
#[derive(Debug)]
pub(crate) struct PlainBuilder;

impl egregore_factory_rules::ports::HarnessCommandBuilder for PlainBuilder {
    fn preflight(&self) -> Result<()> {
        Ok(())
    }

    fn build_agent_command(&self, _spec: &egregore_factory_rules::ports::AgentLaunchSpec) -> Result<Vec<String>> {
        Ok(vec!["claude".to_owned(), "--task".to_owned()])
    }

    fn build_aeon_command(&self, _spec: &egregore_factory_rules::ports::AeonLaunchSpec) -> Result<Vec<String>> {
        Ok(vec!["claude".to_owned()])
    }

    fn looks_rate_limited(&self, _text: &str) -> bool {
        false
    }

    fn usage_limit_on_screen(
        &self,
        _screen: &str,
        _rested_at: u64,
    ) -> Option<egregore_factory_rules::ports::UsageLimit> {
        None
    }
}

/// Returns the entries a fake script appended to `path`, each ending with `terminator`, or none when the script never
/// wrote the file.
pub(crate) fn recorded(path: &Path, terminator: &str) -> io::Result<Vec<String>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    Ok(text.split(terminator).filter(|entry| !entry.is_empty()).map(str::to_owned).collect())
}

/// Returns a launch of the aeon in `cwd`.
pub(crate) fn aeon_spec(cwd: &Path) -> AeonLaunchSpec {
    AeonLaunchSpec {
        name: "aeon".to_owned(),
        heading: "Aeon".to_owned(),
        harness: "claude".to_owned(),
        model: String::new(),
        mode: None,
        effort: String::new(),
        context_limit: ContextLimit::Default,
        cwd: cwd.to_path_buf(),
        prompt: "Watch".to_owned(),
        environment: AgentEnvironment::aeon_outside_projects(&AgentsConfig::new()).to_environment_bundle(),
    }
}
