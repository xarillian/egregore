//! How a pass hands a conflicting pull request to its agent once the guarded files are in its worktree.

use std::path::PathBuf;

use egregore_contracts::error::Error;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{Checkout, GuardedFiles, LedgerStore};

use crate::world::{Factory, TestResult};

const BRING: &str = "bring abc1234 into /worktrees/issue-42";

/// Opens a factory where an idle agent's pull request for #42 conflicts with `main`, and returns the agent's name.
fn conflicting() -> TestResult<(Factory, String)> {
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    let fingerprint = factory.herdr.fingerprint(&agent).ok_or("no fingerprint")?;
    factory.app.open_pull_request(7, 42);
    factory.app.conflict_all(&fingerprint.marker());
    factory.worktrees.hold(Checkout {
        path: PathBuf::from("/worktrees/issue-42"),
        branch: "egregore/issue-42".to_owned(),
        head: "abc1234".to_owned(),
        fingerprint: Some(fingerprint),
    });
    factory.herdr.turn(&agent, "idle");
    factory.worktrees.take_journal();
    Ok((factory, agent))
}

fn brought(paths: &[&str]) -> GuardedFiles {
    GuardedFiles::Brought(paths.iter().map(|path| (*path).to_owned()).collect())
}

#[test]
fn guarded_files_reach_the_worktree_before_its_agent_hears_of_the_conflict() -> TestResult {
    // Setup
    let (factory, agent) = conflicting()?;
    factory.worktrees.answer_guarded(Ok(brought(&[".agents/egregore.toml"])));

    // Execute
    factory.pass(1_060)?;

    // Assert
    assert_eq!(factory.worktrees.take_journal(), [BRING.to_owned(), format!("send t-{agent}")]);
    let line = factory.log.with("guarded files");
    assert!(line.iter().any(|line| line.contains(".agents/egregore.toml")), "{line:?}");
    Ok(())
}

#[test]
fn a_new_agent_starts_after_the_guarded_files_are_in_its_worktree() -> TestResult {
    // Setup
    let (factory, agent) = conflicting()?;
    factory.herdr.close(&agent);

    // Execute
    factory.pass(1_060)?;

    // Assert
    assert_eq!(factory.worktrees.take_journal(), [BRING, "launch repair"]);
    assert!(factory.log.with("guarded files").is_empty(), "nothing was brought, so nothing is logged");
    Ok(())
}

#[test]
fn an_agent_whose_sandbox_lacks_a_mount_is_replaced_on_the_next_pass() -> TestResult {
    // Setup
    let (factory, agent) = conflicting()?;
    factory.worktrees.answer_guarded(Ok(GuardedFiles::NeedsNewSandbox(vec!["new.toml".to_owned()])));

    // Execute
    factory.pass(1_060)?;
    let first = factory.worktrees.take_journal();
    factory.pass(1_120)?;
    let second = factory.worktrees.take_journal();

    // Assert
    assert_eq!(first, [BRING.to_owned(), format!("close t-{agent}")], "nothing is sent");
    assert_eq!(second, [BRING, "launch repair"]);
    assert!(factory.log.with("does not mount new.toml read-only").len() == 1);
    Ok(())
}

#[test]
fn a_hand_over_whose_guarded_files_cannot_be_brought_is_tried_again() -> TestResult {
    // Setup
    let (factory, agent) = conflicting()?;
    factory.worktrees.answer_guarded(Err(Error::Git("no such commit".to_owned())));

    // Execute
    factory.pass(1_060)?;
    let first = factory.worktrees.take_journal();
    factory.pass(1_120)?;
    let second = factory.worktrees.take_journal();

    // Assert
    assert_eq!(first, [BRING]);
    assert_eq!(second, [BRING.to_owned(), format!("send t-{agent}")]);
    Ok(())
}

#[test]
fn a_launch_beside_a_sandbox_without_a_mount_starts_no_agent() -> TestResult {
    // Setup
    let (factory, agent) = conflicting()?;
    factory.herdr.close(&agent);
    factory.worktrees.answer_guarded(Ok(GuardedFiles::NeedsNewSandbox(vec!["new.toml".to_owned()])));

    // Execute
    factory.pass(1_060)?;

    // Assert
    assert_eq!(factory.worktrees.take_journal(), [BRING]);
    assert!(!factory.log.with("new.toml").is_empty(), "the failure names the file");
    Ok(())
}

#[test]
fn a_hand_opened_pull_request_is_repaired_by_one_agent_that_carries_the_fingerprint_stored_for_it() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.app.open_pull_request(7, 42);
    factory.app.rewrite_all("hand/fix", "Closes #42");
    factory.app.conflict_all("");
    let stored = Fingerprint::parse("pull-aaaaaa").ok_or("fingerprint")?;
    factory.ledger.record_pull_request_fingerprint(&factory.app.repo, 7, &stored)?;

    // Execute
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("repair").ok_or("no agent launched")?;
    factory.herdr.turn(&agent, "idle");
    factory.worktrees.take_journal();
    factory.pass(1_060)?;

    // Assert
    assert_eq!(factory.herdr.fingerprint(&agent), Some(stored));
    assert_eq!(factory.worktrees.take_journal().last(), Some(&format!("send t-{agent}")));
    Ok(())
}
