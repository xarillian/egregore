//! `egregore spec submit` and `egregore issue resolve` run as a sandboxed servitor runs them: with an empty home and
//! only its board socket. A real daemon records each result in its own database.

use std::fs;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use egregore_client::{rpc_save_spec, rpc_submit_verdict};
use egregore_contracts::{SpecReview, divining_capnp as dc};
use egregore_divining_domain::{
    AttachmentId, AttachmentPayload, AuthorRole, BoardId, NewAttachment, NewSpec, NewThread, NewVerdict, SpecRecord,
    Urgency, VerdictKind,
};
use egregore_divining_store::DiviningStore;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon::work_state::WaitsOn;
use egregore_factory_rules::ports::{IssueId, RepoId, StateStore as _, WaitObservation};
use egregore_ipc::rpc::connect_uds;
use egregore_test_support::git::git_as_author;
use egregore_test_support::temp_socket_dir;
use tokio::task::LocalSet;

use crate::support::factory::{AGENT, Factory, TestResult, add_checkout, servitor, text};

const SUBMIT: [&str; 5] = ["spec", "submit", "7", "--file", "../sandbox/text.md"];
const RESOLVE: [&str; 5] = ["issue", "resolve", "7", "--file", "../sandbox/text.md"];

#[test]
fn a_submitted_spec_reaches_the_daemons_database_and_the_pending_list() -> TestResult {
    // Setup
    let factory = Factory::start("submit")?;
    let wait = WaitObservation {
        work: "#7".to_owned(),
        condition: "spec_with_aeon".to_owned(),
        waits_on: WaitsOn::Aeon,
        reason: "it waits for review".to_owned(),
        until: None,
    };
    SqliteLedger::open(&factory.db())?.observe_waits(&RepoId::parse("acme/app")?, &[wait], 10)?;
    let origin_main = git_as_author(&factory.root.join("app"), &["rev-parse", "origin/main"])?;

    // Execute
    let submitted = factory.servitor("wt", &SUBMIT)?;
    let config = factory.root.join("config.toml").display().to_string();
    let pending = factory.operator(&["spec", "pending", "--config", &config])?;
    let changes = factory.operator(&["state", "SELECT subject, field, new FROM changes"])?;

    // Assert
    assert!(submitted.status.success(), "{}", text(&submitted));
    assert_eq!(text(&submitted), "Stop here: an implementing agent takes #7 over once the spec is approved.\n");
    let spec = factory.latest_spec("#7")?.ok_or("no spec stored")?;
    assert_eq!((spec.body.as_str(), spec.commit_sha), ("1. Add `--flag`.", origin_main));
    assert!(text(&pending).contains("acme/app #7 (episode 0"), "{}", text(&pending));
    assert!(text(&changes).contains("#7\tspec\t"), "{}", text(&changes));
    Ok(())
}

#[test]
fn a_paused_daemon_records_the_agents_it_observes() -> TestResult {
    // Setup
    let factory = Factory::start("observe")?;
    let observed = format!("#7/{AGENT}");
    let until = Instant::now() + Duration::from_secs(30);

    // Execute
    let mut changes = String::new();
    while !changes.contains(&observed) && Instant::now() < until {
        thread::sleep(Duration::from_millis(100));
        changes = text(&factory.operator(&["state", "SELECT subject, field, new FROM changes"])?);
    }

    // Assert
    assert!(changes.contains(&observed), "{changes}");
    Ok(())
}

#[test]
fn a_blocked_spec_sends_the_issue_back_with_the_signed_reason() -> TestResult {
    // Setup
    let factory = Factory::start("block")?;
    for (checkout, text) in [("app", "{{model}} on {{work}}"), ("wt", "From an unmerged branch.")] {
        let templates = factory.root.join(checkout).join(".agents/templates");
        fs::create_dir_all(&templates)?;
        fs::write(templates.join("comment-signature.md"), text)?;
    }

    // Execute
    let blocked = factory.servitor("wt", &["spec", "submit", "7", "--blocked", "The flag has no name."])?;

    // Assert
    assert!(blocked.status.success(), "{}", text(&blocked));
    assert_eq!(text(&blocked), "Stop here: #7 waits for the operator.\n");
    let writes = factory.writes();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(writes[0].body.contains("egregore:under-specified"), "{writes:?}");
    assert!(writes[1].path.ends_with("/issues/7/notes"), "{writes:?}");
    assert!(writes[1].body.contains("The flag has no name."), "{writes:?}");
    let signed = r"opus on issue-7\n\n<!-- egregore:agent issue-7 -->";
    assert!(writes[1].body.contains(signed), "{writes:?}");
    assert!(factory.latest_spec("#7")?.is_none());
    Ok(())
}

