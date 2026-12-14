//! Canonical labels managed by Egregore across participating repositories.

use crate::config::TrackerKind;

/// Metadata required to create or reconcile a GitHub label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LabelSpec {
    pub name: &'static str,
    pub color: &'static str,
    pub description: &'static str,
}

/// Lifecycle and review state labels owned by Egregore.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EgregoreLabel {
    Triage,
    UnderSpecified,
    Implementation,
    InProgress,
    Review,
    Duplicate,
}

impl EgregoreLabel {
    /// All standardized factory labels in canonical order. `duplicate` carries no prefix, since it also marks solved issues on a forge that uses no stage labels.
    pub const ALL: [Self; 6] =
        [Self::Triage, Self::UnderSpecified, Self::Implementation, Self::InProgress, Self::Review, Self::Duplicate];

    /// Mutually exclusive stage labels on GitLab, which holds an issue's stage in labels.
    pub const STAGE_LABELS: [Self; 4] = [Self::Triage, Self::UnderSpecified, Self::Implementation, Self::InProgress];

    /// Stage labels GitHub no longer carries, because an issue's status holds its stage there.
    pub const RETIRED_ON_GITHUB: [Self; 3] = [Self::Triage, Self::Implementation, Self::InProgress];

    /// Returns the GitHub label name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Triage => "egregore:triage",
            Self::UnderSpecified => "egregore:under-specified",
            Self::Implementation => "egregore:implementation",
            Self::InProgress => "egregore:in-progress",
            Self::Review => "egregore:review",
            Self::Duplicate => "duplicate",
        }
    }

    /// Returns the six-character hex color without a leading `#`.
    #[must_use]
    pub const fn color(self) -> &'static str {
        match self {
            Self::Triage | Self::Implementation | Self::UnderSpecified => "ffffff",
            Self::InProgress => "1d76db",
            Self::Review => "5319e7",
            Self::Duplicate => "cfd3d7",
        }
    }

    /// Returns the GitHub label description.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Triage => "Issue is ready for an agent to triage.",
            Self::UnderSpecified => "Issue does not meet project requirements to begin implementation.",
            Self::Implementation => "Issue passes triage and is ready to be picked up by a free agent.",
            Self::InProgress => "Issue is claimed by an active worktree and agent.",
            Self::Review => "Runs review triage on the pull request head commit at maintainer request.",
            Self::Duplicate => "Issue was already solved on the default branch and closed without new work.",
        }
    }

    /// Returns the label specification for GitHub synchronization.
    #[must_use]
    pub const fn spec(self) -> LabelSpec {
        LabelSpec { name: self.name(), color: self.color(), description: self.description() }
    }

    /// Parses a GitHub label name into an `EgregoreLabel`, returning `None` for non-factory labels.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|label| label.name() == name)
    }
}

/// Issue scheduling priority ordered from highest (`P0`) to unlabelled (`Unset`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    P0,
    P1,
    P2,
    P3,
    Unset,
}

impl Priority {
    /// All explicit priority labels ordered from highest to lowest.
    pub const EXPLICIT: [Self; 4] = [Self::P0, Self::P1, Self::P2, Self::P3];

    /// Parses a priority label name (`p0` through `p3`), returning `None` for other labels.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "p0" => Some(Self::P0),
            "p1" => Some(Self::P1),
            "p2" => Some(Self::P2),
            "p3" => Some(Self::P3),
            _ => None,
        }
    }

    /// Resolves the highest priority present across an issue's labels, defaulting to `Unset`.
    pub fn from_labels<'a>(labels: impl IntoIterator<Item = &'a str>) -> Self {
        labels.into_iter().filter_map(Self::from_name).min().unwrap_or(Self::Unset)
    }

    /// Returns the GitHub label name, or `None` for `Unset`.
    #[must_use]
    pub const fn name(self) -> Option<&'static str> {
        match self {
            Self::P0 => Some("p0"),
            Self::P1 => Some("p1"),
            Self::P2 => Some("p2"),
            Self::P3 => Some("p3"),
            Self::Unset => None,
        }
    }

    /// Returns the six-character hex color without a leading `#`, or `None` for `Unset`.
    #[must_use]
    pub const fn color(self) -> Option<&'static str> {
        match self {
            Self::P0 => Some("b60205"),
            Self::P1 => Some("d93f0b"),
            Self::P2 => Some("fbca04"),
            Self::P3 => Some("0e8a16"),
            Self::Unset => None,
        }
    }

    /// Returns the GitHub label description, or `None` for `Unset`.
    #[must_use]
    pub const fn description(self) -> Option<&'static str> {
        match self {
            Self::P0 => Some("Priority: urgent."),
            Self::P1 => Some("Priority: high."),
            Self::P2 => Some("Priority: medium."),
            Self::P3 => Some("Priority: low."),
            Self::Unset => None,
        }
    }

    /// Returns the GitHub label specification, or `None` for `Unset`.
    #[must_use]
    pub const fn spec(self) -> Option<LabelSpec> {
        match (self.name(), self.color(), self.description()) {
            (Some(name), Some(color), Some(description)) => Some(LabelSpec { name, color, description }),
            _ => None,
        }
    }
}

