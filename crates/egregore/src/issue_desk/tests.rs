use std::collections::BTreeMap;
use std::fs;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use capnp::capability::Rc;
use egregore_contracts::divining_capnp as dc;
use egregore_contracts::{
    HARNESS_LABEL, MODEL_LABEL, REPO_LABEL, STAGE_LABEL, TerminalActivity, TerminalInfo, WORKTREE_LABEL,
};
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::stall::{LabelledAgent, Work};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{AgentStage, ISSUE_LABEL, IssueId, RepoId};
use egregore_test_support::temp_socket_dir;
use tokio::task::LocalSet;

use super::{AskedIssue, Assignment, ask_daemon, ask_within, stop_asked};
use crate::issue_command::{IssueCheckout, IssueRequest};

fn terminal(name: &str, labels: &[(&str, &str)]) -> TerminalInfo {
    TerminalInfo {
        address: format!("t-{name}"),
        name: Some(name.to_owned()),
        cwd: PathBuf::from("/elsewhere"),
        status_state: "working".to_owned(),
        labels: labels.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect::<BTreeMap<_, _>>(),
        activity: TerminalActivity::default(),
    }
}

const SPEC_AGENT: [(&str, &str); 6] = [
    (HARNESS_LABEL, "claude"),
    (REPO_LABEL, "acme/app"),
    (STAGE_LABEL, "spec"),
    (ISSUE_LABEL, "#7"),
    (WORKTREE_LABEL, "/wt/issue-7"),
    (MODEL_LABEL, "opus"),
];

fn assigned(work: Work) -> Assignment {
    Assignment {
        agent: LabelledAgent {
            terminal: "t-ldthmrgp".to_owned(),
            repo: RepoId::parse("acme/app").expect("repo"),
            harness: "claude".to_owned(),
            stage: AgentStage::Spec,
            work,
        },
        worktree: PathBuf::from("/wt/issue-7"),
        model: Some("opus".to_owned()),
    }
}

fn on_issue(issue: &str) -> Assignment {
    assigned(Work::Issue(issue.to_owned()))
}

fn checkout(repo: &str, manifest: &str) -> IssueCheckout {
    IssueCheckout {
        root: PathBuf::from("/wt/issue-7"),
        repo: RepoId::parse(repo).expect("repo"),
        config: ProjectConfig::parse(manifest).expect("manifest"),
    }
}

fn asked(repo: &str, issue: &str) -> AskedIssue {
    AskedIssue { repo: repo.to_owned(), issue: issue.to_owned() }
}

/// Returns why the servitor `assignment` describes may not work on `issue` of `repo`.
fn refusal(assignment: &Assignment, repo: &str, issue: &str) -> String {
    let refused = assignment.authorize(&checkout("acme/app", ""), &asked(repo, issue));
    refused.expect_err("refused").to_string()
}

fn block() -> IssueRequest {
    IssueRequest::BlockSpec("why".to_owned())
}

#[test]
fn an_assignment_comes_from_the_labels_of_the_agents_own_terminal() {
    // Setup
    let mut other = SPEC_AGENT;
    other[3].1 = "#8";
    let terminals = [terminal("qrstvwxz", &other), terminal("ldthmrgp", &SPEC_AGENT)];

    // Execute
    let found = Assignment::find("ldthmrgp", &terminals);

    // Assert
    assert_eq!(found.expect("assignment"), on_issue("#7"));
}

#[test]
fn a_missing_terminal_or_label_leaves_no_assignment() {
    // Setup
    let no_worktree = terminal("ldthmrgp", &SPEC_AGENT[..4]);
    let no_repo = terminal("ldthmrgp", &[SPEC_AGENT[0], SPEC_AGENT[2], SPEC_AGENT[3], SPEC_AGENT[4]]);

    // Execute
    let gone = Assignment::find("ldthmrgp", &[]);
    let unlabelled = [no_worktree, no_repo].map(|terminal| Assignment::find("ldthmrgp", &[terminal]));

    // Assert
    assert!(gone.is_err_and(|err| err.to_string().contains("ldthmrgp is no longer running")));
    for refused in unlabelled {
        assert!(refused.is_err_and(|err| err.to_string().contains("lacks the labels")));
    }
}

