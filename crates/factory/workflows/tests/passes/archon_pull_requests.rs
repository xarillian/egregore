//! How a pass sends work on an archon's pull request to its mailbox, merges it, and removes its worktree.

use std::path::{Path, PathBuf};

use egregore_factory_rules::daemon::effect::{EffectKind, pr_subject};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    ArchonWorktree, Checkout, GuardedFiles, HeadCi, LedgerStore, RunOutcome, StatusSource, StatusVerdict,
};

use crate::world::{Factory, TestResult, red};

pub(crate) const HERALD: &str = "[archons.herald]\nimplement_in = [\"acme/app\"]\n";
const MANIFEST: &str =
    "[ci]\nmax_repair_attempts = 2\nrepair_delay_minutes = 0\n[review]\nruns = \"ci\"\nauto_merge = \"squash\"\n";
const BRANCH: &str = "fix/loader";
const WORKTREE: &str = "/archons/herald/worktrees/acme__app/fix-loader";
const BRING: &str = "bring abc1234 into /archons/herald/worktrees/acme__app/fix-loader";

fn herald_fingerprint() -> TestResult<Fingerprint> {
    Ok(Fingerprint::parse("fxldr-aaaaaa").ok_or("fingerprint")?)
}

/// Opens a factory where herald's pull request 7 is on [`BRANCH`], checked out in its worktree. The machine config adds
/// `machine`.
pub(crate) fn with_pull_request(machine: &str) -> TestResult<Factory> {
    let factory = Factory::new(machine, MANIFEST)?;
    let fingerprint = herald_fingerprint()?;
    factory.ledger.record_archon_worktree(&ArchonWorktree {
        repo: factory.app.repo.clone(),
        branch: BRANCH.to_owned(),
        archon: "herald".to_owned(),
        path: PathBuf::from(WORKTREE),
        fingerprint: fingerprint.clone(),
    })?;
    factory.worktrees.hold(Checkout {
        path: PathBuf::from(WORKTREE),
        branch: BRANCH.to_owned(),
        head: "abc1234".to_owned(),
        fingerprint: Some(fingerprint),
    });
    factory.app.open_pull_request(7, 42);
    factory.app.rewrite_all(BRANCH, "Loads the manifest once.");
    Ok(factory)
}

fn hold() -> StatusVerdict {
    StatusVerdict {
        state: "failure".to_owned(),
        description: "Classifier held diff".to_owned(),
        source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
    }
}

fn sent_back() -> StatusVerdict {
    StatusVerdict { description: "Sent back to the agent: diff (different)".to_owned(), ..hold() }
}

/// Runs a pass at each of `times`, and returns the text of every message herald got.
fn heard_after(factory: &Factory, times: &[u64]) -> TestResult<Vec<String>> {
    for now in times {
        factory.pass(*now)?;
    }
    let queued = factory.archons.queued();
    assert!(queued.iter().all(|mail| mail.archon == "herald" && mail.pr_number == 7), "{queued:?}");
    Ok(queued.into_iter().map(|mail| mail.body).collect())
}

/// Checks that no agent was started and no terminal was sent anything.
fn assert_no_terminal_took_part(factory: &Factory) {
    let journal = factory.worktrees.take_journal();
    assert!(!journal.iter().any(|step| step.starts_with("launch") || step.starts_with("send")), "{journal:?}");
    assert!(factory.herdr.prompts().is_empty());
}

fn has_row(factory: &Factory) -> TestResult<bool> {
    Ok(!factory.ledger.archon_worktrees()?.is_empty())
}

fn has_worktree(factory: &Factory) -> bool {
    factory.worktrees.paths().iter().any(|path| path == Path::new(WORKTREE))
}

#[test]
fn failed_ci_reaches_the_archon_once_and_starts_no_servitor() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.app.forge.finish_ci(&red());

    // Execute
    let heard = heard_after(&factory, &[1_000, 1_060])?;

    // Assert
    assert!(matches!(heard.as_slice(), [ci] if ci.contains("https://ci.example/runs/7")), "{heard:?}");
    assert_eq!(factory.ledger.ci_repair_attempts(&factory.app.repo, 7, "abc1234")?, 1);
    assert_no_terminal_took_part(&factory);
    Ok(())
}