#[test]
fn a_blocked_spec_carries_the_shipped_signature_when_the_projects_cannot_be_read() -> TestResult {
    // Setup
    let factory = Factory::start("block-unreadable")?;
    fs::create_dir_all(factory.root.join("app/.agents/templates/comment-signature.md"))?;

    // Execute
    let blocked = factory.servitor("wt", &["spec", "submit", "7", "--blocked", "The flag has no name."])?;

    // Assert
    assert!(blocked.status.success(), "{}", text(&blocked));
    let signed = r"Written by opus.\n\n<!-- egregore:agent issue-7 -->";
    assert!(factory.writes().iter().any(|write| write.body.contains(signed)), "{:?}", factory.writes());
    Ok(())
}

#[test]
fn a_resolved_issue_is_closed_and_recorded_with_the_worktrees_branch() -> TestResult {
    // Setup
    let factory = Factory::start("resolve")?;

    // Execute
    let resolved = factory.servitor("wt", &RESOLVE)?;

    // Assert
    assert!(resolved.status.success(), "{}", text(&resolved));
    assert_eq!(text(&resolved), "Stop here: #7 is closed as already solved.\n");
    let writes = factory.writes();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(writes[0].body.contains("1. Add `--flag`."), "{writes:?}");
    assert!(writes[1].body.contains("\"close\""), "{writes:?}");
    let resolution = factory.resolution()?.ok_or("no resolution recorded")?;
    assert_eq!((resolution.issue, resolution.episode), (IssueId::GitLab(7), 0));
    Ok(())
}

#[test]
fn a_worktree_on_a_branch_of_other_work_resolves_nothing() -> TestResult {
    // Setup
    let factory = Factory::start("branch")?;
    let app = factory.root.join("app");
    git_as_author(&app, &["branch", "egregore/issue-8"])?;
    git_as_author(&app, &["worktree", "add", "--quiet", "-b", "someone/else", "../wt-else"])?;

    // Execute
    let mut outputs = Vec::new();
    for branch in ["egregore/issue-8", "someone/else"] {
        git_as_author(&factory.root.join("wt"), &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")])?;
        outputs.push((branch, factory.servitor("wt", &RESOLVE)?));
    }

    // Assert
    for (branch, output) in outputs {
        let said = text(&output);
        assert!(!output.status.success() && said.contains(&format!("on `{branch}`, which belongs to")), "{said}");
    }
    assert_eq!(factory.writes(), []);
    Ok(())
}

#[test]
fn another_issue_and_a_chosen_ledger_are_refused_and_change_nothing() -> TestResult {
    // Setup
    let factory = Factory::start("refuse")?;
    let mut other_issue = [SUBMIT, RESOLVE];
    for args in &mut other_issue {
        args[2] = "8";
    }

    // Execute
    let other_issue = other_issue.map(|args| factory.servitor("wt", &args));
    let other_repo = [SUBMIT, RESOLVE].map(|args| factory.servitor("other", &args));
    let chosen = [SUBMIT, RESOLVE].map(|args| factory.servitor("wt", &[&args[..], &["--ledger", "own.db"]].concat()));

    // Assert
    let cases = [
        (other_issue, "launched for acme/app #7, not acme/app #8"),
        (other_repo, "launched for acme/app #7, not acme/other #7"),
        (chosen, "--ledger does not work with EGREGORE_BOARD_SOCKET set"),
    ];
    for (outputs, why) in cases {
        for output in outputs {
            let output = output?;
            assert!(!output.status.success() && text(&output).contains(why), "{}", text(&output));
        }
    }
    assert!(!factory.root.join("wt/own.db").exists());
    assert_eq!(factory.writes(), [], "the tracker was told nothing");
    assert!(factory.latest_spec("#7")?.is_none() && factory.latest_spec("#8")?.is_none());
    assert!(factory.resolution()?.is_none());
    Ok(())
}

/// Returns the board thread that puts `spec` before the operator.
fn spec_thread(spec: &SpecRecord) -> TestResult<NewThread> {
    let SpecRecord { id, repo, issue, episode, revision, commit_sha, .. } = spec.clone();
    let spec_path = String::new();
    let payload = AttachmentPayload::SpecDraft { repo, issue, episode, spec_id: id, revision, spec_path, commit_sha };
    Ok(NewThread {
        id: None,
        board_id: BoardId::parse("acme-app")?,
        author_id: "factory".to_owned(),
        author_role: AuthorRole::Factory,
        title: "Spec for acme/app #7".to_owned(),
        body: String::new(),
        urgency: Urgency::Blocking,
        parent_ref: None,
        tags: Vec::new(),
        attachments: vec![NewAttachment { id: None, payload }],
        created_at: 5,
    })
}

/// Tries each way to approve or replace a spec that the board socket could offer, and returns the calls it granted.
fn grants_beyond_a_servitor(socket: &Path, attachment: AttachmentId) -> TestResult<Vec<&'static str>> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    LocalSet::new().block_on(&runtime, async {
        let (service, task) = connect_uds::<dc::divining_service::Client>(socket).await?;
        let verdict = NewVerdict::by_operator(attachment, VerdictKind::Approve, 10);
        let spec = NewSpec {
            repo: "acme/app".to_owned(),
            issue: "#7".to_owned(),
            episode: 0,
            commit_sha: "abc".to_owned(),
            author_id: AGENT.to_owned(),
            body: "Replaced".to_owned(),
            created_at: 10,
        };
        let granted = [
            ("saveSpec", rpc_save_spec(&service, &spec).await.is_ok()),
            ("submitVerdict", rpc_submit_verdict(&service, &verdict).await.is_ok()),
            ("feedViewer", service.feed_viewer_request().send().promise.await.is_ok()),
        ];
        task.abort();
        Ok(granted.into_iter().filter_map(|(call, ok)| ok.then_some(call)).collect())
    })
}

