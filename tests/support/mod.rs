#![allow(dead_code, reason = "test support helpers are shared selectively across integration test binaries")]

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub(crate) struct RecordedRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) body: String,
}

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
        let listener = TcpListener::bind("127.0.0.1:0")?;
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
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        if header == "\r\n" || header == "\n" || header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.trim().eq_ignore_ascii_case("Content-Length")
        {
            content_length = value.trim().parse().map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        }
    }

    let mut body_bytes = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body_bytes)?;
    }
    let body = String::from_utf8(body_bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

    let recorded = RecordedRequest { method, path, body };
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

pub(crate) struct TempRepo {
    pub(crate) path: PathBuf,
}

impl TempRepo {
    pub(crate) fn new(prefix: &str) -> io::Result<Self> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
        let path = std::env::temp_dir().join(format!("egregore-it-{prefix}-{nanos}"));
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
        "default_branch = \"main\"\nverify_cmd = [\"cargo\", \"test\"]\n\n[review]\nmax_diff_lines = 500\nmin_probability = 0.8\njev_model = \"jev-1.14.0\"\nauto_merge = \"off\"\n",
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

pub(crate) fn create_executable_script(repo_path: &Path, rel: &str, body: &str) -> io::Result<()> {
    let path = repo_path.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms)?;
    }
    Ok(())
}
