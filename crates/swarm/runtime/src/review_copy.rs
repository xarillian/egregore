//! The copy of a commit that a reviewer reads: a repository of its own, which shares nothing with the project's checkout.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use egregore_contracts::error::Result;

use crate::git::{origin_url, run_git};

/// Checks `commit` of the checkout at `repo_path` out into a new repository at `copy`, with its history. Replaces what is
/// at `copy`.
///
/// The copy knows the URL of `origin` without a password in it, and gets no other setting of the checkout.
pub(crate) fn make(repo_path: &Path, commit: &str, copy: &Path) -> Result<()> {
    remove(copy)?;
    fs::create_dir_all(copy)?;
    run_git(copy, &["init", "--quiet", "--template="])?;
    run_git(copy, &["config", "core.hooksPath", "/dev/null"])?;
    run_git(copy, &["config", "remote.origin.url", &without_sign_in(&origin_url(repo_path)?)])?;
    // Version 2 of the protocol serves a commit that no branch holds any more.
    let source = repo_path.to_string_lossy();
    run_git(copy, &["-c", "protocol.version=2", "fetch", "--quiet", "--no-tags", &source, commit])?;
    run_git(copy, &["checkout", "--quiet", "--detach", commit])?;
    if copy.join(".githooks").is_dir() {
        // The `start` hook sets this in a worktree, and it cannot write to the copy.
        run_git(copy, &["config", "core.hooksPath", ".githooks"])?;
    }
    Ok(())
}

/// Removes the copy at `copy`, if there is one.
pub(crate) fn remove(copy: &Path) -> Result<()> {
    match fs::remove_dir_all(copy) {
        Err(err) if err.kind() != ErrorKind::NotFound => Err(err.into()),
        Ok(()) | Err(_) => Ok(()),
    }
}

/// Returns `url` without the user and password of an HTTP address.
fn without_sign_in(url: &str) -> String {
    let is_http = |scheme: &str| scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
    let Some((scheme, rest)) = url.split_once("://").filter(|(scheme, _)| is_http(scheme)) else {
        return url.to_owned();
    };
    let (host, path) = match rest.split_once('/') {
        Some((host, path)) => (host, Some(path)),
        None => (rest, None),
    };
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    match path {
        Some(path) => format!("{scheme}://{host}/{path}"),
        None => format!("{scheme}://{host}"),
    }
}

#[cfg(test)]
mod tests {
    use egregore_test_support::git::TempRepo;

    use super::{make, without_sign_in};

    #[test]
    fn a_copy_replaces_an_older_one_and_holds_a_commit_that_no_branch_has() -> std::io::Result<()> {
        // Setup
        let project = TempRepo::new("copied")?;
        let copies = TempRepo::new("copies")?;
        project.write("lib.rs", "one\n")?;
        project.write(".githooks/post-checkout", "")?;
        project.init_git_with_base("main")?;
        project.git(&["remote", "add", "origin", "https://user:secret@example.com/acme/app.git"])?;
        project.write("lib.rs", "two\n")?;
        let amended = project.commit_branch("change", "feat: change it")?;
        project.git(&["commit", "--quiet", "--amend", "-m", "feat: amend it"])?;
        copies.write("one/left.txt", "")?;
        let copy = copies.path.join("one");

        // Execute
        make(&project.path, &amended, &copy).map_err(std::io::Error::other)?;

        // Assert
        let config = std::fs::read_to_string(copy.join(".git/config"))?;
        assert_eq!(std::fs::read_to_string(copy.join("lib.rs"))?, "two\n");
        assert!(!copy.join("left.txt").exists());
        assert!(config.contains("hooksPath = .githooks"), "{config}");
        assert!(config.contains("https://example.com/acme/app.git") && !config.contains("secret"), "{config}");
        Ok(())
    }

    #[test]
    fn only_an_http_address_loses_its_sign_in() {
        // Setup
        let urls = [
            "https://t@h.example/a/b",
            "HTTPS://u:p@h.example/a/b",
            "https://u:p@h.example",
            "git@github.com:acme/app.git",
            "ssh://git@h.example/a@b",
            "/srv/a@b.git",
        ];

        // Execute
        let kept = urls.map(without_sign_in);

        // Assert
        assert_eq!(
            kept,
            ["https://h.example/a/b", "HTTPS://h.example/a/b", "https://h.example", urls[3], urls[4], urls[5]]
        );
    }
}
