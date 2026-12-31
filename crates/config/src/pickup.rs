//! The `[pickup]` manifest section: which unclaimed issues the daemon may list.

use std::fmt;

use schemars::JsonSchema;
use serde::Deserialize;

use crate::config::TrackerKind;
use crate::error::{Error, Result};
use crate::labels::{LabelNames, Priority};

const DAEMON: &str = "@daemon";
const MAINTAINER: &str = "@maintainer";
const NOBODY: &str = "@none";

/// GitHub search qualifiers that would widen or contradict the repository's own listing.
const GITHUB_RESERVED_QUALIFIERS: [&str; 4] = ["repo:", "org:", "user:", "is:"];

/// Forgejo issue query parameters the adapter sets itself for each listing.
const FORGEJO_RESERVED_PARAMETERS: [&str; 7] = ["state", "labels", "type", "q", "page", "limit", "sort"];

/// GitLab issue query parameters the adapter sets itself for each listing.
const GITLAB_RESERVED_PARAMETERS: [&str; 9] = [
    "state",
    "labels",
    "not[labels]",
    "scope",
    "assignee_id",
    "assignee_username",
    "author_username",
    "page",
    "per_page",
];

/// Explains why a project without `[pickup]` does not run.
pub const MISSING_PICKUP: &str = "no [pickup] section: the daemon will not run this project. Add [pickup] with the \
                                  filters it should pick up by, or unfiltered = true to take every issue the tracker \
                                  lists";

/// One entry of `[pickup] assignee`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Assignee {
    /// The account the daemon logs in to the tracker as (`"@daemon"`).
    Daemon,
    /// The project's maintainer (`"@maintainer"`), as `[tracker] maintainer` or the repository owner names them.
    Maintainer,
    /// No assignee at all (`"@none"`).
    Nobody,
    /// A named user: a login on GitHub or GitLab, an email, name or display name on Linear.
    User(String),
}

/// An assignee with `@maintainer` resolved to a user, as an adapter sends it to the tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssigneeTerm<'a> {
    Daemon,
    Nobody,
    User(&'a str),
}

/// Which unclaimed issues the daemon may list, from `[pickup]` in `.agents/egregore.toml`.
///
/// Claimed issues are listed whatever the filter says, so work in flight is never dropped.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PickupFilter {
    /// The manifest's `assignee` list, or `None` for [`DEFAULT_ASSIGNEES`].
    assignees: Option<Vec<Assignee>>,
    labels: Vec<String>,
    excluded_labels: Vec<String>,
    statuses: Vec<String>,
    project: Option<String>,
    priorities: Vec<Priority>,
    /// The names of `priorities`, as the manifest writes them.
    priority_names: Vec<String>,
    creator: Option<String>,
    raw: Option<String>,
    unfiltered: bool,
}

/// Admits only issues assigned to the credentials' user, the maintainer, or nobody, so the daemon never takes an issue
/// someone else holds.
const DEFAULT_ASSIGNEES: &[Assignee] = &[Assignee::Daemon, Assignee::Maintainer, Assignee::Nobody];

/// `[pickup]` as written in the manifest, before validation.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawPickupConfig {
    /// Assignees an issue may have: `@daemon` (the credentials' user), `@maintainer`, `@none`, or a login.
    #[schemars(extend("default" = ["@daemon", "@maintainer", "@none"]))]
    assignee: Option<Vec<String>>,
    /// Labels an issue must all carry.
    labels: Option<Vec<String>>,
    /// Labels that keep an issue out.
    exclude_labels: Option<Vec<String>>,
    /// Tracker statuses an issue may be in.
    status: Option<Vec<String>>,
    /// A Linear project name, or a GitHub Projects board as `OWNER/NUMBER`.
    project: Option<String>,
    /// Priorities an issue may have, by their names in `labels.priority`, such as `p0`. On Linear, `Urgent`, `High`, `Medium`, or `Low`.
    priority: Option<Vec<String>>,
    /// Login of the issue's author.
    creator: Option<String>,
    /// GitHub search qualifiers, GitLab query parameters, or a Linear IssueFilter as JSON.
    raw: Option<String>,
    /// Admits every issue the tracker lists, apart from `assignee`.
    unfiltered: Option<bool>,
}