#[test]
fn a_head_still_red_after_a_completed_turn_is_queued_again_until_the_attempts_run_out() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.app.forge.finish_run(RunOutcome::Failed, 900);

    // Execute
    let mut heard = Vec::new();
    for now in [1_000, 1_060, 1_120, 1_180] {
        heard.push(heard_after(&factory, &[now])?.len());
        factory.archons.complete_turns();
    }

    // Assert
    assert_eq!(heard, [1, 2, 2, 2], "`max_repair_attempts` is 2");
    assert_no_terminal_took_part(&factory);
    Ok(())
}

#[test]
fn a_verdict_reaches_the_archon_once_and_starts_no_servitor() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.app.forge.finish_ci(&HeadCi::Passed);
    factory.app.forge.post_review_triage(&hold(), 900);

    // Execute
    let first = heard_after(&factory, &[1_000])?;
    factory.archons.complete_turns();
    let second = heard_after(&factory, &[1_060])?;

    // Assert
    assert!(matches!(first.as_slice(), [verdict] if verdict.contains("Classifier held diff")), "{first:?}");
    assert_eq!(second, first);
    assert_no_terminal_took_part(&factory);
    Ok(())
}

#[test]
fn a_change_that_review_triage_sent_back_reaches_the_archon_once_and_starts_no_servitor() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.app.forge.finish_ci(&HeadCi::Passed);
    factory.app.forge.post_review_triage(&sent_back(), 900);

    // Execute
    let first = heard_after(&factory, &[1_000])?;
    factory.archons.complete_turns();
    let later = heard_after(&factory, &[1_060, 1_120])?;

    // Assert
    assert!(matches!(first.as_slice(), [findings] if findings.contains("diff")), "{first:?}");
    assert_eq!(later, first);
    // The mailbox drops a repeated event, so the ledger and the log show that no later pass sent it again.
    let sent_back_heads = factory.ledger.applied_effects(EffectKind::SendBack, &pr_subject(&factory.app.repo, 7))?;
    assert_eq!(sent_back_heads.len(), 1, "{sent_back_heads:?}");
    assert_eq!(factory.log.with("review triage sending back pull request #7").len(), 1);
    assert_no_terminal_took_part(&factory);
    Ok(())
}

#[test]
fn an_answer_to_a_sent_back_change_that_ends_as_the_message_says_does_not_come_back_to_the_archon() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.app.forge.finish_ci(&HeadCi::Passed);
    factory.app.forge.post_review_triage(&sent_back(), 900);
    let told = heard_after(&factory, &[1_000])?;
    factory.archons.complete_turns();
    let marker = told.iter().find_map(|text| text.get(text.find("<!--")?..text.find("-->")? + "-->".len()));

    // Execute
    let answer = format!("The rule is wrong about this change.\n\n{}", marker.ok_or("the message names no marker")?);
    factory.app.forge.give_feedback(31, 7, &answer, 1_000);
    let later = heard_after(&factory, &[1_060, 1_120])?;

    // Assert
    assert_eq!(later, told);
    Ok(())
}

#[test]
fn a_comment_reaches_the_archon_once_and_starts_no_servitor() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    // The first pass only starts to watch for comments.
    factory.pass(940)?;
    factory.app.forge.give_feedback(31, 7, "Please rename `load`.", 1_000);

    // Execute
    let first = heard_after(&factory, &[1_000])?;
    factory.archons.complete_turns();
    let second = heard_after(&factory, &[1_060])?;

    // Assert
    assert!(matches!(first.as_slice(), [comment] if comment.contains("Please rename `load`.")), "{first:?}");
    assert_eq!(second, first);
    assert_no_terminal_took_part(&factory);
    Ok(())
}

#[test]
fn a_conflict_reaches_the_archon_once_after_the_guarded_files_are_in_its_worktree() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.app.conflict_all("");

    // Execute
    let heard = heard_after(&factory, &[1_000, 1_060])?;

    // Assert
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert_eq!(factory.worktrees.take_journal(), [BRING]);
    Ok(())
}

