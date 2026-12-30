use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use egregore_contracts::{HARNESS_LABEL, TerminalActivity, TerminalInfo, WORKTREE_LABEL};
use egregore_divining_domain::{
    AttachmentPayload, AuthorRole, BoardId, Cursor, FileChange, NewAttachment, NewThread, NewVerdict, RequestedFile,
    ThreadDetail, Urgency, VerdictKind,
};
use egregore_divining_server::StoreHandle;
use egregore_divining_store::DiviningStore;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{ArchonWorktree, RepoId};
use tokio::sync::oneshot;
use tokio::task::LocalSet;

use super::{ApprovalWriter, CONSUMER, write_all};

struct QuietLog;

impl DaemonLog for QuietLog {
    fn record(&self, _event: &DaemonEvent<'_>) -> Result<()> {
        Ok(())
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }
}

fn worktree(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("egregore-approvals-{label}-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(dir.join(".github")).expect("worktree");
    fs::write(dir.join(".github/ci.yml"), "on: push\n").expect("ci");
    dir
}

/// Returns ldthmrgp's terminal, labelled with `worktree` as the daemon launches it.
fn servitor_in(worktree: &Path) -> TerminalInfo {
    TerminalInfo {
        address: "t9".to_owned(),
        name: Some("ldthmrgp".to_owned()),
        cwd: worktree.to_path_buf(),
        status_state: "idle".to_owned(),
        labels: BTreeMap::from([
            (HARNESS_LABEL.to_owned(), "claude".to_owned()),
            (WORKTREE_LABEL.to_owned(), worktree.display().to_string()),
        ]),
        activity: TerminalActivity::default(),
    }
}

/// Posts ldthmrgp's request to change `.github/ci.yml` from `before` to `after`.
async fn request(store: &StoreHandle, before: &str, after: &str) -> ThreadDetail {
    request_as(store, ("ldthmrgp", AuthorRole::Servitor), None, before, after).await
}

/// Posts the request that `author` makes from the worktree carrying `fingerprint`, as [`request`] does.
async fn request_as(
    store: &StoreHandle,
    (author, role): (&str, AuthorRole),
    fingerprint: Option<&str>,
    before: &str,
    after: &str,
) -> ThreadDetail {
    let change = FileChange { before: Some(before.to_owned()), after: after.to_owned() };
    let file =
        RequestedFile { path: ".github/ci.yml".to_owned(), reason: "run on PRs".to_owned(), change: Some(change) };
    store
        .post_thread(NewThread {
            tags: Vec::new(),
            id: None,
            board_id: BoardId::parse("general").expect("board id"),
            author_id: author.to_owned(),
            author_role: role,
            title: "Run CI on pull requests".to_owned(),
            body: String::new(),
            urgency: Urgency::Normal,
            parent_ref: None,
            attachments: vec![NewAttachment {
                id: None,
                payload: AttachmentPayload::FileRequest {
                    files: vec![file],
                    fingerprint: fingerprint.map(str::to_owned),
                },
            }],
            created_at: 100,
        })
        .await
        .expect("post")
}

/// Records the operator's `verdict` on `thread`, runs the writer until it has handled it, and returns the thread's
/// replies by author.
async fn resolve(store: &StoreHandle, thread: &ThreadDetail, verdict: VerdictKind, worktree: &Path) -> Vec<String> {
    resolve_beside(store, thread, verdict, worktree, Vec::new()).await
}

/// Resolves as [`resolve`] does on a machine whose archons own `archon_worktrees`.
async fn resolve_beside(
    store: &StoreHandle,
    thread: &ThreadDetail,
    verdict: VerdictKind,
    worktree: &Path,
    archon_worktrees: Vec<ArchonWorktree>,
) -> Vec<String> {
    let resolved = store
        .submit_verdict(NewVerdict {
            attachment_id: thread.attachments[0].id.clone(),
            actor_id: "xarillian".to_owned(),
            actor_role: AuthorRole::Operator,
            verdict,
            choice: None,
            note: String::new(),
            message_id: None,
            resolved_at: 200,
        })
        .await
        .expect("verdict");
    let terminals = vec![servitor_in(worktree)];
    let writer = ApprovalWriter::new(
        store.clone(),
        Arc::new(move || Ok(terminals.clone())),
        Arc::new(move || Ok(archon_worktrees.clone())),
        Arc::new(QuietLog),
    );
    let (stop, stopped) = oneshot::channel();
    let task = tokio::task::spawn_local(writer.run(stopped));
    for _ in 0..200 {
        if store.subscription_checkpoint(CONSUMER.to_owned()).await.expect("checkpoint") == Cursor::after(resolved.seq)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    stop.send(()).expect("writer still running");
    task.await.expect("writer task");
    let detail = store.get_thread(thread.summary.id.clone()).await.expect("thread").expect("exists");
    detail.messages.iter().map(|message| format!("{}: {}", message.author_id, message.body)).collect()
}

#[tokio::test]
async fn approving_a_file_request_writes_exactly_the_approved_file() {
    // Setup
    let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
    let dir = worktree("approve");

    // Execute
    let replies = LocalSet::new()
        .run_until(async {
            let thread = request(&store, "on: push\n", "on: [push, pull_request]\n").await;
            resolve(&store, &thread, VerdictKind::Approve, &dir).await
        })
        .await;

    // Assert
    assert_eq!(fs::read_to_string(dir.join(".github/ci.yml")).expect("ci"), "on: [push, pull_request]\n");
    assert_eq!(replies, ["egregore: Wrote the approved `.github/ci.yml`."]);
    drop(fs::remove_dir_all(&dir));
}

#[tokio::test]
async fn a_file_that_changed_since_the_request_is_left_as_it_is() {
    // Setup
    let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
    let dir = worktree("stale");

    // Execute
    let replies = LocalSet::new()
        .run_until(async {
            let thread = request(&store, "on: workflow_dispatch\n", "on: [push, pull_request]\n").await;
            resolve(&store, &thread, VerdictKind::Approve, &dir).await
        })
        .await;

    // Assert
    assert_eq!(fs::read_to_string(dir.join(".github/ci.yml")).expect("ci"), "on: push\n");
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert!(
        replies[0].starts_with("egregore: Nothing was written: `.github/ci.yml` changed since the request"),
        "{}",
        replies[0]
    );
    drop(fs::remove_dir_all(&dir));
}

#[tokio::test]
async fn a_refused_request_writes_nothing() {
    // Setup
    let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
    let dir = worktree("refuse");

    // Execute
    let replies = LocalSet::new()
        .run_until(async {
            let thread = request(&store, "on: push\n", "on: [push, pull_request]\n").await;
            resolve(&store, &thread, VerdictKind::Refuse, &dir).await
        })
        .await;

    // Assert
    assert_eq!(fs::read_to_string(dir.join(".github/ci.yml")).expect("ci"), "on: push\n");
    assert!(replies.is_empty(), "{replies:?}");
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_write_that_fails_after_an_earlier_one_landed_says_which_was_written() {
    // Setup
    let dir = worktree("partial");
    let new_file = |after: &str| RequestedFile {
        path: "new.txt".to_owned(),
        reason: "add it".to_owned(),
        change: Some(FileChange { before: None, after: after.to_owned() }),
    };

    // Execute
    let answer = write_all(&dir, &[new_file("first\n"), new_file("second\n")]).expect("checked");

    // Assert
    assert_eq!(
        answer,
        "Wrote the approved `new.txt`.\nDid not write `new.txt`, because `new.txt` changed since the request."
    );
    drop(fs::remove_dir_all(&dir));
}

fn owned_by(archon: &str, path: &Path, fingerprint: &str) -> ArchonWorktree {
    ArchonWorktree {
        repo: RepoId::parse("acme/app").expect("repo"),
        branch: format!("fix/{fingerprint}"),
        archon: archon.to_owned(),
        path: path.to_path_buf(),
        fingerprint: Fingerprint::parse(fingerprint).expect("fingerprint"),
    }
}

#[tokio::test]
async fn an_archons_approved_file_goes_into_its_own_worktree_with_the_requests_fingerprint_and_nowhere_else() {
    // Setup
    let (first, second, other) = (worktree("herald-1"), worktree("herald-2"), worktree("gardener"));
    let owned = vec![
        owned_by("herald", &first, "first-aaaaaa"),
        owned_by("herald", &second, "scnd-aaaaaa"),
        owned_by("gardener", &other, "grdnr-aaaaaa"),
    ];
    let mut answers = Vec::new();

    // Execute
    for fingerprint in [Some("scnd-aaaaaa"), Some("grdnr-aaaaaa"), None] {
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let answered = LocalSet::new()
            .run_until(async {
                let herald = ("herald", AuthorRole::Archon);
                let thread = request_as(&store, herald, fingerprint, "on: push\n", "on: pull_request\n").await;
                resolve_beside(&store, &thread, VerdictKind::Approve, &first, owned.clone()).await
            })
            .await;
        answers.extend(answered);
    }

    // Assert
    let ci = |dir: &Path| fs::read_to_string(dir.join(".github/ci.yml")).expect("ci");
    assert_eq!([ci(&first), ci(&second), ci(&other)], ["on: push\n", "on: pull_request\n", "on: push\n"]);
    assert_eq!(answers.len(), 3, "{answers:?}");
    assert_eq!(answers[0], "egregore: Wrote the approved `.github/ci.yml`.");
    assert!(answers[1..].iter().all(|answer| answer.starts_with("egregore: Nothing was written")), "{answers:?}");
    for dir in [first, second, other] {
        drop(fs::remove_dir_all(dir));
    }
}
