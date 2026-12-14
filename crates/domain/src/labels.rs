//! Canonical labels managed by Egregore across participating repositories.

use crate::config::TrackerKind;

/// Metadata required to create or reconcile a GitHub label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelSpec {
    pub name: String,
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

    /// Returns the label specification with its default name.
    #[must_use]
    pub fn spec(self) -> LabelSpec {
        LabelSpec { name: self.name().to_owned(), color: self.color(), description: self.description() }
    }

    /// Returns the label specification with the name `names` gives it.
    #[must_use]
    pub fn spec_with(self, names: &LabelNames) -> LabelSpec {
        match self {
            Self::Duplicate => {
                LabelSpec { name: names.duplicate().to_owned(), color: self.color(), description: self.description() }
            }
            Self::Triage | Self::UnderSpecified | Self::Implementation | Self::InProgress | Self::Review => {
                self.spec()
            }
        }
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
}

/// The label names a project gives the priority and duplicate labels, which the manifest may rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelNames {
    duplicate: String,
    priorities: [String; 4],
}

impl Default for LabelNames {
    fn default() -> Self {
        Self {
            duplicate: "duplicate".to_owned(),
            priorities: ["p0".to_owned(), "p1".to_owned(), "p2".to_owned(), "p3".to_owned()],
        }
    }
}

impl LabelNames {
    /// Builds the names from a project's `[labels]` table.
    #[must_use]
    pub fn new(duplicate: String, priorities: [String; 4]) -> Self {
        Self { duplicate, priorities }
    }

    /// Returns the name of the label marking an already-solved issue.
    #[must_use]
    pub fn duplicate(&self) -> &str {
        &self.duplicate
    }

    /// Returns the name of `priority`'s label, or `None` for `Unset`.
    #[must_use]
    pub fn priority(&self, priority: Priority) -> Option<&str> {
        match priority {
            Priority::P0 => self.priorities.first().map(String::as_str),
            Priority::P1 => self.priorities.get(1).map(String::as_str),
            Priority::P2 => self.priorities.get(2).map(String::as_str),
            Priority::P3 => self.priorities.get(3).map(String::as_str),
            Priority::Unset => None,
        }
    }

    /// Parses one of the project's priority labels.
    #[must_use]
    pub fn from_name(&self, name: &str) -> Option<Priority> {
        Priority::EXPLICIT.into_iter().find(|priority| self.priority(*priority) == Some(name))
    }

    /// Resolves the highest priority present across an issue's labels, defaulting to `Unset`.
    pub fn from_labels<'a>(&self, labels: impl IntoIterator<Item = &'a str>) -> Priority {
        labels.into_iter().filter_map(|name| self.from_name(name)).min().unwrap_or(Priority::Unset)
    }

    /// Returns the label specifications for the duplicate label and every priority.
    #[must_use]
    pub fn specs(&self) -> Vec<LabelSpec> {
        let mut specs = vec![EgregoreLabel::Duplicate.spec_with(self)];
        specs.extend(Priority::EXPLICIT.into_iter().filter_map(|priority| {
            Some(LabelSpec {
                name: self.priority(priority)?.to_owned(),
                color: priority.color()?,
                description: priority.description()?,
            })
        }));
        specs
    }
}

/// Returns the canonical labels that `egregore sync` manages on a repository whose issues `tracker` holds.
#[must_use]
pub fn canonical_labels(tracker: TrackerKind, names: &LabelNames) -> Vec<LabelSpec> {
    let retired = |label: &EgregoreLabel| {
        let on_github = tracker == TrackerKind::GitHub && EgregoreLabel::RETIRED_ON_GITHUB.contains(label);
        // Forgejo holds every stage in the ledger, so no label carries workflow state there.
        let staged = tracker == TrackerKind::Forgejo && label.name().starts_with("egregore:");
        on_github || staged
    };
    let mut specs: Vec<LabelSpec> =
        EgregoreLabel::ALL.into_iter().filter(|label| !retired(label)).map(|label| label.spec_with(names)).collect();
    specs.extend(Priority::EXPLICIT.into_iter().filter_map(|priority| {
        Some(LabelSpec {
            name: names.priority(priority)?.to_owned(),
            color: priority.color()?,
            description: priority.description()?,
        })
    }));
    specs
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{EgregoreLabel, LabelNames, Priority, canonical_labels};
    use crate::config::TrackerKind;

    fn names(tracker: TrackerKind) -> Vec<String> {
        canonical_labels(tracker, &LabelNames::default()).into_iter().map(|spec| spec.name).collect()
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

        assert!(stage_labels.iter().all(|label| !github.iter().any(|name| name == label)), "{github:?}");
        assert!(github.iter().any(|name| name == "egregore:under-specified"), "{github:?}");
        assert!(stage_labels.iter().all(|label| gitlab.iter().any(|name| name == label)), "{gitlab:?}");
        assert!(!github.iter().any(|name| name == "egregore:awaiting-decision"));
        assert!(!gitlab.iter().any(|name| name == "egregore:awaiting-decision"));
    }

    #[test]
    fn canonical_labels_take_the_names_the_project_chose() {
        // Setup
        let names = LabelNames::new(
            "already-solved".to_owned(),
            ["u0".to_owned(), "u1".to_owned(), "u2".to_owned(), "u3".to_owned()],
        );

        // Execute
        let specs = canonical_labels(TrackerKind::Forgejo, &names);
        let listed: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();

        // Assert
        assert_eq!(listed, ["already-solved", "u0", "u1", "u2", "u3"]);
    }

    #[test]
    fn canonical_labels_have_unique_names_and_valid_colors() {
        let specs = canonical_labels(TrackerKind::GitLab, &LabelNames::default());
        assert_eq!(specs.len(), 10);
        assert_eq!(EgregoreLabel::from_name("egregore:bypass"), None);

        let names: HashSet<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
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