impl PickupFilter {
    /// Validates `[pickup]` for a tracker of `kind`.
    pub(crate) fn parse(raw: RawPickupConfig, kind: TrackerKind, labels: &LabelNames) -> Result<Self> {
        require_some_filter(&raw)?;
        let priority_names = optional_names(raw.priority.as_deref(), "pickup.priority")?;
        let filter = Self {
            assignees: raw
                .assignee
                .map(|entries| names(&entries, "pickup.assignee")?.into_iter().map(assignee).collect::<Result<_>>())
                .transpose()?,
            labels: optional_names(raw.labels.as_deref(), "pickup.labels")?,
            excluded_labels: optional_names(raw.exclude_labels.as_deref(), "pickup.exclude_labels")?,
            statuses: optional_names(raw.status.as_deref(), "pickup.status")?,
            project: raw.project.map(|p| name(&p, "pickup.project")).transpose()?,
            priorities: priority_names.iter().map(|p| priority(p, labels)).collect::<Result<_>>()?,
            priority_names,
            creator: raw.creator.map(|c| name(&c, "pickup.creator")).transpose()?,
            raw: raw.raw.map(|r| name(&r, "pickup.raw")).transpose()?,
            unfiltered: raw.unfiltered.unwrap_or(false),
        };
        check_for_tracker(&filter, kind)?;
        Ok(filter)
    }

    /// Returns the assignees to send, each user once. `@maintainer` becomes `maintainer` and is left out when there is
    /// none. `@daemon` becomes the `daemon` login when the adapter resolves the daemon's account itself.
    #[must_use]
    pub fn assignee_terms<'a>(&'a self, daemon: Option<&'a str>, maintainer: Option<&'a str>) -> Vec<AssigneeTerm<'a>> {
        let mut terms: Vec<AssigneeTerm<'a>> = Vec::new();
        for entry in self.assignees() {
            let term = match entry {
                Assignee::Daemon => daemon.map_or(AssigneeTerm::Daemon, AssigneeTerm::User),
                Assignee::Nobody => AssigneeTerm::Nobody,
                Assignee::User(user) => AssigneeTerm::User(user),
                Assignee::Maintainer => match maintainer {
                    Some(user) => AssigneeTerm::User(user),
                    None => continue,
                },
            };
            if !terms.iter().any(|seen| same_term(*seen, term)) {
                terms.push(term);
            }
        }
        terms
    }

    /// Returns whether a passing triage assigns an unassigned issue to the daemon's account: only when the manifest
    /// itself lists both `"@daemon"` and `"@none"`, so a default never starts assigning issues on a shared team.
    #[must_use]
    pub fn assigns_viewer_on_ready(&self) -> bool {
        self.assignees.as_ref().is_some_and(|set| set.contains(&Assignee::Daemon) && set.contains(&Assignee::Nobody))
    }

    /// Returns who may hold an unclaimed issue.
    #[must_use]
    pub fn assignees(&self) -> &[Assignee] {
        self.assignees.as_deref().unwrap_or(DEFAULT_ASSIGNEES)
    }

    /// Returns the labels an issue must carry, every one of them.
    #[must_use]
    pub fn labels(&self) -> &[String] {
        &self.labels
    }

    /// Returns the labels an issue must carry none of.
    #[must_use]
    pub fn excluded_labels(&self) -> &[String] {
        &self.excluded_labels
    }

    /// Returns the tracker status names an issue must hold one of, or none to leave status alone.
    #[must_use]
    pub fn statuses(&self) -> &[String] {
        &self.statuses
    }

    /// Returns the Linear project name, or the `OWNER/NUMBER` of a GitHub Projects board.
    #[must_use]
    pub fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }

    /// Returns the priorities an issue must hold one of, or none to leave priority alone.
    #[must_use]
    pub fn priorities(&self) -> &[Priority] {
        &self.priorities
    }

    /// Returns the user who must have opened the issue.
    #[must_use]
    pub fn creator(&self) -> Option<&str> {
        self.creator.as_deref()
    }

    /// Returns the filter in the tracker's own language that an issue must also pass.
    #[must_use]
    pub fn raw(&self) -> Option<&str> {
        self.raw.as_deref()
    }
}

