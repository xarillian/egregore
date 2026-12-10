//! Puts back the decision, approval, and spec review panes beside the demiurge in the Herdr window.

use std::collections::BTreeMap;
use std::path::Path;

use egregore_domain::decision_panes::{Anchor, PANE_EFFECT, PaneStep, PaneView, pane_key, restore_plan};
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::LedgerStore;

use super::HerdrAdapter;
use super::mods::MOD_NAME;

impl HerdrAdapter {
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
        &self,
        ledger: &dyn LedgerStore,
        demiurge: &str,
        egregore: &Path,
        now: u64,
    ) -> Result<Vec<PaneView>> {
        let mut panes = BTreeMap::new();
        for view in PaneView::ALL {
            let remembered = ledger.applied_effects(PANE_EFFECT, view.key())?.into_iter().max_by_key(|e| e.applied_at);
            if let Some(effect) = remembered
                && self.still_open(&effect.event, view)?
            {
                panes.insert(view, effect.event);
            }
        }
        let steps = restore_plan(|view| panes.contains_key(&view));
        let mut opened = Vec::new();
        for step in steps {
            match step {
                PaneStep::Open { view, beside } => {
                    let pane = self.open_pane(view, beside, &panes, demiurge, egregore)?;
                    ledger.record_effect(&pane_key(view, &pane), now)?;
                    panes.insert(view, pane);
                    opened.push(view);
                }
                PaneStep::MoveAbove { view, other } => {
                    self.app.swap_panes(pane_of(&panes, view)?, pane_of(&panes, other)?)?;
                }
            }
        }
        // Splitting focuses each new pane; hand the keyboard back to the demiurge the maintainer was talking to.
        if !opened.is_empty() {
            self.app.focus_terminal(demiurge)?;
        }
        Ok(opened)
    }

    /// Checks that the window still has `pane` by renaming it to its title. Only the window's own answer that it has no
    /// such pane counts as closed; any other failure is passed up, so a slow window never gets a second stack.
    fn still_open(&self, pane: &str, view: PaneView) -> Result<bool> {
        match self.app.rename_pane(pane, view.title()) {
            Ok(()) => Ok(true),
            Err(reason) if reason.contains(&format!("no pane \"{pane}\"")) => Ok(false),
            Err(reason) => Err(Error::Config(reason)),
        }
    }

    fn open_pane(
        &self,
        view: PaneView,
        beside: Anchor,
        panes: &BTreeMap<PaneView, String>,
        demiurge: &str,
        egregore: &Path,
    ) -> Result<String> {
        let (anchor, direction) = match beside {
            Anchor::Demiurge => {
                let pane = self.app.pane_of_terminal(demiurge)?.ok_or_else(|| {
                    Error::Config(format!("the Herdr window shows no pane for the demiurge ({demiurge})"))
                })?;
                (pane, "right")
            }
            Anchor::Pane(other) => (pane_of(panes, other)?.to_owned(), "down"),
        };
        let pane = self.app.split_pane(&anchor, direction, MOD_NAME, &pane_props(view, egregore))?;
        self.app.rename_pane(&pane, view.title()).map_err(Error::Config)?;
        Ok(pane)
    }
}

/// Names the view a pane shows and the egregore program it runs, so the panes ask the same build that opened them.
fn pane_props(view: PaneView, egregore: &Path) -> serde_json::Value {
    serde_json::json!({ "view": view.key(), "egregore": egregore.display().to_string() })
}

fn pane_of(panes: &BTreeMap<PaneView, String>, view: PaneView) -> Result<&str> {
    panes.get(&view).map(String::as_str).ok_or_else(|| Error::Config(format!("no {} pane to place beside", view.key())))
}