/// Returns the canonical labels that `egregore sync` manages on a repository whose issues `tracker` holds.
#[must_use]
pub fn canonical_labels(tracker: TrackerKind) -> Vec<LabelSpec> {
    let retired = |label: &EgregoreLabel| {
        let on_github = tracker == TrackerKind::GitHub && EgregoreLabel::RETIRED_ON_GITHUB.contains(label);
        // Forgejo holds every stage in the ledger, so no label carries workflow state there.
        let staged = tracker == TrackerKind::Forgejo && label.name().starts_with("egregore:");
        on_github || staged
    };
    let mut specs: Vec<LabelSpec> =
        EgregoreLabel::ALL.into_iter().filter(|label| !retired(label)).map(EgregoreLabel::spec).collect();
    specs.extend(Priority::EXPLICIT.into_iter().filter_map(Priority::spec));
    specs
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{EgregoreLabel, Priority, canonical_labels};
    use crate::config::TrackerKind;

    fn names(tracker: TrackerKind) -> Vec<&'static str> {
        canonical_labels(tracker).into_iter().map(|spec| spec.name).collect()
    }

    #[test]
    fn egregore_labels_round_trip_by_name() {
        for label in EgregoreLabel::ALL {
            assert_eq!(EgregoreLabel::from_name(label.name()), Some(label));
        }
        assert_eq!(EgregoreLabel::from_name("bug"), None);
    }

    #[test]
    fn priority_orders_p0_before_p3_and_unset_last() {
        assert!(Priority::P0 < Priority::P1);
        assert!(Priority::P1 < Priority::P2);
        assert!(Priority::P2 < Priority::P3);
        assert!(Priority::P3 < Priority::Unset);
    }

    #[test]
    fn priority_picks_highest_when_multiple_labels_exist() {
        assert_eq!(Priority::from_labels(["egregore:implementation", "p3", "p1"]), Priority::P1);
        assert_eq!(Priority::from_labels(["egregore:triage", "area: parity"]), Priority::Unset);
    }

    #[test]
    fn github_syncs_no_stage_label_while_gitlab_keeps_its_three() {
        let stage_labels = ["egregore:triage", "egregore:implementation", "egregore:in-progress"];

        let github = names(TrackerKind::GitHub);
        let gitlab = names(TrackerKind::GitLab);

        assert!(stage_labels.iter().all(|label| !github.contains(label)), "{github:?}");
        assert!(github.contains(&"egregore:under-specified"), "{github:?}");
        assert!(stage_labels.iter().all(|label| gitlab.contains(label)), "{gitlab:?}");
        assert!(!github.contains(&"egregore:awaiting-decision") && !gitlab.contains(&"egregore:awaiting-decision"));
    }

    #[test]
    fn canonical_labels_have_unique_names_and_valid_colors() {
        let specs = canonical_labels(TrackerKind::GitLab);
        assert_eq!(specs.len(), 10);
        assert_eq!(EgregoreLabel::from_name("egregore:bypass"), None);

        let names: HashSet<&str> = specs.iter().map(|spec| spec.name).collect();
        assert_eq!(names.len(), specs.len());

        for spec in specs {
            assert_eq!(spec.color.len(), 6);
            assert!(spec.color.bytes().all(|byte| byte.is_ascii_hexdigit()));
            assert!(!spec.description.is_empty());
            assert!(spec.description.len() <= 100, "GitHub refuses descriptions over 100 characters: {}", spec.name);
        }
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::Priority;

    fn label() -> impl Strategy<Value = &'static str> {
        prop::sample::select(vec!["p0", "p1", "p2", "p3", "p4", "P1", "bug", "enhancement", "egregore:triage"])
    }

    proptest! {
        #[test]
        fn the_priority_ignores_label_order(labels in prop::collection::vec(label(), 0..8).prop_shuffle()) {
            let mut reversed = labels.clone();
            reversed.reverse();

            prop_assert_eq!(Priority::from_labels(labels), Priority::from_labels(reversed));
        }

        #[test]
        fn the_priority_is_the_highest_priority_label_present(labels in prop::collection::vec(label(), 0..8)) {
            let priority = Priority::from_labels(labels.iter().copied());
            let present: Vec<Priority> = labels.iter().filter_map(|name| Priority::from_name(name)).collect();

            match priority.name() {
                None => prop_assert!(present.is_empty(), "{labels:?}"),
                Some(name) => {
                    prop_assert!(labels.contains(&name), "{labels:?}");
                    prop_assert!(present.iter().all(|other| priority <= *other), "{labels:?}");
                }
            }
        }
    }
}