impl fmt::Display for PickupFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let assignees = either(&self.assignees().iter().map(Assignee::to_string).collect::<Vec<_>>());
        if self.unfiltered {
            return write!(
                f,
                "unfiltered: every issue the tracker lists, assigned to {assignees}; claimed issues stay listed"
            );
        }
        let mut parts = vec![format!("assignee {assignees}")];
        let list = |values: &[String]| values.join(", ");
        if !self.labels.is_empty() {
            parts.push(format!("labels all of [{}]", list(&self.labels)));
        }
        if !self.excluded_labels.is_empty() {
            parts.push(format!("excluded labels [{}]", list(&self.excluded_labels)));
        }
        if !self.statuses.is_empty() {
            parts.push(format!("status one of [{}]", list(&self.statuses)));
        }
        if let Some(project) = &self.project {
            parts.push(format!("project {project}"));
        }
        if !self.priority_names.is_empty() {
            parts.push(format!("priority one of [{}]", list(&self.priority_names)));
        }
        if let Some(creator) = &self.creator {
            parts.push(format!("creator {creator}"));
        }
        if let Some(raw) = &self.raw {
            parts.push(format!("raw: {raw}"));
        }
        parts.push("claimed issues stay listed".to_owned());
        f.write_str(&parts.join("; "))
    }
}

impl fmt::Display for Assignee {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Daemon => write!(f, "{DAEMON} (the account the daemon logs in as)"),
            Self::Maintainer => f.write_str(MAINTAINER),
            Self::Nobody => f.write_str("nobody"),
            Self::User(user) => f.write_str(user),
        }
    }
}

/// Joins `["a", "b", "c"]` as `a, b or c`.
fn either(items: &[String]) -> String {
    match items.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        Some((last, _)) => last.clone(),
        None => String::new(),
    }
}

fn same_term(a: AssigneeTerm<'_>, b: AssigneeTerm<'_>) -> bool {
    match (a, b) {
        (AssigneeTerm::User(a), AssigneeTerm::User(b)) => a.eq_ignore_ascii_case(b),
        (a, b) => a == b,
    }
}

/// Refuses a section that filters nothing, and one that both filters and says it takes every issue.
fn require_some_filter(raw: &RawPickupConfig) -> Result<()> {
    let narrows = raw.labels.is_some()
        || raw.exclude_labels.is_some()
        || raw.status.is_some()
        || raw.project.is_some()
        || raw.priority.is_some()
        || raw.creator.is_some()
        || raw.raw.is_some();
    match raw.unfiltered {
        Some(true) if narrows => Err(Error::Config(
            "pickup.unfiltered = true takes every issue the tracker lists, so [pickup] may set only assignee beside it"
                .to_owned(),
        )),
        Some(true) => Ok(()),
        _ if narrows || raw.assignee.is_some() => Ok(()),
        _ => Err(Error::Config(
            "[pickup] sets no filter: name what the daemon picks up, or set unfiltered = true to take every issue the \
             tracker lists"
                .to_owned(),
        )),
    }
}

/// Checks the settings that depend on the tracker: what it cannot filter on, the GitHub project and each tracker's raw
/// filter.
fn check_for_tracker(filter: &PickupFilter, kind: TrackerKind) -> Result<()> {
    match kind {
        TrackerKind::GitLab => refuse_status_and_project(filter, "GitLab")?,
        TrackerKind::Forgejo => refuse_status_and_project(filter, "Forgejo")?,
        TrackerKind::GitHub | TrackerKind::Linear => {}
    }
    if kind == TrackerKind::GitHub
        && let Some(project) = &filter.project
    {
        check_github_project(project)?;
    }
    let Some(raw) = &filter.raw else {
        return Ok(());
    };
    match kind {
        TrackerKind::GitHub => check_github_raw(raw),
        TrackerKind::GitLab => check_query_raw(raw, "GitLab", &GITLAB_RESERVED_PARAMETERS),
        TrackerKind::Forgejo => check_query_raw(raw, "Forgejo", &FORGEJO_RESERVED_PARAMETERS),
        TrackerKind::Linear => linear_raw_filter(raw).map(drop),
    }
}

