//! What the operator did to held pull requests, through whole passes.

use std::collections::BTreeMap;

use egregore_contracts::DaemonPollingState;
use egregore_contracts::work::Step;
use egregore_factory_rules::ports::{
    Checkout, HeadCi, IssueId, PullRequestAction, PullRequestChange, PullRequestChangeStore as _, ShownPullRequest,
    StatusSource, StatusVerdict, UndoTime,
};
use egregore_factory_workflows::work_registry::{Reading, pull_request_work_id};

use crate::published::Published;
use crate::world::{Factory, TestResult};

const HEAD: &str = "abc1234";
const HOLD: &str = "Requires maintainer review: Classifier held diff";

/// Records `action` on pull request 7 of `issue` at second 900, which stays undoable.
fn wait(factory: &Factory, issue: Option<u64>, action: PullRequestAction) -> TestResult<PullRequestChange> {
    let shown = ShownPullRequest {
        repo: factory.app.repo.clone(),
        number: 7,
        head_sha: HEAD.to_owned(),
        issue: issue.map(IssueId::GitLab),
    };
    Ok(factory.ledger.change_pull_request(&shown, action, UndoTime { from_ms: 900_000, length_ms: 8_000 })?)
}

/// Applies `change` at second `at`, as the end of its undo time does.
fn apply(factory: &Factory, change: &PullRequestChange, at: u64) -> TestResult {
    factory.ledger.take_up_pull_request_change(change.id)?.ok_or("the change does not wait")?;
    Ok(factory.ledger.conclude_pull_request_change(change.id, at)?)
}

fn hold_all(factory: &Factory) {
    factory.app.forge.finish_ci(&HeadCi::Passed);
    factory.app.forge.show_review_triage(Some(&StatusVerdict {
        state: "failure".to_owned(),
        description: HOLD.to_owned(),
        source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
    }));
}

/// Opens a factory where an agent's pull request 7 for #42 is held, and returns the name of the agent, which rests.
fn held_with_agent() -> TestResult<(Factory, String)> {
    let factory = Factory::new("", "[review]\nruns = \"ci\"\n")?;
    factory.app.file(42, "Load the manifest");
    factory.pass(800)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    let fingerprint = factory.herdr.fingerprint(&agent).ok_or("no fingerprint")?;
    factory.app.open_pull_request(7, 42);
    factory.app.mark_all(&fingerprint.marker());
    hold_all(&factory);
    factory.worktrees.hold(Checkout {
        path: "/worktrees/issue-42".into(),
        branch: "egregore/issue-42".to_owned(),
        head: HEAD.to_owned(),
        fingerprint: Some(fingerprint),
    });
    factory.herdr.turn(&agent, "idle");
    factory.pass(850)?;
    factory.herdr.take_sent(&agent);
    Ok((factory, agent))
}

fn sent_back_messages(factory: &Factory, agent: &str) -> usize {
    let heard = factory.herdr.take_sent(agent);
    heard.iter().filter(|text| text.contains("pull request #7 back to you")).count()
}

#[test]
fn a_pull_request_that_the_operator_sent_back_reaches_its_agent_once_and_only_after_the_undo_time() -> TestResult {
    // Setup
    let (factory, agent) = held_with_agent()?;
    let change = wait(&factory, Some(42), PullRequestAction::SendBack)?;

    // Execute
    factory.pass(905)?;
    let while_undoable = sent_back_messages(&factory, &agent);
    apply(&factory, &change, 908)?;
    let mut heard = Vec::new();
    for now in [910, 970, 1_030] {
        factory.pass(now)?;
        heard.push(sent_back_messages(&factory, &agent));
    }

    // Assert
    assert_eq!((while_undoable, heard), (0, vec![1, 0, 0]));
    assert_eq!(factory.log.with("the operator sent it back").len(), 1);
    Ok(())
}

#[test]
fn a_pull_request_that_the_operator_sent_back_without_an_agent_starts_one_with_the_send_back_in_its_prompt()
-> TestResult {
    // Setup
    let (factory, agent) = held_with_agent()?;
    factory.herdr.close(&agent);
    let before = factory.herdr.launches().len();
    let change = wait(&factory, Some(42), PullRequestAction::SendBack)?;
    apply(&factory, &change, 908)?;

    // Execute
    factory.pass(910)?;

    // Assert
    let launches = factory.herdr.launches().split_off(before);
    let prompts: Vec<_> = launches.iter().map(|launch| format!("{launch:?}")).collect();
    assert!(
        matches!(prompts.as_slice(), [prompt] if prompt.contains("The operator sent the change back")),
        "{prompts:?}"
    );
    Ok(())
}

