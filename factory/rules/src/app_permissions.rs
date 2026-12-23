//! Permissions the egregore GitHub App needs, and how an installation's grant falls short of them.

use std::collections::BTreeMap;
use std::fmt;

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

/// Every permission the App needs, in the order of the table in the `token` wiki note.
pub const REQUIRED_APP_PERMISSIONS: [AppPermission; 8] = [
    AppPermission { name: "Metadata", key: "metadata", level: AccessLevel::Read },
    AppPermission { name: "Contents", key: "contents", level: AccessLevel::Write },
    AppPermission { name: "Issues", key: "issues", level: AccessLevel::Write },
    AppPermission { name: "Pull requests", key: "pull_requests", level: AccessLevel::Write },
    AppPermission { name: "Workflows", key: "workflows", level: AccessLevel::Write },
    AppPermission { name: "Actions", key: "actions", level: AccessLevel::Read },
    AppPermission { name: "Checks", key: "checks", level: AccessLevel::Read },
    AppPermission { name: "Commit statuses", key: "statuses", level: AccessLevel::Read },
];

/// What GitHub granted the App's installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppGrant {
    /// Granted level of each permission, by API field.
    pub permissions: BTreeMap<String, String>,
    /// Where the operator changes the App's permissions: a URL, or the menu path when the URL is unknown.
    pub settings_page: String,
}

/// A required permission the installation lacks or holds below its level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortfall<'a> {
    pub permission: AppPermission,
    /// Level granted, or `None` when the permission was not granted at all.
    pub granted: Option<&'a str>,
}

/// Writes `Contents (needs write, has read)` or `Checks (needs read, not granted)`.
impl fmt::Display for Shortfall<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (needs {}, ", self.permission.name, self.permission.level.as_str())?;
        match self.granted {
            Some(level) => write!(f, "has {level})"),
            None => f.write_str("not granted)"),
        }
    }
}

/// Returns each required permission that `granted` lacks or holds below its level.
#[must_use]
pub fn shortfalls(granted: &BTreeMap<String, String>) -> Vec<Shortfall<'_>> {
    REQUIRED_APP_PERMISSIONS
        .into_iter()
        .map(|permission| Shortfall { permission, granted: granted.get(permission.key).map(String::as_str) })
        .filter(|found| !found.granted.is_some_and(|level| found.permission.level.is_met_by(level)))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    use super::{AccessLevel, REQUIRED_APP_PERMISSIONS, shortfalls};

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
    fn the_token_note_lists_exactly_the_permissions_diagnose_checks() {
        // Setup
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/wiki/Commands/token.md");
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
        assert_eq!(found, []);
    }

    #[test]
    fn a_missing_permission_and_one_below_its_level_are_both_shortfalls() {
        // Setup
        let mut granted = full_grant();
        granted.remove("checks");
        granted.insert("contents".to_owned(), "read".to_owned());

        // Execute
        let found: Vec<String> = shortfalls(&granted).iter().map(ToString::to_string).collect();

        // Assert
        assert_eq!(found, ["Contents (needs write, has read)", "Checks (needs read, not granted)"]);
    }
}
