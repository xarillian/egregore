//! Orchestrates the decision, approval, and spec review panes beside the demiurge in Herdr.

use std::collections::BTreeMap;
use std::path::Path;

use egregore_domain::decision_panes::{Anchor, PANE_EFFECT, PaneStep, PaneView, pane_key, restore_plan};
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{LedgerStore, PaneManager};

/// Reopens whichever of the three panes is missing, stacked right of the demiurge's pane in the order decisions,
/// approvals, spec reviews, then focuses the demiurge again, and returns the panes it opened.
///
/// The ledger remembers which pane shows each view. A remembered pane counts as open when the window still has it,
/// which renaming it to its title checks.
///
/// # Errors
///
/// Returns [`Error::Config`] when the window shows no pane for `demiurge` or refuses a pane command, and ledger
/// errors.
pub fn restore_decision_panes(
    panes: &dyn PaneManager,
    ledger: &dyn LedgerStore,
    mod_name: &str,
    demiurge: &str,
    egregore: &Path,
    now: u64,
) -> Result<Vec<PaneView>> {
    let mut open_panes = BTreeMap::new();
    for view in PaneView::ALL {
        let remembered = ledger.applied_effects(PANE_EFFECT, view.key())?.into_iter().max_by_key(|e| e.applied_at);
        if let Some(effect) = remembered
            && still_open(panes, &effect.event, view)?
        {
            open_panes.insert(view, effect.event);
        }
    }
    let steps = restore_plan(|view| open_panes.contains_key(&view));
    let mut opened = Vec::new();
    for step in steps {
        match step {
            PaneStep::Open { view, beside } => {
                let pane = open_pane(panes, view, beside, &open_panes, mod_name, demiurge, egregore)?;
                ledger.record_effect(&pane_key(view, &pane), now)?;
                open_panes.insert(view, pane);
                opened.push(view);
            }
            PaneStep::MoveAbove { view, other } => {
                panes.swap_panes(pane_of(&open_panes, view)?, pane_of(&open_panes, other)?)?;
            }
        }
    }
    // Splitting focuses each new pane; hand the keyboard back to the demiurge the maintainer was talking to.
    if !opened.is_empty() {
        panes.focus_terminal(demiurge)?;
    }
    Ok(opened)
}

/// Checks that the window still has `pane` by renaming it to its title. Only the window's own answer that it has no
/// such pane counts as closed; any other failure is passed up, so a slow window never gets a second stack.
fn still_open(panes: &dyn PaneManager, pane: &str, view: PaneView) -> Result<bool> {
    match panes.rename_pane(pane, view.title()) {
        Ok(()) => Ok(true),
        Err(reason) if reason.contains(&format!("no pane \"{pane}\"")) => Ok(false),
        Err(reason) => Err(Error::Config(reason)),
    }
}

fn open_pane(
    panes: &dyn PaneManager,
    view: PaneView,
    beside: Anchor,
    open_panes: &BTreeMap<PaneView, String>,
    mod_name: &str,
    demiurge: &str,
    egregore: &Path,
) -> Result<String> {
    let (anchor, direction) = match beside {
        Anchor::Demiurge => {
            let pane = panes.pane_of_terminal(demiurge)?.ok_or_else(|| {
                Error::Config(format!("the Herdr window shows no pane for the demiurge ({demiurge})"))
            })?;
            (pane, "right")
        }
        Anchor::Pane(other) => (pane_of(open_panes, other)?.to_owned(), "down"),
    };
    let pane = panes.split_pane(&anchor, direction, mod_name, &pane_props(view, egregore))?;
    panes.rename_pane(&pane, view.title()).map_err(Error::Config)?;
    Ok(pane)
}

/// Names the view a pane shows and the egregore program it runs, so the panes ask the same build that opened them.
fn pane_props(view: PaneView, egregore: &Path) -> serde_json::Value {
    serde_json::json!({ "view": view.key(), "egregore": egregore.display().to_string() })
}

