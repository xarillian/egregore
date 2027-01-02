//! Canonical labels managed by Egregore across participating repositories.

use crate::config::TrackerKind;

/// Metadata required to create or reconcile a GitHub label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelSpec {
    pub name: String,
    pub color: &'static str,
    pub description: String,
}

impl LabelSpec {
    /// Returns a label for a name egregore does not define, in the grey GitHub gives a label that an issue introduces.
    #[must_use]
    pub fn plain(name: &str) -> Self {
        Self { name: name.to_owned(), color: "ededed", description: String::new() }
    }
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
        LabelSpec { name: self.name().to_owned(), color: self.color(), description: self.description().to_owned() }
    }

    /// Returns the label specification with the name `names` gives it.
    #[must_use]
    pub fn spec_with(self, names: &LabelNames) -> LabelSpec {
        match self {
            Self::Duplicate => LabelSpec {
                name: names.duplicate().to_owned(),
                color: self.color(),
                description: self.description().to_owned(),
            },
            Self::Triage | Self::UnderSpecified | Self::Implementation | Self::InProgress | Self::Review => self.spec(),
        }
    }
}

/// The names Linear gives its own priorities, highest first.
pub(crate) const LINEAR_PRIORITIES: [&str; 4] = ["Urgent", "High", "Medium", "Low"];

const DEFAULT_PRIORITIES: [&str; 4] = ["p0", "p1", "p2", "p3"];

/// Colors of the priority labels, from the highest priority to the lowest.
const PRIORITY_COLORS: [&str; 4] = ["b60205", "d93f0b", "fbca04", "0e8a16"];

/// An issue's scheduling priority. The derived order puts the highest priority first and `Unset` last, also between
/// projects whose lists differ in length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    /// Position in the project's list of priorities, where 0 is the highest. [`LabelNames`] holds the names.
    Position(usize),
    Unset,
}

/// The names a project gives its priorities, highest first, and its duplicate label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelNames {
    duplicate: String,
    priorities: Vec<String>,
}

impl Default for LabelNames {
    fn default() -> Self {
        Self::new("duplicate".to_owned(), DEFAULT_PRIORITIES.map(str::to_owned).to_vec())
    }
}

impl LabelNames {
    /// Builds the names from a project's `[labels]` table, with `priorities` highest first.
    #[must_use]
    pub fn new(duplicate: String, priorities: Vec<String>) -> Self {
        Self { duplicate, priorities }
    }

    /// Builds the names of a project on Linear, whose priorities are Linear's own.
    #[must_use]
    pub fn on_linear(duplicate: String) -> Self {
        Self::new(duplicate, LINEAR_PRIORITIES.map(str::to_owned).to_vec())
    }

    /// Returns the name of the label marking an already-solved issue.
    #[must_use]
    pub fn duplicate(&self) -> &str {
        &self.duplicate
    }

    /// Returns the name of every priority, highest first.
    #[must_use]
    pub fn priorities(&self) -> &[String] {
        &self.priorities
    }

    /// Returns the name of `priority`, or the last name when its position is past the end of the list. Returns `None`
    /// for `Unset`.
    #[must_use]
    pub fn priority(&self, priority: Priority) -> Option<&str> {
        match priority {
            Priority::Position(position) => {
                self.priorities.get(position).or_else(|| self.priorities.last()).map(String::as_str)
            }
            Priority::Unset => None,
        }
    }

    /// Returns the priority at `position`, or the lowest priority when the list is shorter.
    #[must_use]
    pub fn priority_at(&self, position: usize) -> Priority {
        Priority::Position(position.min(self.priorities.len().saturating_sub(1)))
    }

    /// Parses the name of one of the project's priorities.
    #[must_use]
    pub fn from_name(&self, name: &str) -> Option<Priority> {
        self.priorities.iter().position(|priority| priority == name).map(Priority::Position)
    }

    /// Resolves the highest priority present across an issue's labels, defaulting to `Unset`.
    pub fn from_labels<'a>(&self, labels: impl IntoIterator<Item = &'a str>) -> Priority {
        labels.into_iter().filter_map(|name| self.from_name(name)).min().unwrap_or(Priority::Unset)
    }

    /// Returns the label specification of every priority, under the names the project gives them.
    fn priority_specs(&self) -> impl Iterator<Item = LabelSpec> + '_ {
        let count = self.priorities.len();
        self.priorities.iter().enumerate().filter_map(move |(position, name)| {
            Some(LabelSpec {
                name: name.clone(),
                color: priority_color(position, count)?,
                description: format!("Priority {} of {count}, where 1 is the highest.", position + 1),
            })
        })
    }
}

/// Returns the color of the priority at `position` in a list of `count`, spreading [`PRIORITY_COLORS`] over the list.
fn priority_color(position: usize, count: usize) -> Option<&'static str> {
    let lowest = count.saturating_sub(1).max(1);
    PRIORITY_COLORS.get(position * (PRIORITY_COLORS.len() - 1) / lowest).copied()
}

