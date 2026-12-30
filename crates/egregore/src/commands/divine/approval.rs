//! `egregore divine approval`: asks the operator to approve exact file changes.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::Args;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::BoardId;
use egregore_contracts::operator_name;
use egregore_divining_domain::{
    AttachmentPayload, AuthorRole, FileChange, NewAttachment, NewThread, RequestedFile, Urgency,
};
use egregore_factory_rules::ports::WorktreeManager as _;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

use super::{CommonTarget, posts};
use crate::OutputFormat;
use crate::wiring::now_epoch_secs;

#[derive(Args)]
pub(crate) struct ApprovalArgs {
    /// Replace the file at PATH in this worktree with the whole content of `NEW_FILE` (repeatable).
    #[arg(long = "file", num_args = 3, value_names = ["PATH", "NEW_FILE", "REASON"], required = true)]
    files: Vec<String>,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    #[command(flatten)]
    target: CommonTarget,
}

pub(super) fn handle_approval(args: &ApprovalArgs) -> Result<ExitCode> {
    let worktree = worktree_root()?;
    let files = requested_files(&args.files, &worktree)?;
    let fingerprint = LocalWorktreeManager.read_fingerprint(&worktree)?.map(|carried| carried.to_string());
    let count = files.len();
    let request = NewThread {
        tags: Vec::new(),
        id: None,
        board_id: BoardId::parse("general")?,
        author_id: operator_name(),
        author_role: AuthorRole::Operator,
        title: format!("Approve changes to {count} {}", if count == 1 { "file" } else { "files" }),
        body: String::new(),
        urgency: Urgency::Normal,
        parent_ref: None,
        attachments: vec![NewAttachment { id: None, payload: AttachmentPayload::FileRequest { files, fingerprint } }],
        created_at: now_epoch_secs(),
    };
    posts::post(&request, &args.target, args.format)
}

/// Returns the file changes `--file` names: each worktree file as it is now, and the whole content proposed for it.
fn requested_files(triples: &[String], worktree: &Path) -> Result<Vec<RequestedFile>> {
    triples
        .chunks(3)
        .map(|triple| {
            let [path, new_file, reason] = triple else {
                return Err(Error::Validation(
                    "--file takes a path, a file with its new content, and a reason".to_owned(),
                ));
            };
            let path = path.trim();
            let before = match fs::read_to_string(worktree.join(path)) {
                Ok(text) => Some(text),
                Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                Err(err) => return Err(Error::Validation(format!("cannot read `{path}` in this worktree: {err}"))),
            };
            let after = fs::read_to_string(new_file)
                .map_err(|err| Error::Validation(format!("cannot read the new content in `{new_file}`: {err}")))?;
            let change = Some(FileChange { before, after });
            Ok(RequestedFile { path: path.to_owned(), reason: reason.trim().to_owned(), change })
        })
        .collect()
}

/// Returns the top of the git worktree the command runs in, which a file request's paths are relative to.
fn worktree_root() -> Result<PathBuf> {
    let output = Command::new("git").args(["rev-parse", "--show-toplevel"]).output()?;
    if !output.status.success() {
        return Err(Error::Validation("--file needs to run inside the git worktree that holds the files".to_owned()));
    }
    Ok(PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use egregore_divining_domain::FileChange;

    use super::requested_files;

    #[test]
    fn a_file_request_carries_the_worktree_file_and_the_whole_proposed_file() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-board-file-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(dir.join("wt/.github")).expect("worktree");
        fs::write(dir.join("wt/.github/ci.yml"), "on: push\n").expect("current");
        fs::write(dir.join("ci.yml"), "on: [push, pull_request]\n").expect("proposed");
        fs::write(dir.join("lint.toml"), "deny = true\n").expect("proposed new");
        let proposed = |name: &str| dir.join(name).display().to_string();
        let triples =
            [".github/ci.yml", &proposed("ci.yml"), "run on PRs", "lint.toml", &proposed("lint.toml"), "new lint"]
                .map(str::to_owned);

        // Execute
        let files = requested_files(&triples, &dir.join("wt")).expect("files");

        // Assert
        let changes: Vec<(&str, Option<FileChange>)> =
            files.iter().map(|f| (f.path.as_str(), f.change.clone())).collect();
        assert_eq!(
            changes,
            [
                (
                    ".github/ci.yml",
                    Some(FileChange {
                        before: Some("on: push\n".to_owned()),
                        after: "on: [push, pull_request]\n".to_owned()
                    })
                ),
                ("lint.toml", Some(FileChange { before: None, after: "deny = true\n".to_owned() })),
            ]
        );
        drop(fs::remove_dir_all(&dir));
    }
}
