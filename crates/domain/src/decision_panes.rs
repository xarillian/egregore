//! The three Herdr panes that put decisions, approval requests, and spec reviews in front of the maintainer, and how
//! to put back whichever are missing.

use crate::daemon::effect::EffectKey;

/// Effect kind recording the Herdr pane that shows one of the three views, by view key, so a later start can find it.
pub const PANE_EFFECT: &str = "herdr-pane";

/// Returns the key recording that pane `pane` shows `view`.
#[must_use]
pub fn pane_key(view: PaneView, pane: &str) -> EffectKey {
    EffectKey { kind: PANE_EFFECT, subject: view.key().to_owned(), event: pane.to_owned() }
}

/// One of the three panes, listed top to bottom as they stack beside the demiurge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PaneView {
    Decisions,
    Approvals,
    SpecReviews,
}

impl PaneView {
    /// Every pane, top to bottom.
    pub const ALL: [Self; 3] = [Self::Decisions, Self::Approvals, Self::SpecReviews];

    /// Returns the name the pane's mod reads from its `view` prop.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Decisions => "decisions",
            Self::Approvals => "approvals",
            Self::SpecReviews => "spec-reviews",
        }
    }

    /// Returns the pane's header title.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Decisions => "Decisions",
            Self::Approvals => "Approvals",
            Self::SpecReviews => "Spec reviews",
        }
    }
}

/// Pane a new pane opens beside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// The demiurge's terminal pane, which the first pane docks to the right of.
    Demiurge,
    Pane(PaneView),
}

/// One Herdr pane command that puts a missing pane back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneStep {
    /// Opens `view` to the right of the demiurge, or below another pane in the stack.
    Open { view: PaneView, beside: Anchor },
    /// Swaps `view` with `other`, which it has just opened below, so `view` sits above it.
    MoveAbove { view: PaneView, other: PaneView },
}

/// Plans the pane commands that reopen each pane `is_open` reports missing, each in its place in the stack.
///
/// A missing pane opens below the nearest open pane above it. With none above, it opens below the nearest one beneath
/// it and swaps above it, since Herdr splits only right or down. With no pane open, the first docks right of the
/// demiurge.
#[must_use]
pub fn restore_plan(is_open: impl Fn(PaneView) -> bool) -> Vec<PaneStep> {
    let mut open = PaneView::ALL.map(&is_open);
    let mut steps = Vec::new();
    for (index, view) in PaneView::ALL.into_iter().enumerate() {
        if open[index] {
            continue;
        }
        let above = (0..index).rev().find(|&i| open[i]).map(|i| PaneView::ALL[i]);
        let below = (index + 1..PaneView::ALL.len()).find(|&i| open[i]).map(|i| PaneView::ALL[i]);
        match (above, below) {
            (Some(above), _) => steps.push(PaneStep::Open { view, beside: Anchor::Pane(above) }),
            (None, Some(below)) => {
                steps.push(PaneStep::Open { view, beside: Anchor::Pane(below) });
                steps.push(PaneStep::MoveAbove { view, other: below });
            }
            (None, None) => steps.push(PaneStep::Open { view, beside: Anchor::Demiurge }),
        }
        open[index] = true;
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::{Anchor, PaneStep, PaneView, restore_plan};

    use PaneView::{Approvals, Decisions, SpecReviews};

    #[test]
    fn with_no_pane_open_the_stack_docks_right_of_the_demiurge_top_to_bottom() {
        let steps = restore_plan(|_| false);

        assert_eq!(
            steps,
            [
                PaneStep::Open { view: Decisions, beside: Anchor::Demiurge },
                PaneStep::Open { view: Approvals, beside: Anchor::Pane(Decisions) },
                PaneStep::Open { view: SpecReviews, beside: Anchor::Pane(Approvals) },
            ]
        );
    }

    #[test]
    fn a_missing_middle_pane_opens_below_the_one_above_it() {
        let steps = restore_plan(|view| view != Approvals);

        assert_eq!(steps, [PaneStep::Open { view: Approvals, beside: Anchor::Pane(Decisions) }]);
    }

    #[test]
    fn a_missing_top_pane_opens_below_the_next_one_and_moves_above_it() {
        let steps = restore_plan(|view| view != Decisions);

        assert_eq!(
            steps,
            [
                PaneStep::Open { view: Decisions, beside: Anchor::Pane(Approvals) },
                PaneStep::MoveAbove { view: Decisions, other: Approvals },
            ]
        );
    }

    #[test]
    fn with_only_the_bottom_pane_open_the_others_stack_above_it_in_order() {
        let steps = restore_plan(|view| view == SpecReviews);

        assert_eq!(
            steps,
            [
                PaneStep::Open { view: Decisions, beside: Anchor::Pane(SpecReviews) },
                PaneStep::MoveAbove { view: Decisions, other: SpecReviews },
                PaneStep::Open { view: Approvals, beside: Anchor::Pane(Decisions) },
            ]
        );
    }

    #[test]
    fn with_every_pane_open_nothing_happens() {
        assert!(restore_plan(|_| true).is_empty());
    }
}