/// Returns the canonical labels that `egregore sync` manages on a repository whose issues `tracker` holds. Linear has
/// priorities of its own, so a project there gets no priority labels.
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
    if tracker != TrackerKind::Linear {
        specs.extend(names.priority_specs());
    }
    specs
}

#[cfg(test)]
mod tests {
    use super::{LabelNames, canonical_labels};
    use crate::config::TrackerKind;

    fn names(tracker: TrackerKind) -> Vec<String> {
        canonical_labels(tracker, &LabelNames::default()).into_iter().map(|spec| spec.name).collect()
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
        let names =
            LabelNames::new("already-solved".to_owned(), ["urgent", "soon", "later"].map(str::to_owned).to_vec());

        // Execute
        let specs = canonical_labels(TrackerKind::Forgejo, &names);
        let listed: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();

        // Assert
        assert_eq!(listed, ["already-solved", "urgent", "soon", "later"]);
    }

    #[test]
    fn a_project_on_linear_syncs_no_priority_label() {
        // Setup
        let labels = LabelNames::on_linear("already-solved".to_owned());

        // Execute
        let specs = canonical_labels(TrackerKind::Linear, &labels);

        // Assert
        assert!(specs.iter().any(|spec| spec.name == "already-solved"), "{specs:?}");
        assert!(!specs.iter().any(|spec| labels.priorities().contains(&spec.name)), "{specs:?}");
    }

    #[test]
    fn four_priorities_run_from_red_to_green() {
        // Execute
        let specs = canonical_labels(TrackerKind::Forgejo, &LabelNames::default());

        // Assert
        let colors: Vec<&str> = specs.iter().skip(1).map(|spec| spec.color).collect();
        assert_eq!(colors, ["b60205", "d93f0b", "fbca04", "0e8a16"]);
    }
}

#[cfg(test)]
mod properties {
    use std::collections::{BTreeSet, HashSet};

    use proptest::prelude::*;

    use super::{LabelNames, Priority, canonical_labels};
    use crate::config::TrackerKind;

    /// Returns lists of one to twelve different names.
    fn priorities() -> impl Strategy<Value = Vec<String>> {
        prop::collection::btree_set("[a-z]{1,3}", 1..=12)
            .prop_map(|names: BTreeSet<String>| names.into_iter().collect::<Vec<_>>())
            .prop_shuffle()
    }

    fn issue_labels() -> impl Strategy<Value = Vec<String>> {
        prop::collection::vec("[a-z]{1,3}|egregore:triage", 0..8)
    }

    /// Returns a list and an issue's labels, some of which the list names.
    fn listed_and_labelled() -> impl Strategy<Value = (Vec<String>, Vec<String>)> {
        (priorities(), issue_labels()).prop_flat_map(|(listed, others)| {
            let count = listed.len();
            (prop::sample::subsequence(listed.clone(), 0..=count), Just(listed), Just(others))
                .prop_flat_map(|(named, listed, others)| (Just(listed), Just([named, others].concat()).prop_shuffle()))
        })
    }

    fn names(priorities: Vec<String>) -> LabelNames {
        LabelNames::new("duplicate".to_owned(), priorities)
    }

    proptest! {
        #[test]
        fn the_priority_ignores_label_order((listed, labels) in listed_and_labelled()) {
            let names = names(listed);

            let forward = names.from_labels(labels.iter().map(String::as_str));
            let backward = names.from_labels(labels.iter().rev().map(String::as_str));

            prop_assert_eq!(forward, backward);
        }

        #[test]
        fn the_priority_is_the_first_listed_name_that_the_issue_carries((listed, labels) in listed_and_labelled()) {
            let first = listed.iter().find(|name| labels.contains(name)).cloned();
            let names = names(listed);

            let priority = names.from_labels(labels.iter().map(String::as_str));

            prop_assert_eq!(names.priority(priority), first.as_deref());
            prop_assert_eq!(priority == Priority::Unset, first.is_none());
        }

        #[test]
        fn a_list_of_any_length_gives_labels_that_github_accepts(listed in priorities()) {
            let expected = listed.clone();

            let specs = canonical_labels(TrackerKind::GitLab, &names(listed));

            let unique: HashSet<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
            prop_assert_eq!(unique.len(), specs.len());
            prop_assert!(expected.iter().all(|name| unique.contains(name.as_str())));
            for spec in specs {
                prop_assert_eq!(spec.color.len(), 6);
                prop_assert!(spec.color.bytes().all(|byte| byte.is_ascii_hexdigit()));
                prop_assert!(!spec.description.is_empty());
                prop_assert!(spec.description.len() <= 100, "{}", spec.description);
            }
        }
    }
}
