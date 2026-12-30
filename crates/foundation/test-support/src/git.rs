//! Real git repositories in temporary directories.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A directory of its own under the system temp directory, removed when this drops.
#[derive(Debug)]
pub struct TempRepo {
    pub path: PathBuf,
}

impl TempRepo {
    /// Creates the empty directory. It is not a git repository until [`TempRepo::init_git_with_base`] or `git init`.
    ///
    /// # Errors
    ///
    /// Returns the error from creating the directory.
    pub fn new(prefix: &str) -> io::Result<Self> {
        Self::below(&std::env::temp_dir(), prefix)
    }

    /// Creates the empty directory below `parent`, for a test whose files are too large for the system temp directory.
    ///
    /// # Errors
    ///
    /// Returns the error from creating the directory.
    pub fn below(parent: &Path, prefix: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
        let path = parent.join(format!(
            "egregore-it-{prefix}-{nanos}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    /// Writes `content` to `rel`, creating its directory.
    ///
    /// # Errors
    ///
    /// Returns the error from creating the directory or writing the file.
    pub fn write(&self, rel: &str, content: &str) -> io::Result<()> {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(full, content)
    }

    /// Makes a repository on `branch` whose first commit holds every file, and returns that commit.
    ///
    /// # Errors
    ///
    /// Returns the error of the git command that failed.
    pub fn init_git_with_base(&self, branch: &str) -> io::Result<String> {
        self.git(&["init", "--quiet", &format!("--initial-branch={branch}")])?;
        self.git(&["add", "--all"])?;
        self.git(&["commit", "--quiet", "-m", "base"])?;
        self.git(&["rev-parse", "HEAD"])
    }

    /// Commits every change to a new `branch`, and returns the commit.
    ///
    /// # Errors
    ///
    /// Returns the error of the git command that failed.
    pub fn commit_branch(&self, branch: &str, msg: &str) -> io::Result<String> {
        self.git(&["checkout", "--quiet", "-b", branch])?;
        self.git(&["add", "--all"])?;
        self.git(&["commit", "--quiet", "-m", msg])?;
        self.git(&["rev-parse", "HEAD"])
    }

    /// Runs `git args` here as a test author, without the machine's git config, and returns what it prints, trimmed.
    ///
    /// # Errors
    ///
    /// Returns the error from starting git, and one with what git printed when it fails.
    pub fn git(&self, args: &[&str]) -> io::Result<String> {
        git_as_author(&self.path, args)
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        if self.path.exists() {
            drop(fs::remove_dir_all(&self.path));
        }
    }
}

/// Runs `git args` in `dir` as a test author, without the machine's git config, and returns what it prints, trimmed.
///
/// # Errors
///
/// Returns the error from starting git, and one with what git printed when it fails.
pub fn git_as_author(dir: &Path, args: &[&str]) -> io::Result<String> {
    let output = Command::new("git")
        .args(["-c", "user.name=Egregore Test", "-c", "user.email=test@egregore.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // An agent running these tests carries a git hook that refuses the attributed commits they make.
        .env_remove("GIT_CONFIG_COUNT")
        .current_dir(dir)
        .output()?;
    printed(args, &output)
}

/// Runs `git args` in `dir` and returns what it prints, trimmed.
///
/// # Errors
///
/// Returns the error from starting git, and one with what git printed when it fails.
pub fn git_in(dir: &Path, args: &[&str]) -> io::Result<String> {
    printed(args, &Command::new("git").args(args).current_dir(dir).output()?)
}

fn printed(args: &[&str], output: &Output) -> io::Result<String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!("git {} failed: {stderr}", args.join(" "))));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