#[test]
fn an_answered_pull_request_is_listed_again_only_after_a_send_back_that_no_agent_can_take() -> TestResult {
    for issue in [Some(42), None] {
        for action in PullRequestAction::ALL {
            // Setup
            let (factory, _) = held_with_agent()?;
            if issue.is_none() {
                factory.app.rewrite_all("typo", "");
            }
            let published = Published::new("answered");
            factory.pass_with(900, &published.context())?;
            let listed = || -> TestResult<Vec<String>> {
                let changes = factory.ledger.pull_request_changes()?;
                let work = published.work.for_operator(&Default::default(), &changes).ok_or("nothing was published")?;
                Ok(work.into_iter().map(|work| work.id).collect())
            };

            // Execute
            let before = listed()?;
            let change = wait(&factory, issue, action)?;
            let waiting = listed()?;
            apply(&factory, &change, 908)?;
            let applied = listed()?;
            factory.pass_with(960, &published.context())?;
            let read_again = listed()?;

            // Assert
            let id = pull_request_work_id(&factory.app.repo, 7);
            let has_no_agent = issue.is_none() && action == PullRequestAction::SendBack;
            let returned = if has_no_agent { vec![id.clone()] } else { Vec::new() };
            let shown = (before, waiting, applied, read_again);
            assert_eq!(shown, (vec![id], vec![], vec![], returned), "{issue:?} {action:?}");
        }
    }
    Ok(())
}

#[test]
fn a_pull_request_that_was_sent_back_returns_to_the_operator_once_its_agent_rests_without_a_push() -> TestResult {
    // Setup
    let (factory, agent) = held_with_agent()?;
    let published = Published::new("returned");
    let change = wait(&factory, Some(42), PullRequestAction::SendBack)?;
    apply(&factory, &change, 908)?;
    let listed_after = |now| -> TestResult<Vec<String>> {
        factory.pass_with(now, &published.context())?;
        let changes = factory.ledger.pull_request_changes()?;
        let work = published.work.for_operator(&Default::default(), &changes).ok_or("nothing was published")?;
        Ok(work.into_iter().map(|work| work.id).collect())
    };

    // Execute
    let handed_over = listed_after(910)?;
    factory.herdr.turn(&agent, "working");
    let working = listed_after(970)?;
    factory.herdr.turn(&agent, "idle");
    let rested = listed_after(1_030)?;
    let heard = sent_back_messages(&factory, &agent);

    // Assert
    let held = vec![pull_request_work_id(&factory.app.repo, 7)];
    assert_eq!((handed_over, working, rested), (vec![], vec![], held));
    assert_eq!(heard, 1);
    Ok(())
}

#[test]
fn an_undone_change_brings_the_pull_request_and_its_issue_back_as_they_were() -> TestResult {
    // Setup
    let (factory, _) = held_with_agent()?;
    let published = Published::new("undone");
    factory.pass_with(900, &published.context())?;
    let shown = || -> TestResult<(usize, BTreeMap<String, Step>)> {
        let changes = factory.ledger.pull_request_changes()?;
        let reading = Reading { changes: &changes, ..Published::reading(DaemonPollingState::Polling) };
        let issues = published.work.issues(&reading).ok_or("nothing was published")?;
        let work = published.work.for_operator(&Default::default(), &changes).ok_or("nothing was published")?;
        Ok((work.len(), issues.into_iter().map(|issue| (issue.issue, issue.step)).collect()))
    };

    // Execute
    let before = shown()?;
    let change = wait(&factory, Some(42), PullRequestAction::SendBack)?;
    let waiting = shown()?;
    factory.ledger.undo_pull_request_change(change.id)?;

    // Assert
    let at = |step| BTreeMap::from([("#42".to_owned(), step)]);
    assert_eq!((&before, waiting), (&(1, at(Step::PullRequest)), (0, at(Step::Implementation))));
    assert_eq!(shown()?, before);
    Ok(())
}

#[test]
fn the_ledger_forgets_the_change_of_a_pull_request_once_it_is_closed() -> TestResult {
    // Setup
    let (factory, _) = held_with_agent()?;
    let change = wait(&factory, Some(42), PullRequestAction::SendBack)?;
    apply(&factory, &change, 890)?;
    factory.pass(900)?;
    let while_open = factory.ledger.pull_request_changes()?.len();
    factory.app.abandon_all(930);

    // Execute
    factory.pass(960)?;

    // Assert
    assert_eq!((while_open, factory.ledger.pull_request_changes()?.len()), (1, 0));
    Ok(())
}
