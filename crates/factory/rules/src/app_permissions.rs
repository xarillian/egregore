//! Permissions the egregore GitHub App needs, and how an installation's grant falls short of them.

use std::collections::BTreeMap;

/// Access an App permission needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessLevel {
    Read,
    Write,
}

impl AccessLevel {
    /// Returns the level as GitHub spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }

    /// Checks whether a level GitHub reports as granted gives this access. A level GitHub adds later gives none.
    #[must_use]
    pub fn is_met_by(self, granted: &str) -> bool {
        match granted {
            "write" | "admin" => true,
            "read" => self == Self::Read,
            _ => false,
        }
    }
}

/// One permission the App needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppPermission {
    /// Label on the App's settings page and in the `token` wiki note.
    pub name: &'static str,
    /// Field in the `permissions` object of GitHub's API.
    pub key: &'static str,
    pub level: AccessLevel,
}

const COMMIT_STATUSES: &str = "statuses";

/// Every permission the App needs, in the order of the table in the `token` wiki note.
pub const REQUIRED_APP_PERMISSIONS: [AppPermission; 8] = [
    AppPermission { name: "Metadata", key: "metadata", level: AccessLevel::Read },
    AppPermission { name: "Contents", key: "contents", level: AccessLevel::Write },
    AppPermission { name: "Issues", key: "issues", level: AccessLevel::Write },
    AppPermission { name: "Pull requests", key: "pull_requests", level: AccessLevel::Write },
    AppPermission { name: "Workflows", key: "workflows", level: AccessLevel::Write },
    AppPermission { name: "Actions", key: "actions", level: AccessLevel::Read },
    AppPermission { name: "Checks", key: "checks", level: AccessLevel::Read },
    AppPermission { name: "Commit statuses", key: COMMIT_STATUSES, level: AccessLevel::Write },
];

/// Returns the permissions to ask for in an agent's token, by API field: those the App needs, with commit statuses only
/// to read, since a status an agent posts could pass its own pull request.
///
/// Each is at the lower of the needed and the `granted` level, and one that the installation lacks is left out, since
/// GitHub refuses a token that asks for more than the grant.
#[must_use]
pub fn agent_permissions(granted: &BTreeMap<String, String>) -> BTreeMap<&'static str, &'static str> {
    REQUIRED_APP_PERMISSIONS
        .iter()
        .filter_map(|permission| {
            let needed = if permission.key == COMMIT_STATUSES { AccessLevel::Read } else { permission.level };
            let has = granted.get(permission.key)?;
            let level = [needed, AccessLevel::Read].into_iter().find(|level| level.is_met_by(has))?;
            Some((permission.key, level.as_str()))
        })
        .collect()
}

/// What GitHub granted the App's installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppGrant {
    /// Granted level of each permission, by API field.
    pub permissions: BTreeMap<String, String>,
    /// Where the operator changes the App's permissions: a URL, or the menu path when the URL is unknown.
    pub settings_page: String,
}

/// Describes each required permission that `granted` lacks or holds below its level, such as
/// `Contents (needs write, has read)` or `Checks (needs read, not granted)`.
#[must_use]
pub fn shortfalls(granted: &BTreeMap<String, String>) -> Vec<String> {
    REQUIRED_APP_PERMISSIONS.iter().filter_map(|needed| describe_shortfall(needed, granted.get(needed.key))).collect()
}

fn describe_shortfall(needed: &AppPermission, granted: Option<&String>) -> Option<String> {
    let has = match granted {
        Some(level) if needed.level.is_met_by(level) => return None,
        Some(level) => format!("has {level}"),
        None => "not granted".to_owned(),
    };
    Some(format!("{} (needs {}, {has})", needed.name, needed.level.as_str()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    use super::{AccessLevel, REQUIRED_APP_PERMISSIONS, agent_permissions, shortfalls};

    const TABLE_HEADER: &str = "| Permission | Level | Used for |";

    fn full_grant() -> BTreeMap<String, String> {
        REQUIRED_APP_PERMISSIONS
            .iter()
            .map(|permission| (permission.key.to_owned(), permission.level.as_str().to_owned()))
            .collect()
    }

    /// Returns the name and level in each row of the note's permission table.
    fn documented_permissions(note: &str) -> Vec<(&str, &str)> {
        note.lines()
            .skip_while(|line| *line != TABLE_HEADER)
            .skip(2)
            .take_while(|line| line.starts_with('|'))
            .map(|row| {
                let mut cells = row.trim_matches('|').split('|').map(str::trim);
                (cells.next().expect("name cell"), cells.next().expect("level cell"))
            })
            .collect()
    }

    #[test]
    fn an_agent_only_reads_commit_statuses_and_gets_every_other_permission_at_the_level_needed_and_granted() {
        // Setup
        let mut granted = full_grant();
        granted.insert("checks".to_owned(), "write".to_owned());
        granted.insert("issues".to_owned(), "read".to_owned());
        granted.insert("administration".to_owned(), "write".to_owned());
        granted.remove("metadata");

        // Execute
        let asked = agent_permissions(&granted);

        // Assert
        let read = ["checks", "issues", "statuses"].map(|key| asked.get(key).copied());
        assert_eq!(read, [Some("read"); 3]);
        let written = ["contents", "pull_requests"].map(|key| asked.get(key).copied());
        assert_eq!(written, [Some("write"); 2]);
        assert_eq!(["administration", "metadata"].map(|key| asked.get(key)), [None; 2]);
    }

    #[test]
    fn the_token_note_lists_exactly_the_permissions_diagnose_checks() {
        // Setup
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/wiki/Commands/token.md");
        let note = fs::read_to_string(path).expect("token note");
        let checked: Vec<(&str, &str)> =
            REQUIRED_APP_PERMISSIONS.iter().map(|permission| (permission.name, permission.level.as_str())).collect();

        // Execute
        let documented = documented_permissions(&note);

        // Assert
        assert_eq!(documented, checked);
    }

    #[test]
    fn write_and_admin_meet_both_levels_read_meets_only_read_and_an_unknown_level_meets_none() {
        // Setup
        let granted = ["read", "write", "admin", "none"];

        // Execute
        let met = granted.map(|level| (AccessLevel::Read.is_met_by(level), AccessLevel::Write.is_met_by(level)));

        // Assert
        assert_eq!(met, [(true, false), (true, true), (true, true), (false, false)]);
    }

    #[test]
    fn a_full_grant_has_no_shortfall() {
        // Setup
        let granted = full_grant();

        // Execute
        let found = shortfalls(&granted);

        // Assert
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_missing_permission_and_one_below_its_level_are_both_shortfalls() {
        // Setup
        let mut granted = full_grant();
        granted.remove("checks");
        granted.insert("contents".to_owned(), "read".to_owned());

        // Execute
        let found = shortfalls(&granted);

        // Assert
        assert_eq!(found, ["Contents (needs write, has read)", "Checks (needs read, not granted)"]);
    }
}
