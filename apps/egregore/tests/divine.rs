//! What `egregore divine` prints and stores as the aeon asks, the operator rules, and both read the result.

mod isolated;

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use egregore_contracts::rank_weights::RankWeights;
use egregore_divining_domain::{NewSpec, Seq};
use egregore_divining_store::DiviningStore;
use serde_json::Value;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// A scratch home with its own database and a checkout of acme/app on issue #42's branch, removed on drop.
struct Desk(PathBuf);

impl Desk {
    fn new(name: &str) -> TestResult<Self> {
        let home = std::env::temp_dir().join(format!("egregore-divine-{name}-{}", std::process::id()));
        if home.exists() {
            fs::remove_dir_all(&home)?;
        }
        let checkout = home.join("app");
        fs::create_dir_all(checkout.join(".agents"))?;
        fs::write(checkout.join(".agents/egregore.toml"), "default_branch = \"main\"\n")?;
        let steps: [&[&str]; 3] = [
            &["init", "--quiet", "--initial-branch=egregore/issue-42"],
            &["remote", "add", "origin", "https://github.com/acme/app.git"],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "base",
            ],
        ];
        for args in steps {
            assert!(Command::new("git").args(args).current_dir(&checkout).status()?.success(), "git {args:?}");
        }
        Ok(Self(home))
    }

    fn checkout(&self) -> PathBuf {
        self.0.join("app")
    }

    fn store(&self) -> TestResult<DiviningStore> {
        Ok(DiviningStore::open(&self.0.join("egregore.db"))?)
    }

    fn run(&self, args: &[&str]) -> TestResult<Output> {
        let mut command = isolated::egregore(&self.0);
        command.arg("divine").args(args).arg("--db").arg(self.0.join("egregore.db")).current_dir(self.checkout());
        Ok(command.output()?)
    }

    /// Returns what a command that succeeds prints, without its last line break.
    fn divine(&self, args: &[&str]) -> TestResult<String> {
        let output = self.run(args)?;
        if !output.status.success() {
            return Err(format!("{args:?}: {}", String::from_utf8_lossy(&output.stderr)).into());
        }
        Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
    }

    fn json(&self, args: &[&str]) -> TestResult<Value> {
        Ok(serde_json::from_str(&self.divine(&[args, &["--format", "json"]].concat())?)?)
    }

    /// Returns the identifier of the first attachment on `thread`.
    fn attachment(&self, thread: &str) -> TestResult<String> {
        let shown = self.json(&["show", thread])?;
        Ok(shown["attachments"][0]["id"].as_str().ok_or("the thread has no attachment")?.to_owned())
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

const POLL: [&str; 19] = [
    "post",
    "--author",
    "aeon",
    "--role",
    "aeon",
    "--urgency",
    "blocking",
    "--question",
    "Forks or clones?",
    "--why",
    "CI is red",
    "--option",
    "forks",
    "--option",
    "clones",
    "--tag",
    "ci",
    "--parent-ref",
    "acme/app#42",
];

#[test]
fn a_poll_leaves_the_open_list_once_the_operator_chooses() -> TestResult {
    // Setup
    let desk = Desk::new("poll")?;
    let thread = desk.divine(&POLL)?;
    let poll = desk.attachment(&thread)?;
    let open = desk.divine(&["list"])?;

    // Execute
    let ruled = desk.divine(&[
        "verdict",
        &poll,
        "--verdict",
        "choice",
        "--choice",
        "forks",
        "--note",
        "Cheaper.",
        "--actor",
        "xarillian",
    ])?;

    // Assert
    assert_eq!(open, format!("{thread} [general|open] (blocking) Forks or clones? (replies=0, open_att=1) #ci"));
    assert!(ruled.starts_with(&format!("Recorded choice on {poll} (seq ")), "{ruled}");
    assert_eq!(desk.divine(&["list"])?, "No threads or questions.");
    assert!(desk.divine(&["list", "--all"])?.contains("[general|resolved]"));
    let shown = desk.divine(&["show", &thread])?;
    assert!(shown.contains("Author: aeon (aeon)\nTags: #ci\nRef: acme/app#42\nAttachment "), "{shown}");
    assert!(shown.ends_with("  Verdict: choice forks by xarillian (Cheaper.)"), "{shown}");
    Ok(())
}

#[test]
fn a_thread_shows_only_the_parts_it_has() -> TestResult {
    // Setup
    let desk = Desk::new("parts")?;
    let bare = desk.divine(&["post", "--title", "CI flakes", "--author", "aeon", "--role", "aeon"])?;
    let told = desk.divine(&["post", "--body", "Runner 3 is slow.", "--author", "aeon", "--role", "aeon"])?;

    // Execute
    let replied = desk.divine(&["reply", &bare, "Since when?", "--author", "xarillian"])?;

    // Assert
    assert_eq!(
        desk.divine(&["show", &bare])?,
        format!(
            "{bare} [general|open] (normal) CI flakes\nAuthor: aeon (aeon)\n\
             Reply {replied} by xarillian: Since when?"
        )
    );
    let note = desk.divine(&["show", &told])?;
    assert!(note.contains("(normal) Note\n") && note.contains("\nBody: Runner 3 is slow.\nAttachment "), "{note}");
    Ok(())
}

#[test]
fn a_note_that_has_only_a_context_is_still_put_to_the_operator() -> TestResult {
    // Setup
    let desk = Desk::new("context")?;

    // Execute
    let thread = desk.divine(&["post", "--title", "CI flakes", "--context", "Runner 3 is slow."])?;

    // Assert
    let shown = desk.json(&["show", &thread])?;
    let note: Value = serde_json::from_str(shown["attachments"][0]["payload_json"].as_str().ok_or("no payload")?)?;
    assert_eq!((note["text"].as_str(), note["context"].as_str()), (Some("CI flakes"), Some("Runner 3 is slow.")));
    Ok(())
}

#[test]
fn a_question_waits_on_the_aeon_then_the_operator_and_the_verdict_answers_it() -> TestResult {
    // Setup
    let desk = Desk::new("question")?;
    let question = desk.divine(&["ask", "Which store holds it?", "--why", "Both fit."])?;
    let with_aeon = desk.divine(&["list"])?;

    // Execute
    let thread = desk.divine(&[
        "post",
        "--question",
        "Which store?",
        "--option",
        "ledger",
        "--option",
        "divining",
        "--for",
        &question,
    ])?;
    let with_operator = desk.divine(&["show", &question])?;
    desk.divine(&["verdict", &desk.attachment(&thread)?, "--verdict", "choice", "--choice", "ledger"])?;

    // Assert
    assert!(with_aeon.starts_with(&format!("{question} [with the aeon] ")), "{with_aeon}");
    assert!(with_aeon.ends_with(" #42: Which store holds it?"), "{with_aeon}");
    assert!(with_operator.starts_with(&format!("{question} [with the operator] ")), "{with_operator}");
    assert!(with_operator.contains(" on acme/app #42\nWhy: Both fit.\n"), "{with_operator}");
    assert!(with_operator.ends_with(&format!("Thread: {thread}")), "{with_operator}");
    let answered = desk.divine(&["show", &question])?;
    assert!(answered.contains("[answered]") && answered.ends_with(": ledger"), "{answered}");
    Ok(())
}

#[test]
fn a_reply_answers_its_own_question_and_leaves_the_others_open() -> TestResult {
    // Setup
    let desk = Desk::new("reply")?;
    let first = desk.divine(&["ask", "Forks or clones?", "--why", "Both fit."])?;
    let second = desk.divine(&["ask", "Which store?", "--why", "Both fit."])?;

    // Execute
    let said = desk.divine(&["reply", &second, "The ledger.", "--author", "aeon"])?;

    // Assert
    assert!(said.starts_with(&format!("Answered {second} from ")), "{said}");
    let open = desk.json(&["list"])?;
    let all = desk.json(&["list", "--all"])?;
    assert_eq!(open["questions"].as_array().map(Vec::len), Some(1), "{open}");
    assert_eq!(open["questions"][0]["id"].as_str(), Some(first.as_str()), "{open}");
    assert_eq!(all["questions"].as_array().map(Vec::len), Some(2), "{all}");
    let shown = desk.json(&["show", &second])?;
    assert_eq!((shown["answer"].as_str(), shown["answered_by"].as_str()), (Some("The ledger."), Some("aeon")));
    let missing = desk.run(&["show", "q-99"])?;
    assert!(String::from_utf8_lossy(&missing.stderr).contains("question `q-99` was not found"), "{missing:?}");
    Ok(())
}

#[test]
fn a_tag_or_a_board_narrows_the_list_to_its_threads() -> TestResult {
    // Setup
    let desk = Desk::new("tags")?;
    let flaky = desk.divine(&["post", "--title", "CI flakes", "--author", "aeon"])?;
    let other = desk.divine(&["post", "--title", "Docs drift", "--author", "aeon", "--tag", "docs"])?;
    desk.divine(&["ask", "Which store?", "--why", "Both fit."])?;

    // Execute
    let tagged = desk.divine(&["tag", &flaky, "ci", "flaky", "--author", "aeon"])?;

    // Assert
    assert_eq!(tagged, format!("{flaky} #ci #flaky"));
    let by_tag = desk.divine(&["list", "--tag", "ci"])?;
    assert_eq!(by_tag, format!("{flaky} [general|open] (normal) CI flakes (replies=0, open_att=0) #ci #flaky"));
    let by_board = desk.divine(&["list", "--board", "general"])?;
    assert!(by_board.contains(&other) && !by_board.contains("Which store?"), "{by_board}");
    let ranked = desk.divine(&["list", "--ranked", "--tag", "ci"])?;
    assert!(ranked.starts_with(&format!("{flaky} [")) && ranked.ends_with("] [general|open] CI flakes"), "{ranked}");
    Ok(())
}

#[test]
fn a_search_finds_a_thread_by_a_word_in_it() -> TestResult {
    // Setup
    let desk = Desk::new("search")?;
    let flaky = desk.divine(&["post", "--title", "CI flakes"])?;
    desk.divine(&["post", "--title", "Docs drift"])?;

    // Execute
    let found = desk.divine(&["search", "flakes"])?;
    let nothing = desk.divine(&["search", "volcano"])?;

    // Assert
    assert!(found.starts_with(&flaky) && found.lines().count() == 1, "{found}");
    assert_eq!(nothing, "No threads.");
    Ok(())
}

#[test]
fn an_approval_shows_the_exact_change_and_refuses_files_it_cannot_read() -> TestResult {
    // Setup
    let desk = Desk::new("approval")?;
    let proposed = desk.0.join("Cargo.lock.new").display().to_string();
    fs::write(&proposed, "ureq 3\n")?;
    fs::write(desk.checkout().join("Cargo.lock"), "ureq 2\n")?;
    fs::create_dir(desk.checkout().join("src"))?;

    // Execute
    let thread = desk.divine(&["approval", "--file", "Cargo.lock", &proposed, "A CVE"])?;
    let of_a_directory = desk.run(&["approval", "--file", "src", &proposed, "A CVE"])?;
    let outside_git = isolated::egregore(&desk.0)
        .args(["divine", "approval", "--file", "Cargo.lock", &proposed, "A CVE", "--db"])
        .arg(desk.0.join("egregore.db"))
        .current_dir(&desk.0)
        .env("GIT_CEILING_DIRECTORIES", &desk.0)
        .output()?;

    // Assert
    let shown = desk.divine(&["show", &thread])?;
    assert!(shown.contains("  Cargo.lock: A CVE\n"), "{shown}");
    assert!(shown.contains("ureq 2") && shown.contains("ureq 3"), "{shown}");
    let refused = String::from_utf8_lossy(&of_a_directory.stderr);
    assert!(refused.contains("cannot read `src` in this worktree"), "{refused}");
    let misplaced = String::from_utf8_lossy(&outside_git.stderr);
    assert!(misplaced.contains("inside the git worktree that holds the files"), "{misplaced}");
    Ok(())
}

#[test]
fn a_recorded_outcome_is_settled_as_it_is_posted() -> TestResult {
    // Setup
    let desk = Desk::new("record")?;

    // Execute
    let thread = desk.divine(&["record", "--question", "Forks or clones?", "--answer", "Forks."])?;

    // Assert
    let shown = desk.json(&["show", &thread])?;
    assert_eq!(shown["summary"]["status"].as_str(), Some("resolved"), "{shown}");
    let ack = &shown["attachments"][0];
    assert_eq!((ack["verdict"].as_str(), ack["note"].as_str()), (Some("ack"), Some("Forks.")), "{shown}");
    Ok(())
}

#[test]
fn the_aeon_sends_an_issues_spec_to_the_operator_with_its_reason() -> TestResult {
    // Setup
    let desk = Desk::new("spec")?;
    desk.store()?.save_spec(&NewSpec {
        repo: "acme/app".to_owned(),
        issue: "#42".to_owned(),
        episode: 0,
        commit_sha: "abc123".to_owned(),
        author_id: "ldthmrgp".to_owned(),
        body: "1. Use forks.".to_owned(),
        created_at: 1,
    })?;

    // Execute
    let thread = desk.divine(&["post", "--spec", "42", "It changes the CLI.", "--author", "aeon", "--role", "aeon"])?;
    let unknown = desk.run(&["post", "--spec", "43", "It changes the CLI."])?;

    // Assert
    let shown = desk.divine(&["show", &thread])?;
    assert!(shown.contains("(blocking) Spec for acme/app #42, revision 1"), "{shown}");
    assert!(shown.contains("Body: It changes the CLI.\n\n1. Use forks."), "{shown}");
    let refused = String::from_utf8_lossy(&unknown.stderr);
    assert!(refused.contains("acme/app #43 has no submitted spec"), "{refused}");
    Ok(())
}

#[test]
fn a_weight_proposal_is_pending_until_the_operator_rules_on_it() -> TestResult {
    // Setup
    let desk = Desk::new("proposals")?;
    let none = desk.divine(&["proposals", "list"])?;
    let store = desk.store()?;
    let kept = store.propose_weights("oneironautics", &RankWeights::default(), "opens", Seq::new(3), 10)?;
    let dropped = store.propose_weights("oneironautics", &RankWeights::default(), "skips", Seq::new(4), 20)?;

    // Execute
    let approved = desk.divine(&["proposals", "approve", &kept.id])?;
    let pending = desk.divine(&["proposals", "list", "--pending"])?;
    let rejected = desk.divine(&["proposals", "reject", &dropped.id])?;

    // Assert
    assert_eq!(none, "No proposals.");
    assert_eq!(approved, format!("Proposal {} approved.", kept.id));
    assert_eq!(pending, format!("{} [pending] by oneironautics (seq 4) skips", dropped.id));
    assert_eq!(rejected, format!("Proposal {} rejected.", dropped.id));
    Ok(())
}

#[test]
fn migrating_an_empty_ledger_reports_that_nothing_moved() -> TestResult {
    // Setup
    let desk = Desk::new("migrate")?;
    drop(desk.store()?);
    let ledger = desk.0.join("egregore.db").display().to_string();

    // Execute
    let migrated = desk.divine(&["migrate", "--from", &ledger])?;

    // Assert
    assert_eq!(migrated, "Migrated 0 decisions (0 skipped), 0 spec reviews (0 skipped).");
    Ok(())
}