#[test]
fn a_servitor_may_name_its_own_issue_in_any_form_the_tracker_reads() {
    // Setup
    let github = checkout("acme/app", "");
    let linear = checkout("acme/app", "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n");

    // Execute
    let numbers = ["7", "#7"].map(|issue| on_issue("#7").authorize(&github, &asked("acme/app", issue)));
    let lower_case = on_issue("OPS-7").authorize(&linear, &asked("acme/app", "ops-7"));

    // Assert
    for issue in numbers {
        assert_eq!(issue.expect("its own issue"), IssueId::GitHub(7));
    }
    assert_eq!(lower_case.expect("its own issue"), IssueId::Linear("OPS-7".to_owned()));
}

#[test]
fn any_other_issue_is_refused_naming_both() {
    // Setup
    let repair = assigned(Work::PullRequest(47));

    // Execute
    let other_issue = refusal(&on_issue("#7"), "acme/app", "8");
    let other_repo = refusal(&on_issue("#7"), "acme/other", "7");
    let other_tracker = refusal(&on_issue("#7"), "acme/app", "OPS-7");
    let no_issue = refusal(&repair, "acme/app", "47");

    // Assert
    assert!(other_issue.contains("launched for acme/app #7, not acme/app #8"), "{other_issue}");
    assert!(other_repo.contains("launched for acme/app #7, not acme/other #7"), "{other_repo}");
    assert!(other_tracker.contains("launched for acme/app #7, not acme/app OPS-7"), "{other_tracker}");
    assert!(no_issue.contains("launched for acme/app pull request #47, not acme/app #47"), "{no_issue}");
}

#[test]
fn a_worktree_of_another_repository_is_refused() {
    // Setup
    let moved = checkout("acme/other", "");

    // Execute
    let refused = on_issue("#7").authorize(&moved, &asked("acme/app", "7"));

    // Assert
    assert!(refused.is_err_and(|err| err.to_string().contains("its worktree belongs to acme/other")));
}

/// Asks a daemon at `socket` that has `limit` to answer.
fn ask(limit: Duration, socket: &Path) -> Result<String> {
    ask_within(limit, socket, &asked("acme/app", "7"), &block())
}

#[test]
fn a_daemon_that_never_answers_or_hangs_up_may_still_have_run_the_command() {
    // Setup
    let dir = temp_socket_dir("desk-mute");
    fs::create_dir_all(&dir).expect("dir");
    let (mute, dropped) = (dir.join("mute.sock"), dir.join("dropped.sock"));
    let _never_accepts = UnixListener::bind(&mute).expect("bind");
    let listener = UnixListener::bind(&dropped).expect("bind");
    let hangs_up = thread::spawn(move || drop(listener.accept()));

    // Execute
    let timed_out = ask(Duration::from_millis(50), &mute);
    let hung_up = ask(Duration::from_secs(20), &dropped);
    hangs_up.join().expect("listener");

    // Assert
    for refused in [timed_out, hung_up] {
        let message = refused.expect_err("no answer").to_string();
        assert!(message.contains("may still have taken effect"), "{message}");
        assert!(message.contains("EGREGORE_BOARD_SOCKET"), "{message}");
    }
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_ledger_is_refused_before_anything_else() {
    // Execute
    let refused = ask_daemon(Path::new("/none.sock"), Path::new("/none"), "7", Some(Path::new("/l.db")), &block());

    // Assert
    assert!(refused.is_err_and(|err| err.to_string().contains("--ledger")));
}

/// A board that answers each request for an issue desk with the error this makes.
struct NoDesk(fn(String) -> capnp::Error);

impl dc::divining_service::Server for NoDesk {
    async fn issue_desk(
        self: Rc<Self>,
        _params: dc::divining_service::IssueDeskParams,
        _results: dc::divining_service::IssueDeskResults,
    ) -> capnp::Result<()> {
        Err((self.0)("no desk".to_owned()))
    }
}

#[tokio::test]
async fn a_refused_desk_says_no_stop_was_asked_and_any_other_failure_is_an_error() {
    // Setup
    let refusing: dc::divining_service::Client = capnp_rpc::new_client(NoDesk(capnp::Error::failed));
    let lost: dc::divining_service::Client = capnp_rpc::new_client(NoDesk(capnp::Error::disconnected));

    // Execute
    let (refused, failed) =
        LocalSet::new().run_until(async { (stop_asked(&refusing).await, stop_asked(&lost).await) }).await;

    // Assert
    assert!(matches!(refused, Ok(false)), "{refused:?}");
    assert!(failed.is_err(), "{failed:?}");
}