fn refuse_status_and_project(filter: &PickupFilter, tracker: &str) -> Result<()> {
    if !filter.statuses.is_empty() {
        return Err(Error::Config(format!(
            "pickup.status is not available on {tracker}, whose issues API cannot filter on status: use labels or raw \
             instead"
        )));
    }
    if filter.project.is_some() {
        return Err(Error::Config(format!(
            "pickup.project is not available on {tracker}, where the tracker is already one project: use labels or raw \
             (such as a milestone) instead"
        )));
    }
    Ok(())
}

fn check_github_project(project: &str) -> Result<()> {
    let well_formed = project.split_once('/').is_some_and(|(owner, number)| {
        !owner.is_empty() && !owner.contains(char::is_whitespace) && number.parse::<u64>().is_ok()
    });
    if well_formed {
        Ok(())
    } else {
        Err(Error::Config(format!(
            "pickup.project on GitHub must be a Projects board as OWNER/NUMBER, not `{project}`"
        )))
    }
}

fn check_github_raw(raw: &str) -> Result<()> {
    let reserved = raw
        .split_whitespace()
        .map(|term| term.trim_start_matches(['-', '(']).to_ascii_lowercase())
        .find(|term| GITHUB_RESERVED_QUALIFIERS.iter().any(|qualifier| term.starts_with(qualifier)));
    match reserved {
        Some(term) => Err(Error::Config(format!(
            "pickup.raw may not use `{term}`: the repo:, org:, user: and is: qualifiers would widen or contradict the \
             repository's listing"
        ))),
        None => Ok(()),
    }
}

/// Checks a raw filter written as URL query parameters, as GitLab and Forgejo take it.
fn check_query_raw(raw: &str, tracker: &str, reserved: &[&str]) -> Result<()> {
    for pair in raw.split('&') {
        let Some((key, _)) = pair.split_once('=').filter(|(key, value)| well_formed_query_pair(key, value)) else {
            return Err(Error::Config(format!(
                "pickup.raw on {tracker} must be key=value pairs joined by &, with plain keys and URL-safe values, not \
                 `{raw}`"
            )));
        };
        if reserved.contains(&key.trim_end_matches("[]")) {
            return Err(Error::Config(format!(
                "pickup.raw may not set `{key}`, which egregore sets itself; use the named [pickup] settings instead"
            )));
        }
    }
    Ok(())
}

/// Accepts a key of letters, digits, `_`, `[` and `]`, so an encoded key cannot slip past the reserved list, and a value
/// that needs no encoding, since the pair goes into the URL as written.
fn well_formed_query_pair(key: &str, value: &str) -> bool {
    !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '[' | ']'))
        && value.chars().all(|c| c.is_ascii_alphanumeric() || "-_.~%,:[]".contains(c))
}

/// Parses a Linear raw filter, which must be an `IssueFilter` JSON object.
///
/// # Errors
///
/// Returns [`Error::Config`] when `raw` is not a JSON object.
pub fn linear_raw_filter(raw: &str) -> Result<serde_json::Value> {
    match serde_json::from_str(raw) {
        Ok(value @ serde_json::Value::Object(_)) => Ok(value),
        _ => Err(Error::Config(format!("pickup.raw on Linear must be an IssueFilter JSON object, not `{raw}`"))),
    }
}