#[test]
fn a_servitor_can_neither_approve_a_spec_nor_replace_an_approved_one() -> TestResult {
    // Setup
    let factory = Factory::start("approve")?;
    let submitted = factory.servitor("wt", &SUBMIT)?;
    let store = DiviningStore::open(&factory.db())?;
    let spec = store.latest_spec("acme/app", "#7", None)?.ok_or("no spec stored")?;
    let draft = store.post_thread(&spec_thread(&spec)?)?.attachments.into_iter().next().ok_or("no draft")?.id;

    // Execute
    let granted = grants_beyond_a_servitor(&factory.socket(), draft.clone())?;
    let review = store.spec_review(&spec.id)?;
    fs::write(factory.root.join("sandbox/text.md"), "2. Something else.\n")?;
    let while_waiting = factory.servitor("wt", &SUBMIT)?;
    store.submit_verdict(&NewVerdict::by_operator(draft, VerdictKind::Approve, 10))?;
    let once_approved = factory.servitor("wt", &SUBMIT)?;

    // Assert
    assert!(submitted.status.success(), "{}", text(&submitted));
    assert_eq!(granted, Vec::<&str>::new());
    assert_eq!(review, SpecReview::WithOperator, "no call through the socket recorded a verdict");
    for (output, why) in [(while_waiting, "waits for the operator"), (once_approved, "already approved")] {
        assert!(!output.status.success() && text(&output).contains(why), "{}", text(&output));
    }
    assert_eq!(factory.latest_spec("#7")?.map(|spec| spec.body).as_deref(), Some("1. Add `--flag`."));
    Ok(())
}

#[test]
fn a_servitor_submits_a_new_revision_of_a_denied_spec() -> TestResult {
    // Setup
    let factory = Factory::start("deny")?;
    let submitted = factory.servitor("wt", &SUBMIT)?;
    let denied = factory.operator(&["spec", "review", "7", "--deny", "Too broad."])?;
    fs::write(factory.root.join("sandbox/text.md"), "2. Something else.\n")?;

    // Execute
    let revised = factory.servitor("wt", &SUBMIT)?;

    // Assert
    for output in [submitted, denied, revised] {
        assert!(output.status.success(), "{}", text(&output));
    }
    let spec = factory.latest_spec("#7")?.ok_or("no spec stored")?;
    assert_eq!((spec.revision, spec.body.as_str()), (2, "2. Something else."));
    Ok(())
}

#[test]
fn without_a_daemon_both_commands_fail_and_open_no_database() -> TestResult {
    // Setup
    let root = temp_socket_dir("no-daemon");
    fs::create_dir_all(root.join("sandbox"))?;
    fs::write(root.join("sandbox/text.md"), "1. Add `--flag`.\n")?;
    add_checkout(&root.join("app"), "app", "http://127.0.0.1:9")?;
    let (absent, stale) = (root.join("absent.sock"), root.join("stale.sock"));
    drop(UnixListener::bind(&stale)?);

    // Execute
    let mut outputs = Vec::new();
    for socket in [&absent, &stale] {
        for args in [SUBMIT, RESOLVE] {
            outputs.push(servitor(&root, &root.join("app"), socket, &args)?);
        }
    }

    // Assert
    for output in outputs {
        let said = text(&output);
        assert!(!output.status.success(), "{said}");
        assert!(said.contains("no daemon answers at") && said.contains("EGREGORE_BOARD_SOCKET"), "{said}");
    }
    drop(fs::remove_dir_all(&root));
    Ok(())
}