#[test]
fn a_conflict_waits_while_the_archon_is_in_a_turn() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.app.conflict_all("");
    factory.archons.occupy("herald");

    // Execute
    let during = heard_after(&factory, &[1_000])?.len();
    let written = factory.worktrees.take_journal();
    factory.archons.rest("herald");
    let after = heard_after(&factory, &[1_060])?.len();

    // Assert
    assert_eq!((during, after), (0, 1));
    assert_eq!(written, Vec::<String>::new(), "nothing is written under a running turn");
    Ok(())
}

#[test]
fn the_terminal_of_an_archon_whose_sandbox_lacks_a_mount_is_closed_and_the_archon_hears_of_the_conflict_on_the_next_pass()
-> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.app.conflict_all("");
    factory.worktrees.answer_guarded(Ok(GuardedFiles::NeedsNewSandbox(vec!["new.toml".to_owned()])));

    // Execute
    let first = heard_after(&factory, &[1_000])?.len();
    let second = heard_after(&factory, &[1_060])?.len();

    // Assert
    assert_eq!((first, second), (0, 1));
    assert_eq!(factory.worktrees.take_journal(), [BRING, "close herald", BRING]);
    assert_eq!(factory.log.with("new.toml").len(), 1);
    Ok(())
}

#[test]
fn an_archon_that_may_no_longer_change_the_project_hears_nothing_and_no_servitor_takes_its_place() -> TestResult {
    // Setup
    let left_project = with_pull_request("[archons.herald]\n")?;
    let left_config = with_pull_request("")?;

    for factory in [left_project, left_config] {
        factory.app.forge.finish_ci(&red());

        // Execute
        let heard = heard_after(&factory, &[1_000, 1_060])?;

        // Assert
        assert_eq!(heard, Vec::<String>::new());
        assert_no_terminal_took_part(&factory);
    }
    Ok(())
}

#[test]
fn a_pull_request_that_copies_the_archons_marker_reaches_no_archon() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.app.rewrite_all("copied", &herald_fingerprint()?.marker());
    factory.app.forge.finish_ci(&red());

    // Execute
    let heard = heard_after(&factory, &[1_000])?;

    // Assert
    assert_eq!(heard, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_fork_whose_branch_has_the_archons_branch_name_reaches_no_archon() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.app.forge.open_from_fork();
    factory.app.forge.finish_ci(&red());

    // Execute
    let heard = heard_after(&factory, &[1_000])?;

    // Assert
    assert_eq!(heard, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_passing_pull_request_of_an_archon_merges_without_a_servitor() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.app.forge.finish_ci(&HeadCi::Passed);
    factory.app.forge.pass_review_triage("github-actions[bot]");

    // Execute
    factory.pass(1_000)?;

    // Assert
    assert!(factory.writes().contains(&"merge_pull_request".to_owned()), "{:?}", factory.writes());
    assert_no_terminal_took_part(&factory);
    Ok(())
}

#[test]
fn the_worktree_and_its_row_go_once_the_pull_request_is_merged_or_closed() -> TestResult {
    for end in [crate::world::Project::merge_all, crate::world::Project::abandon_all] {
        // Setup
        let factory = with_pull_request(HERALD)?;
        factory.pass(1_000)?;
        end(&factory.app, 1_030);

        // Execute
        factory.pass(1_060)?;

        // Assert
        assert!(!has_worktree(&factory) && !has_row(&factory)?);
        assert_eq!(factory.worktrees.take_journal(), ["close herald"]);
    }
    Ok(())
}

#[test]
fn a_dirty_worktree_and_its_row_stay_after_the_merge() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.pass(1_000)?;
    factory.app.merge_all(1_030);
    factory.worktrees.soil(Path::new(WORKTREE));

    // Execute
    factory.pass(1_060)?;

    // Assert
    assert!(has_worktree(&factory) && has_row(&factory)?);
    Ok(())
}

#[test]
fn a_worktree_and_its_row_stay_until_the_archon_ends_its_turn() -> TestResult {
    // Setup
    let factory = with_pull_request(HERALD)?;
    factory.pass(1_000)?;
    factory.app.merge_all(1_030);
    factory.archons.occupy("herald");

    // Execute
    factory.pass(1_060)?;
    let during = (has_worktree(&factory), has_row(&factory)?);
    factory.archons.rest("herald");
    factory.pass(1_120)?;

    // Assert
    assert_eq!(during, (true, true));
    assert!(!has_worktree(&factory) && !has_row(&factory)?);
    Ok(())
}