fn assignee(entry: String) -> Result<Assignee> {
    match entry.as_str() {
        DAEMON => Ok(Assignee::Daemon),
        MAINTAINER => Ok(Assignee::Maintainer),
        NOBODY => Ok(Assignee::Nobody),
        other if other.starts_with('@') => Err(Error::Config(format!(
            "pickup.assignee entry `{other}` is not one of {DAEMON}, {MAINTAINER} or {NOBODY}; write a user without @"
        ))),
        _ => Ok(Assignee::User(entry)),
    }
}

fn priority(name: &str, labels: &LabelNames) -> Result<Priority> {
    labels.from_name(name).ok_or_else(|| {
        Error::Config(format!("pickup.priority entry `{name}` is not one of {}", labels.priorities().join(", ")))
    })
}

fn optional_names(values: Option<&[String]>, field: &str) -> Result<Vec<String>> {
    values.map_or_else(|| Ok(Vec::new()), |values| names(values, field))
}

/// Trims each entry of the list `field`, which must name at least one value, refusing a blank entry.
pub(crate) fn names(values: &[String], field: &str) -> Result<Vec<String>> {
    if values.is_empty() {
        return Err(Error::Config(format!("{field} must list at least one value; leave it out instead")));
    }
    values.iter().map(|value| name(value, field)).collect()
}

