//! Builds the GitHub issue searches that list a repository under a `[pickup]` filter.

use egregore_factory_rules::issue_status::IssueStatus;
use egregore_factory_rules::labels::LabelNames;
use egregore_factory_rules::pickup::{AssigneeTerm, PickupFilter};
use egregore_factory_rules::ports::RepoId;

/// Returns the searches that together list `repo`'s open issues: one for claimed issues, which skip the filter, then
/// one per assignee and status pair for unclaimed issues. `assignees` must already name the credentials' own login in
/// place of `@daemon`, since GitHub search may not resolve its own `@me` under an App installation token.
pub(super) fn searches(
    filter: &PickupFilter,
    repo: &RepoId,
    assignees: &[AssigneeTerm<'_>],
    names: &LabelNames,
) -> Vec<String> {
    let base = open_issues(repo);
    let claimed = format!(
        "{base} -status:{} -status:{}",
        qualified(IssueStatus::Backlog.name()),
        qualified(IssueStatus::Todo.name())
    );
    let statuses: Vec<&str> = if filter.statuses().is_empty() {
        vec![IssueStatus::Todo.name()]
    } else {
        filter.statuses().iter().map(String::as_str).collect()
    };
    std::iter::once(claimed).chain(filtered_searches(filter, repo, assignees, names, &statuses)).collect()
}

/// Returns the searches that together list `repo`'s open issues passing `filter`, one per assignee. They name no status,
/// so an issue at any stage is found. `assignees` are those of [`searches`].
pub(super) fn passing_searches(
    filter: &PickupFilter,
    repo: &RepoId,
    assignees: &[AssigneeTerm<'_>],
    names: &LabelNames,
) -> Vec<String> {
    filtered_searches(filter, repo, assignees, names, &[])
}

/// Returns the searches of [`passing_searches`], narrowed to the statuses of `filter` when it sets any, one per assignee
/// and status pair.
pub(super) fn counted_searches(
    filter: &PickupFilter,
    repo: &RepoId,
    assignees: &[AssigneeTerm<'_>],
    names: &LabelNames,
) -> Vec<String> {
    let statuses: Vec<&str> = filter.statuses().iter().map(String::as_str).collect();
    filtered_searches(filter, repo, assignees, names, &statuses)
}

/// Returns one search per assignee and status pair, or one per assignee without `statuses`.
fn filtered_searches(
    filter: &PickupFilter,
    repo: &RepoId,
    assignees: &[AssigneeTerm<'_>],
    names: &LabelNames,
    statuses: &[&str],
) -> Vec<String> {
    let narrowing = narrowing_terms(filter, names);
    let mut status_terms: Vec<Option<String>> =
        statuses.iter().map(|status| Some(format!("status:{}", qualified(status)))).collect();
    if status_terms.is_empty() {
        status_terms.push(None);
    }
    let search = |status: Option<&String>, assignee: AssigneeTerm<'_>| {
        let terms = std::iter::once(open_issues(repo)).chain(status.cloned()).chain([assignee_term(assignee)]);
        terms.chain(narrowing.iter().cloned()).collect::<Vec<_>>().join(" ")
    };
    assignees.iter().flat_map(|assignee| status_terms.iter().map(|status| search(status.as_ref(), *assignee))).collect()
}

fn open_issues(repo: &RepoId) -> String {
    format!("repo:{repo} is:issue is:open")
}

/// Returns the qualifiers every filtered search carries, with the raw filter last.
fn narrowing_terms(filter: &PickupFilter, names: &LabelNames) -> Vec<String> {
    let labels = filter.labels().iter().map(|label| format!("label:{}", qualified(label)));
    let excluded = filter.excluded_labels().iter().map(|label| format!("-label:{}", qualified(label)));
    let priorities: Vec<String> =
        filter.priorities().iter().filter_map(|priority| names.priority(*priority)).map(qualified).collect();
    // A comma inside one label qualifier means any of the labels.
    let priority = (!priorities.is_empty()).then(|| format!("label:{}", priorities.join(",")));
    let creator = filter.creator().map(|login| format!("author:{}", qualified(login)));
    let project = filter.project().map(|board| format!("project:{board}"));
    labels
        .chain(excluded)
        .chain(priority)
        .chain(creator)
        .chain(project)
        .chain(filter.raw().map(str::to_owned))
        .collect()
}

fn assignee_term(assignee: AssigneeTerm<'_>) -> String {
    match assignee {
        AssigneeTerm::Daemon => "assignee:@me".to_owned(),
        AssigneeTerm::Nobody => "no:assignee".to_owned(),
        AssigneeTerm::User(login) => format!("assignee:{}", qualified(login)),
    }
}

/// Quotes a qualifier value that holds a space, a comma or a quote, so search reads it as one value.
fn qualified(value: &str) -> String {
    if value.contains(|c: char| c.is_whitespace() || c == ',' || c == '"') {
        format!("\"{}\"", value.replace('"', ""))
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::pickup::{AssigneeTerm, PickupFilter};
    use egregore_factory_rules::ports::RepoId;

    use egregore_factory_rules::labels::LabelNames;

    use super::searches;

    fn repo() -> RepoId {
        RepoId::parse("acme/app").expect("repo")
    }

    fn filter(pickup: &str) -> PickupFilter {
        ProjectConfig::parse(&format!("[pickup]\n{pickup}")).expect("manifest").pickup_filter()
    }

    #[test]
    fn the_default_lists_claimed_issues_then_todo_issues_for_each_assignee() {
        // Setup
        let assignees = [AssigneeTerm::User("egregore[bot]"), AssigneeTerm::User("austin"), AssigneeTerm::Nobody];

        // Execute
        let searches = searches(&PickupFilter::default(), &repo(), &assignees, &LabelNames::default());

        // Assert
        assert_eq!(
            searches,
            [
                "repo:acme/app is:issue is:open -status:Backlog -status:Todo",
                "repo:acme/app is:issue is:open status:Todo assignee:egregore[bot]",
                "repo:acme/app is:issue is:open status:Todo assignee:austin",
                "repo:acme/app is:issue is:open status:Todo no:assignee",
            ]
        );
    }

    #[test]
    fn every_setting_reaches_each_unclaimed_search_with_the_raw_filter_last() {
        // Setup
        let pickup = filter(
            "assignee = [\"alice\", \"@none\"]\nlabels = [\"agent\", \"good first\"]\nexclude_labels = [\"blocked\"]\n\
             status = [\"Todo\", \"In progress\"]\nproject = \"acme/7\"\npriority = [\"p0\", \"p1\"]\ncreator = \"bob\"\n\
             raw = 'milestone:\"v2\"'",
        );

        // Execute
        let searches =
            searches(&pickup, &repo(), &[AssigneeTerm::User("alice"), AssigneeTerm::Nobody], &LabelNames::default());

        // Assert
        let rest =
            "label:agent label:\"good first\" -label:blocked label:p0,p1 author:bob project:acme/7 milestone:\"v2\"";
        assert_eq!(
            searches,
            [
                "repo:acme/app is:issue is:open -status:Backlog -status:Todo".to_owned(),
                format!("repo:acme/app is:issue is:open status:Todo assignee:alice {rest}"),
                format!("repo:acme/app is:issue is:open status:\"In progress\" assignee:alice {rest}"),
                format!("repo:acme/app is:issue is:open status:Todo no:assignee {rest}"),
                format!("repo:acme/app is:issue is:open status:\"In progress\" no:assignee {rest}"),
            ]
        );
    }

    #[test]
    fn a_priority_name_with_a_space_is_quoted() {
        // Setup
        let manifest = "[labels]\npriority = [\"right now\", \"soon\"]\n[pickup]\npriority = [\"right now\", \"soon\"]";
        let config = ProjectConfig::parse(manifest).expect("manifest");

        // Execute
        let searches = searches(&config.pickup_filter(), &repo(), &[AssigneeTerm::Nobody], &config.labels);

        // Assert
        assert!(searches[1].ends_with("label:\"right now\",soon"), "{searches:?}");
    }
}
