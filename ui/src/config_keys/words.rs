//! What the window says about a key.
use egregore_client::{KeyLoss, KeyPage, KeyRow, KeySource, PasswordManager};

/// Returns what the page calls the key `name`.
pub(super) fn label(name: &str) -> &str {
    match name {
        "TYPESAFE_API_KEY" => "Jev",
        "FORGEJO_TOKEN" => "Forgejo",
        "GITLAB_TOKEN" => "GitLab",
        "LINEAR_CLIENT_ID" => "Linear app ID",
        "LINEAR_CLIENT_SECRET" => "Linear app secret",
        "LINEAR_API_KEY" => "Linear",
        "GH_TOKEN" => "GitHub",
        "RESEND_API_KEY" => "Resend",
        name => name,
    }
}

/// Where a key is kept, as its row shows it.
#[derive(Debug, PartialEq)]
pub(super) enum Kept {
    Words(&'static str),
    /// A password manager reference, in the code font.
    Reference(String),
}

pub(super) fn kept(source: &KeySource) -> Kept {
    match source {
        KeySource::Environment => Kept::Words("In the environment"),
        KeySource::SecretsFile => Kept::Words("In secrets.env"),
        KeySource::Reference { text, .. } => Kept::Reference(text.clone()),
        KeySource::Keyring => Kept::Words("In the keyring"),
        KeySource::GhLogin => Kept::Words("From the gh login"),
    }
}

/// Whether the page can remove the key: it is in the keyring or in `secrets.env`.
pub(super) fn is_stored(row: &KeyRow) -> bool {
    row.source
        .iter()
        .chain(&row.unread)
        .chain(&row.overrides)
        .any(|source| !matches!(source, KeySource::Environment | KeySource::GhLogin))
}

/// Returns what says that the source in force hides one that the page changes, or stands in for one that was not read.
pub(super) fn override_note(row: &KeyRow) -> Option<String> {
    if let (Some(_), Some(KeySource::Reference { text, .. })) = (&row.source, &row.unread) {
        return Some(format!("egregore has not read {text}, so it uses this key."));
    }
    if row.overrides.is_empty() {
        return None;
    }
    match row.source.as_ref()? {
        KeySource::Environment => Some(format!("{} in the environment overrides this key.", row.name)),
        KeySource::SecretsFile | KeySource::Reference { .. } => {
            Some("secrets.env overrides the key in the keyring.".to_owned())
        }
        KeySource::Keyring | KeySource::GhLogin => None,
    }
}

/// Returns the password manager that has to be unlocked before the daemon can read the key.
pub(super) fn locked_in(row: &KeyRow) -> Option<PasswordManager> {
    match &row.unread {
        Some(KeySource::Reference { manager, .. }) if !row.needs.is_empty() => Some(*manager),
        _ => None,
    }
}

/// Returns the projects that need the key, each once, by the short names of the Config page: without the owner, unless
/// another project has the same name.
pub(super) fn projects(page: &KeyPage, row: &KeyRow) -> Vec<String> {
    projects_that(page, row, |_| true)
}

fn projects_that(page: &KeyPage, row: &KeyRow, is_wanted: impl Fn(KeyLoss) -> bool) -> Vec<String> {
    let mut names = Vec::new();
    for need in row.needs.iter().filter(|need| is_wanted(need.loss)) {
        let Some(name) = need.project.as_ref().map(|project| short_name(page, project)) else { continue };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn short_name(page: &KeyPage, project: &str) -> String {
    let last = |project: &str| project.rsplit('/').next().unwrap_or(project).to_owned();
    let mut all = page.rows.iter().flat_map(|row| &row.needs).filter_map(|need| need.project.as_deref());
    let is_shared = all.any(|other| other != project && last(other) == last(project));
    if is_shared { project.to_owned() } else { last(project) }
}

/// Returns the lines that name the keys in `manager`, and the line that says what stops without them.
pub(super) fn request(page: &KeyPage, manager: PasswordManager) -> (Vec<String>, String) {
    let locked: Vec<&KeyRow> = page.rows.iter().filter(|row| locked_in(row) == Some(manager)).collect();
    let needs = locked.iter().map(|row| {
        let key = label(&row.name);
        match projects(page, row).as_slice() {
            [] => format!("The morning digest needs the {key} key."),
            [project] => format!("{project} needs the {key} key."),
            projects => format!("{} need the {key} key.", projects.join(" and ")),
        }
    });
    let mut losses = Vec::new();
    for row in &locked {
        if let Some(place) = stand_in(row) {
            losses.push(format!("egregore uses the {} key {place}", label(&row.name)));
            continue;
        }
        for loss in [KeyLoss::Triage, KeyLoss::Agents, KeyLoss::Snags, KeyLoss::Digest] {
            if row.needs.iter().any(|need| need.loss == loss) {
                let stops = without(loss, &projects_that(page, row, |own| own == loss).join(" and "));
                if !losses.contains(&stops) {
                    losses.push(stops);
                }
            }
        }
    }
    let skipped = format!("If you skip, {}. You can unlock it later in Config, under Keys.", losses.join(", and "));
    (needs.collect(), skipped)
}

/// Returns where the key comes from while its password manager stays locked, if from anywhere.
fn stand_in(row: &KeyRow) -> Option<&'static str> {
    match row.source.as_ref()? {
        KeySource::Keyring => Some("in the keyring"),
        KeySource::GhLogin => Some("from the gh login"),
        KeySource::Environment | KeySource::SecretsFile | KeySource::Reference { .. } => None,
    }
}

fn without(loss: KeyLoss, projects: &str) -> String {
    match loss {
        KeyLoss::Triage => format!("Jev cannot judge the work in {projects}"),
        KeyLoss::Agents => format!("agents cannot work on {projects}"),
        KeyLoss::Snags => format!("agents' snags are not filed for {projects}"),
        KeyLoss::Digest => "no digest is emailed".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{is_stored, locked_in, override_note, request};
    use egregore_client::{KeyLoss, KeyNeed, KeyPage, KeyRow, KeySource, KeyState, PasswordManager};

    fn locked(name: &str, needs: &[(Option<&str>, KeyLoss)]) -> KeyRow {
        let needs = needs.iter().map(|(project, loss)| KeyNeed { project: project.map(str::to_owned), loss: *loss });
        let source = KeySource::Reference { manager: PasswordManager::Bitwarden, text: "bw://entry".into() };
        KeyRow {
            name: name.into(),
            needs: needs.collect(),
            state: KeyState::Locked,
            source: None,
            unread: Some(source),
            overrides: Vec::new(),
            failure: None,
        }
    }

    #[test]
    fn the_request_names_each_key_who_needs_it_and_what_stops_without_it() {
        // Setup
        let rows = vec![
            locked("TYPESAFE_API_KEY", &[(Some("acme/app"), KeyLoss::Triage), (Some("acme/web"), KeyLoss::Triage)]),
            locked("FORGEJO_TOKEN", &[(Some("acme/web"), KeyLoss::Agents), (Some("other/web"), KeyLoss::Snags)]),
            locked("RESEND_API_KEY", &[(None, KeyLoss::Digest)]),
        ];
        let page = KeyPage { rows, ..KeyPage::default() };

        // Execute
        let (needs, skipped) = request(&page, PasswordManager::Bitwarden);

        // Assert
        assert_eq!(
            needs,
            [
                "app and acme/web need the Jev key.",
                "acme/web and other/web need the Forgejo key.",
                "The morning digest needs the Resend key.",
            ]
        );
        assert_eq!(
            skipped,
            "If you skip, Jev cannot judge the work in app and acme/web, and agents cannot work on acme/web, and \
             agents' snags are not filed for other/web, and no digest is emailed. You can unlock it later in Config, \
             under Keys."
        );
    }

    #[test]
    fn a_reference_that_was_not_read_shows_beside_the_key_that_stands_in_for_it() {
        // Setup
        let row = KeyRow {
            state: KeyState::Set,
            source: Some(KeySource::GhLogin),
            ..locked("GH_TOKEN", &[(Some("acme/app"), KeyLoss::Agents)])
        };
        let page = KeyPage { rows: vec![row.clone()], ..KeyPage::default() };

        // Execute
        let shown = (override_note(&row), is_stored(&row), locked_in(&row));
        let (needs, skipped) = request(&page, PasswordManager::Bitwarden);

        // Assert
        let note = "egregore has not read bw://entry, so it uses this key.".to_owned();
        assert_eq!(shown, (Some(note), true, Some(PasswordManager::Bitwarden)));
        assert_eq!(needs, ["app needs the GitHub key."]);
        assert_eq!(
            skipped,
            "If you skip, egregore uses the GitHub key from the gh login. You can unlock it later in Config, under Keys."
        );
    }

    #[test]
    fn a_row_says_which_source_hides_the_one_that_the_page_changes() {
        let by_environment = Some("GH_TOKEN in the environment overrides this key.");
        let by_file = Some("secrets.env overrides the key in the keyring.");
        for (source, overrides, note, stored) in [
            (KeySource::Environment, vec![], None, false),
            (KeySource::Environment, vec![KeySource::Keyring], by_environment, true),
            (KeySource::SecretsFile, vec![KeySource::Keyring], by_file, true),
            (KeySource::Keyring, vec![], None, true),
            (KeySource::GhLogin, vec![], None, false),
        ] {
            // Setup
            let row = KeyRow {
                source: Some(source),
                unread: None,
                overrides,
                state: KeyState::Set,
                ..locked("GH_TOKEN", &[])
            };

            // Execute
            let shown = (override_note(&row), is_stored(&row));

            // Assert
            assert_eq!(shown, (note.map(str::to_owned), stored), "{row:?}");
        }
    }
}