fn name(value: &str, field: &str) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(Error::Config(format!("{field} must not be blank")));
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::{Assignee, AssigneeTerm, PickupFilter, RawPickupConfig};
    use crate::config::{ProjectConfig, TrackerKind};
    use crate::error::{Error, Result};
    use crate::labels::{LabelNames, Priority};

    fn parse(toml: &str, kind: TrackerKind) -> Result<PickupFilter> {
        let raw: RawPickupConfig = toml::from_str(toml).map_err(|err| Error::Config(err.to_string()))?;
        PickupFilter::parse(raw, kind, &LabelNames::default())
    }

    fn refusal(toml: &str, kind: TrackerKind) -> String {
        parse(toml, kind).expect_err("refused").to_string()
    }

    const EVERY_KEY: &str = "assignee = [\" alice \", \"@none\"]\nlabels = [\"agent\"]\nexclude_labels = [\"blocked\"]\n\
                             status = [\"Todo\"]\nproject = \"acme/7\"\npriority = [\"p0\", \"p1\"]\n\
                             creator = \"bob\"\nraw = 'milestone:\"v2\"'";

    #[test]
    fn every_key_parses_trimmed() {
        let filter = parse(EVERY_KEY, TrackerKind::GitHub).expect("every key");

        assert_eq!(filter.assignees(), [Assignee::User("alice".to_owned()), Assignee::Nobody]);
        assert_eq!(filter.labels(), ["agent"]);
        assert_eq!(filter.excluded_labels(), ["blocked"]);
        assert_eq!(filter.statuses(), ["Todo"]);
        assert_eq!(filter.project(), Some("acme/7"));
        assert_eq!(filter.priorities(), [Priority::Position(0), Priority::Position(1)]);
        assert_eq!(filter.creator(), Some("bob"));
        assert_eq!(filter.raw(), Some("milestone:\"v2\""));
    }

    #[test]
    fn without_an_assignee_the_filter_takes_the_credentials_user_the_maintainer_or_nobody() {
        let filter = parse("labels = [\"agent\"]", TrackerKind::GitHub).expect("labels only");

        assert_eq!(filter.assignees(), [Assignee::Daemon, Assignee::Maintainer, Assignee::Nobody]);
    }

    #[test]
    fn the_maintainer_resolves_to_a_user_and_a_repeated_user_is_sent_once() {
        let filter = parse("assignee = [\"@daemon\", \"@maintainer\", \"Austin\", \"@none\"]", TrackerKind::GitHub)
            .expect("assignees");

        assert_eq!(
            filter.assignee_terms(None, Some("austin")),
            [AssigneeTerm::Daemon, AssigneeTerm::User("austin"), AssigneeTerm::Nobody]
        );
        assert_eq!(
            filter.assignee_terms(None, None),
            [AssigneeTerm::Daemon, AssigneeTerm::User("Austin"), AssigneeTerm::Nobody]
        );
        assert_eq!(
            filter.assignee_terms(Some("AUSTIN"), Some("austin")),
            [AssigneeTerm::User("AUSTIN"), AssigneeTerm::Nobody],
            "the credentials' login and the maintainer are one user"
        );
    }

    #[test]
    fn unfiltered_stands_alone_or_beside_an_assignee() {
        assert!(parse("unfiltered = true", TrackerKind::GitHub).is_ok());
        assert!(parse("unfiltered = true\nassignee = [\"@daemon\"]", TrackerKind::GitHub).is_ok());

        let err = refusal("unfiltered = true\nlabels = [\"agent\"]", TrackerKind::GitHub);

        assert!(err.contains("unfiltered = true"), "{err}");
    }

    #[test]
    fn a_section_that_filters_nothing_is_refused_naming_unfiltered() {
        for toml in ["", "unfiltered = false"] {
            let err = refusal(toml, TrackerKind::GitHub);
            assert!(err.contains("unfiltered = true"), "{toml:?}: {err}");
        }
    }

    #[test]
    fn blank_entries_empty_lists_and_unknown_values_are_refused() {
        for toml in [
            "labels = [\" \"]",
            "labels = []",
            "creator = \"\"",
            "assignee = [\"@nobody\"]",
            "priority = [\"p4\"]",
            "colour = \"red\"",
        ] {
            let raw: std::result::Result<RawPickupConfig, _> = toml::from_str(toml);
            let refused =
                raw.map_or(true, |raw| PickupFilter::parse(raw, TrackerKind::GitHub, &LabelNames::default()).is_err());
            assert!(refused, "{toml}");
        }
    }

    #[test]
    fn gitlab_and_forgejo_refuse_status_and_project() {
        for (kind, name) in [(TrackerKind::GitLab, "GitLab"), (TrackerKind::Forgejo, "Forgejo")] {
            // Execute
            let status = refusal("status = [\"Doing\"]", kind);
            let project = refusal("project = \"Factory\"", kind);

            // Assert
            assert!(status.contains(&format!("pickup.status is not available on {name}")), "{status}");
            assert!(project.contains(&format!("pickup.project is not available on {name}")), "{project}");
        }
    }

    #[test]
    fn a_github_project_must_be_owner_and_number() {
        assert!(parse("project = \"acme/7\"", TrackerKind::GitHub).is_ok());
        assert!(refusal("project = \"Factory\"", TrackerKind::GitHub).contains("OWNER/NUMBER"));
    }

    #[test]
    fn each_tracker_refuses_a_raw_filter_that_is_not_its_own_language_or_widens_the_listing() {
        assert!(refusal("raw = \"repo:acme/other\"", TrackerKind::GitHub).contains("repo:"));
        assert!(refusal("raw = \"-is:pr\"", TrackerKind::GitHub).contains("is:"));
        assert!(refusal("raw = \"state=closed\"", TrackerKind::GitLab).contains("`state`"));
        assert!(refusal("raw = \"(repo:other/x)\"", TrackerKind::GitHub).contains("repo:"));
        assert!(refusal("raw = \"assignee_username[]=x\"", TrackerKind::GitLab).contains("`assignee_username[]`"));
        assert!(refusal("raw = \"%73tate=all\"", TrackerKind::GitLab).contains("plain keys"));
        assert!(refusal("raw = \"milestone=v 2\"", TrackerKind::GitLab).contains("URL-safe values"));
        assert!(parse("raw = \"milestone=v2&my_reaction_emoji=star\"", TrackerKind::GitLab).is_ok());
        assert!(refusal("raw = \"milestone\"", TrackerKind::GitLab).contains("key=value"));
        assert!(refusal("raw = \"[1]\"", TrackerKind::Linear).contains("JSON object"));

        assert!(parse("raw = \"milestone=v2&weight=3\"", TrackerKind::GitLab).is_ok());
        assert!(parse("raw = '{\"estimate\": {\"eq\": 3}}'", TrackerKind::Linear).is_ok());
    }

    #[test]
    fn a_triage_pass_assigns_the_viewer_only_when_the_manifest_lists_me_and_nobody() {
        let explicit = parse("assignee = [\"@daemon\", \"@none\"]", TrackerKind::Linear).expect("explicit");
        let defaulted = parse("labels = [\"agent\"]", TrackerKind::Linear).expect("default");
        let mine = parse("assignee = [\"@daemon\"]", TrackerKind::Linear).expect("mine");

        assert!(explicit.assigns_viewer_on_ready());
        assert!(!defaulted.assigns_viewer_on_ready());
        assert!(!mine.assigns_viewer_on_ready());
        assert!(!PickupFilter::default().assigns_viewer_on_ready());
    }

    #[test]
    fn the_description_names_every_setting_in_force() {
        let filter = parse(EVERY_KEY, TrackerKind::GitHub).expect("every key");

        assert_eq!(
            filter.to_string(),
            "assignee alice or nobody; labels all of [agent]; excluded labels [blocked]; status one of [Todo]; \
             project acme/7; priority one of [p0, p1]; creator bob; raw: milestone:\"v2\"; claimed issues stay listed"
        );
    }

    #[test]
    fn the_unfiltered_description_says_so_and_names_the_assignees() {
        let filter = parse("unfiltered = true", TrackerKind::GitHub).expect("unfiltered");

        assert_eq!(
            filter.to_string(),
            "unfiltered: every issue the tracker lists, assigned to @daemon (the account the daemon logs in as), \
             @maintainer or nobody; claimed issues stay listed"
        );
    }

    fn drafted(tracker: &str, pickup: serde_json::Value) -> Result<ProjectConfig> {
        ProjectConfig::parse(&format!("[tracker]\nkind = \"{tracker}\"\n"))?.with_pickup(pickup)
    }

    #[test]
    fn a_drafted_table_is_refused_as_the_manifest_refuses_it() {
        for (tracker, pickup, reason) in [
            ("github", json!({}), "sets no filter"),
            ("github", json!({ "colour": "red" }), "unknown field `colour`"),
            ("github", json!({ "unfiltered": true, "labels": ["agent"] }), "may set only assignee beside it"),
            ("gitlab", json!({ "status": ["Todo"] }), "not available on GitLab"),
        ] {
            let refused = drafted(tracker, pickup).expect_err("refused").to_string();
            assert!(refused.contains(reason), "{refused}");
        }
    }

    proptest! {
        #[test]
        fn a_drafted_table_gives_the_filter_that_the_same_table_in_the_manifest_gives(
            assignee in proptest::option::of(proptest::sample::subsequence(vec!["@daemon", "@none", "alice"], 1..=3)),
            labels in proptest::option::of(proptest::collection::vec("[a-z]{1,8}", 1..3)),
            exclude_labels in proptest::option::of(proptest::collection::vec("[a-z]{1,8}", 1..3)),
            status in proptest::option::of(Just(["Todo"])),
            project in proptest::option::of(Just("acme/7")),
            priority in proptest::option::of(proptest::sample::subsequence(vec!["p0", "p1", "p2"], 1..=3)),
            creator in proptest::option::of("[a-z]{1,8}"),
            raw in proptest::option::of(Just("milestone:\"v2\"")),
            unfiltered in proptest::option::of(any::<bool>()),
        ) {
            // Setup
            let mut table = json!({
                "assignee": assignee, "labels": labels, "exclude_labels": exclude_labels, "status": status,
                "project": project, "priority": priority, "creator": creator, "raw": raw, "unfiltered": unfiltered,
            });
            table.as_object_mut().expect("table").retain(|_, value| !value.is_null());
            let manifest = toml::to_string(&json!({ "pickup": table })).expect("manifest");

            // Execute
            let written = ProjectConfig::parse(&manifest).map(|config| config.pickup).map_err(|err| err.to_string());
            let drafted = drafted("github", table).map(|config| config.pickup).map_err(|err| err.to_string());

            // Assert
            prop_assert_eq!(drafted, written);
        }
    }
}
