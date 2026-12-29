//! Builds the GitLab issue queries that list a project under a `[pickup]` filter.

use egregore_factory_rules::labels::LabelNames;
use egregore_factory_rules::pickup::{AssigneeTerm, PickupFilter};

use crate::http::encode_path_segment;

/// Returns one query per assignee and priority pair for the issues passing `filter` and carrying `stage_label`, or at any
/// stage without one. GitLab requires every label in `labels`, so the stage, the required labels and the priority share
/// that one parameter.
pub(super) fn passing_queries(
    filter: &PickupFilter,
    maintainer: Option<&str>,
    stage_label: Option<&str>,
    names: &LabelNames,
) -> Vec<String> {
    let priorities: Vec<Option<&str>> = if filter.priorities().is_empty() {
        vec![None]
    } else {
        filter.priorities().iter().map(|priority| names.priority(*priority)).collect()
    };
    let assignees = filter.assignee_terms(None, maintainer);
    assignees
        .iter()
        .flat_map(|assignee| {
            priorities.iter().map(move |priority| {
                let labels = stage_label
                    .into_iter()
                    .chain(filter.labels().iter().map(String::as_str))
                    .chain(*priority)
                    .map(encode_path_segment)
                    .collect::<Vec<_>>()
                    .join(",");
                let params = (!labels.is_empty())
                    .then(|| format!("labels={labels}"))
                    .into_iter()
                    .chain(excluded_labels(filter))
                    .chain(std::iter::once(assignee_param(*assignee)))
                    .chain(filter.creator().map(|user| format!("author_username={}", encode_path_segment(user))))
                    .chain(filter.raw().map(str::to_owned));
                params.collect::<Vec<_>>().join("&")
            })
        })
        .collect()
}

fn excluded_labels(filter: &PickupFilter) -> Option<String> {
    let excluded = filter.excluded_labels();
    (!excluded.is_empty()).then(|| {
        format!("not[labels]={}", excluded.iter().map(|label| encode_path_segment(label)).collect::<Vec<_>>().join(","))
    })
}

fn assignee_param(assignee: AssigneeTerm<'_>) -> String {
    match assignee {
        AssigneeTerm::Daemon => "scope=assigned_to_me".to_owned(),
        AssigneeTerm::Nobody => "assignee_id=None".to_owned(),
        AssigneeTerm::User(user) => format!("assignee_username={}", encode_path_segment(user)),
    }
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::labels::LabelNames;
    use egregore_factory_rules::pickup::PickupFilter;

    use super::passing_queries;

    #[test]
    fn the_default_asks_once_for_each_of_the_credentials_user_the_maintainer_and_nobody() {
        // Setup
        let filter = PickupFilter::default();

        // Execute
        let queries = passing_queries(&filter, Some("austin"), Some("egregore:implementation"), &LabelNames::default());

        // Assert
        assert_eq!(
            queries,
            [
                "labels=egregore%3Aimplementation&scope=assigned_to_me",
                "labels=egregore%3Aimplementation&assignee_username=austin",
                "labels=egregore%3Aimplementation&assignee_id=None",
            ]
        );
    }

    #[test]
    fn every_setting_reaches_each_query_with_the_raw_filter_last() {
        // Setup
        let manifest = "[tracker]\nkind = \"gitlab\"\n[pickup]\nassignee = [\"alice\"]\nlabels = [\"agent\"]\n\
                        exclude_labels = [\"blocked\", \"wontfix\"]\npriority = [\"p0\", \"p1\"]\ncreator = \"bob\"\n\
                        raw = \"milestone=v2\"";
        let filter = ProjectConfig::parse(manifest).expect("manifest").pickup_filter();

        // Execute
        let queries = passing_queries(&filter, Some("austin"), Some("egregore:triage"), &LabelNames::default());

        // Assert
        let rest = "not[labels]=blocked,wontfix&assignee_username=alice&author_username=bob&milestone=v2";
        assert_eq!(
            queries,
            [format!("labels=egregore%3Atriage,agent,p0&{rest}"), format!("labels=egregore%3Atriage,agent,p1&{rest}")]
        );
    }
}