fn pane_of(panes: &BTreeMap<PaneView, String>, view: PaneView) -> Result<&str> {
    panes.get(&view).map(String::as_str).ok_or_else(|| Error::Config(format!("no {} pane to place beside", view.key())))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use egregore_domain::config::TrackerKind;
    use egregore_domain::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
    use egregore_domain::decision_panes::PaneView;
    use egregore_domain::error::Result;
    use egregore_domain::fingerprint::Fingerprint;
    use egregore_domain::ports::{
        ActivityMark, BranchUpdate, ClassifierOverrideStat, DecisionFilter, DecisionNotificationRecord, DecisionRecord,
        DeliveryStatus, DigestSnapshot, HeldMessage, IssueId, LedgerStore, NewDecision, OverrideRecord, PaneManager,
        ProjectMirrorState, RepoId, Resolution, RunRecord, SnagInput, SnagRecord, SpecReviewOutcome, SpecSubmission,
        StackedBase, StatusVerdict, TriageVerdictRecord,
    };

    use super::restore_decision_panes;

    #[derive(Default)]
    struct FakePanes {
        open: RefCell<BTreeSet<String>>,
        next_id: RefCell<usize>,
        splits: RefCell<Vec<(String, String)>>,
        focused: RefCell<Vec<String>>,
    }

    impl FakePanes {
        fn with_open(ids: &[&str]) -> Self {
            Self { open: RefCell::new(ids.iter().map(|s| (*s).to_owned()).collect()), ..Self::default() }
        }
    }

    impl PaneManager for FakePanes {
        fn pane_of_terminal(&self, _terminal_address: &str) -> Result<Option<String>> {
            Ok(Some("pane-demiurge".to_owned()))
        }

        fn split_pane(
            &self,
            anchor_pane: &str,
            direction: &str,
            _mod_name: &str,
            _props: &serde_json::Value,
        ) -> Result<String> {
            let mut next = self.next_id.borrow_mut();
            *next += 1;
            let id = format!("pane-{next}");
            self.open.borrow_mut().insert(id.clone());
            self.splits.borrow_mut().push((anchor_pane.to_owned(), direction.to_owned()));
            Ok(id)
        }

        fn rename_pane(&self, pane: &str, _title: &str) -> std::result::Result<(), String> {
            if self.open.borrow().contains(pane) { Ok(()) } else { Err(format!("no pane \"{pane}\"")) }
        }

        fn swap_panes(&self, _first: &str, _second: &str) -> Result<()> {
            Ok(())
        }

        fn focus_terminal(&self, terminal_address: &str) -> Result<()> {
            self.focused.borrow_mut().push(terminal_address.to_owned());
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeLedger {
        effects: RefCell<Vec<(EffectKey, u64)>>,
    }

    impl LedgerStore for FakeLedger {
        fn record_triage_verdict(&self, _: &TriageVerdictRecord) -> Result<()> {
            Ok(())
        }
        fn record_override(&self, _: &OverrideRecord) -> Result<()> {
            Ok(())
        }
        fn held_classifiers_for_sha(&self, _: &str, _: u64, _: &str) -> Result<Option<String>> {
            Ok(None)
        }
        fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>> {
            Ok(Vec::new())
        }
        fn record_run_start(&self, _: &RunRecord) -> Result<()> {
            Ok(())
        }
        fn record_fingerprint(&self, _: &RepoId, _: &IssueId, fp: &Fingerprint) -> Result<Fingerprint> {
            Ok(fp.clone())
        }
        fn fingerprints(&self, _: &RepoId, _: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>> {
            Ok(Vec::new())
        }
        fn is_harness_in_cooldown(&self, _: &str, _: u64) -> Result<bool> {
            Ok(false)
        }
        fn set_harness_cooldown(&self, _: &str, _: u64, _: &str) -> Result<()> {
            Ok(())
        }
        fn ci_repair_attempts(&self, _: &str, _: u64, _: &str) -> Result<u32> {
            Ok(0)
        }
        fn record_ci_repair_attempt(&self, _: &str, _: u64, _: &str, _: &str, _: &str) -> Result<u32> {
            Ok(1)
        }
        fn handed_over_verdict(&self, _: &str, _: u64, _: &str) -> Result<Option<StatusVerdict>> {
            Ok(None)
        }
        fn record_handed_over_verdict(&self, _: &str, _: u64, _: &str, _: &StatusVerdict) -> Result<()> {
            Ok(())
        }
        fn record_spec_submission(&self, _: &SpecSubmission) -> Result<()> {
            Ok(())
        }
        fn spec_submitted(&self, _: &RepoId, _: &IssueId, _: u64) -> Result<bool> {
            Ok(false)
        }
        fn record_resolution(&self, _: &Resolution) -> Result<()> {
            Ok(())
        }
        fn resolution_on_branch(&self, _: &RepoId, _: &str, _: TrackerKind) -> Result<Option<Resolution>> {
            Ok(None)
        }
        fn is_effect_applied(&self, _: &EffectKey) -> Result<bool> {
            Ok(false)
        }
        fn record_effect(&self, key: &EffectKey, applied_at: u64) -> Result<()> {
            self.effects.borrow_mut().push((key.clone(), applied_at));
            Ok(())
        }
        fn applied_effects(&self, kind: &str, subject: &str) -> Result<Vec<AppliedEffect>> {
            Ok(self
                .effects
                .borrow()
                .iter()
                .filter(|(k, _)| k.kind == kind && k.subject == subject)
                .map(|(k, at)| AppliedEffect { event: k.event.clone(), applied_at: *at })
                .collect())
        }
        fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
            Ok(Vec::new())
        }
        fn save_agent_activity(&self, _: &[ActivityMark]) -> Result<()> {
            Ok(())
        }
        fn count_effects(&self, _: &str, _: &str) -> Result<u64> {
            Ok(0)
        }
        fn load_project_mirror(&self, _: &RepoId) -> Result<ProjectMirrorState> {
            Ok(ProjectMirrorState::default())
        }
        fn save_project_mirror(&self, _: &RepoId, _: &ProjectMirrorState) -> Result<()> {
            Ok(())
        }
        fn record_branch_update(&self, _: &RepoId, _: &BranchUpdate) -> Result<()> {
            Ok(())
        }
        fn latest_branch_updates(&self, _: &RepoId) -> Result<Vec<BranchUpdate>> {
            Ok(Vec::new())
        }
        fn record_stacked_base(&self, _: &RepoId, _: u64, _: &str, _: u64) -> Result<()> {
            Ok(())
        }
        fn stacked_bases(&self, _: &RepoId) -> Result<Vec<StackedBase>> {
            Ok(Vec::new())
        }
        fn replace_held_messages(&self, _: &str, _: &[HeldMessage], _: u64) -> Result<()> {
            Ok(())
        }
        fn held_messages(&self, _: &str) -> Result<Vec<(HeldMessage, u64)>> {
            Ok(Vec::new())
        }
        fn upsert_snag(&self, _: &str, _: &SnagInput) -> Result<SnagRecord> {
            Err(egregore_domain::error::Error::Config("unused in test".to_owned()))
        }
        fn link_snag_issue(&self, _: &str, _: u64) -> Result<()> {
            Ok(())
        }
        fn list_recent_snags(&self, _: usize) -> Result<Vec<SnagRecord>> {
            Ok(Vec::new())
        }
        fn last_digest_cursor(&self) -> Result<Option<String>> {
            Ok(None)
        }
        fn record_digest_sent(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn digest_snapshot(&self, _: Option<&str>) -> Result<DigestSnapshot> {
            Ok(DigestSnapshot::default())
        }
        fn record_decision(&self, _: &NewDecision) -> Result<u64> {
            Ok(1)
        }
        fn get_decision(&self, _: u64) -> Result<Option<DecisionRecord>> {
            Ok(None)
        }
        fn list_decisions(&self, _: DecisionFilter) -> Result<Vec<DecisionRecord>> {
            Ok(Vec::new())
        }
        fn pending_decisions_count(&self, _: &RepoId, _: &IssueId) -> Result<u64> {
            Ok(0)
        }
        fn record_decision_answer(&self, _: u64, _: &str, _: u64, _: DeliveryStatus) -> Result<()> {
            Ok(())
        }
        fn set_decision_delivery(&self, _: u64, _: DeliveryStatus) -> Result<()> {
            Ok(())
        }
        fn open_pull_request_on_branch(&self, _: &RepoId, _: &str) -> Result<Option<u64>> {
            Ok(None)
        }
        fn effects_of_kind(&self, _: &str) -> Result<Vec<RecordedEffect>> {
            Ok(Vec::new())
        }
        fn is_model_in_cooldown(&self, _: &str, _: &str, _: u64) -> Result<bool> {
            Ok(false)
        }
        fn set_model_cooldown(&self, _: &str, _: &str, _: u64, _: &str) -> Result<()> {
            Ok(())
        }
        fn record_spec_review(&self, _: &RepoId, _: &IssueId, _: u64, _: SpecReviewOutcome, _: u64) -> Result<()> {
            Ok(())
        }
        fn spec_reviewed(&self, _: &RepoId, _: &IssueId, _: u64) -> Result<bool> {
            Ok(false)
        }
        fn record_decision_notification(&self, _: &DecisionNotificationRecord) -> Result<()> {
            Ok(())
        }
        fn list_decision_notifications(&self, _: &str) -> Result<Vec<DecisionNotificationRecord>> {
            Ok(Vec::new())
        }
        fn notification_cursor(&self, _: &str, _: &str) -> Result<Option<String>> {
            Ok(None)
        }
        fn set_notification_cursor(&self, _: &str, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn opens_missing_panes_and_refocuses_demiurge() {
        let panes = FakePanes::with_open(&[]);
        let ledger = FakeLedger::default();

        let opened = restore_decision_panes(&panes, &ledger, "egregore", "t-dem", Path::new("/bin/egregore"), 100)
            .expect("restore");

        assert_eq!(opened, vec![PaneView::Decisions, PaneView::Approvals, PaneView::SpecReviews]);
        assert_eq!(panes.focused.borrow().as_slice(), &["t-dem"]);
        assert_eq!(panes.splits.borrow()[0], ("pane-demiurge".to_owned(), "right".to_owned()));
        let _unused = BTreeMap::<String, String>::new();
    }
}
