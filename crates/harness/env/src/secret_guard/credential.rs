//! Rule 1: a command that prints a credential runs only as the whole value of an environment variable for the command
//! it prefixes, so the credential reaches that command's environment and never the agent's view or text it sends.

use super::shell::{Command, Script, Word, is_short_cluster_with};

/// Returns the first credential command in `script` that runs outside the allowed form, as the words that name it.
pub(super) fn exposed_credential_command(script: &Script) -> Option<&'static str> {
    script
        .commands
        .iter()
        .find_map(exposed_in_command)
        .or_else(|| exposed_in_substitutions(&script.heredoc_substitutions))
}

/// Returns which credential command `command` is, if it is one.
fn credential_command(command: &Command) -> Option<&'static str> {
    let argv: Vec<&str> = command.argv().iter().map(|word| word.text.as_str()).collect();
    match (command.program()?, argv.as_slice()) {
        ("egregore", _) if command.egregore_subcommand().first().is_some_and(|word| word.text == "token") => {
            Some("egregore token")
        }
        ("gh", [_, "auth", "token", ..]) => Some("gh auth token"),
        ("gh", [_, "auth", "status", rest @ ..])
            if rest.iter().any(|arg| arg.starts_with("--show-token") || is_short_cluster_with(arg, 't')) =>
        {
            Some("gh auth status --show-token")
        }
        ("git", [_, "credential", "fill", ..]) => Some("git credential fill"),
        ("secret-tool", [_, "lookup", ..]) => Some("secret-tool lookup"),
        ("op", [_, "read", ..]) => Some("op read"),
        ("op", [_, "inject", ..]) => Some("op inject"),
        ("bw", [_, "get", ..]) => Some("bw get"),
        ("bw", [_, "unlock", ..]) => Some("bw unlock"),
        ("security", [_, "find-internet-password", rest @ ..])
            if rest.iter().any(|arg| is_short_cluster_with(arg, 'w')) =>
        {
            Some("security find-internet-password -w")
        }
        ("security", [_, "find-generic-password", rest @ ..])
            if rest.iter().any(|arg| is_short_cluster_with(arg, 'w')) =>
        {
            Some("security find-generic-password -w")
        }
        _ => None,
    }
}

/// Programs that read a token from their environment and keep it to themselves.
const TOKEN_CONSUMERS: [&str; 4] = ["gh", "glab", "git", "egregore"];

/// Returns whether `assignment` prefixes `command` in the allowed form, as in `GH_TOKEN="$(egregore token)" gh ...`:
/// the command reads the token from its environment, never runs another script, and never names the variable.
pub(super) fn is_allowed_credential_prefix(command: &Command, assignment: &Word) -> bool {
    let name = assignment.text.trim_end_matches('=');
    command.program().is_some_and(|program| TOKEN_CONSUMERS.contains(&program))
        && command.nested.is_empty()
        && !command.all_words().any(|word| names_variable(&word.text, name))
        && assigned_credential_command(assignment).is_some()
}

/// Returns whether `text` expands the variable `name`, as `$NAME` or `${NAME}`.
fn names_variable(text: &str, name: &str) -> bool {
    text.match_indices('$').any(|(at, _)| {
        let rest = text.get(at + 1..).unwrap_or("");
        let rest = rest.strip_prefix('{').unwrap_or(rest);
        rest.strip_prefix(name)
            .is_some_and(|after| !after.starts_with(|ch: char| ch.is_ascii_alphanumeric() || ch == '_'))
    })
}

fn assigned_credential_command(assignment: &Word) -> Option<&Command> {
    if !assignment.is_assigned_one_substitution() {
        return None;
    }
    let script = &assignment.substitutions.first()?.script;
    match script.commands.as_slice() {
        [only] if script.heredoc_substitutions.is_empty() && only.assignments.is_empty() => {
            credential_command(only).map(|_| only)
        }
        _ => None,
    }
}

fn exposed_in_command(command: &Command) -> Option<&'static str> {
    if let Some(name) = credential_command(command) {
        return Some(name);
    }
    for assignment in &command.assignments {
        let allowed = if is_allowed_credential_prefix(command, assignment) {
            assigned_credential_command(assignment)
        } else {
            None
        };
        let exposed = match allowed {
            Some(credential) => exposed_in_substitutions(credential.substitutions()),
            None => exposed_in_substitutions(&assignment.substitutions),
        };
        if exposed.is_some() {
            return exposed;
        }
    }
    exposed_in_substitutions(command.substitutions())
        .or_else(|| command.nested.iter().find_map(exposed_credential_command))
}

fn exposed_in_substitutions<'a>(
    substitutions: impl IntoIterator<Item = &'a super::shell::Substitution>,
) -> Option<&'static str> {
    substitutions.into_iter().find_map(|substitution| exposed_credential_command(&substitution.script))
}

#[cfg(test)]
mod tests {
    use super::exposed_credential_command;
    use crate::secret_guard::shell::parse;

    fn exposed(command: &str) -> Option<&'static str> {
        exposed_credential_command(&parse(command).expect("parse"))
    }

    #[test]
    fn a_credential_command_is_allowed_as_the_whole_value_of_a_prefix_assignment() {
        // Setup
        let commands = [
            "GH_TOKEN=\"$(egregore token)\" gh pr edit 3 --body-file b.md",
            "GH_TOKEN=$(egregore token) gh pr edit 3 --body-file b.md",
            "GH_TOKEN=`gh auth token` gh pr view 3",
        ];

        // Execute
        let found = commands.map(exposed);

        // Assert
        assert_eq!(found, [None, None, None]);
    }

    #[test]
    fn a_credential_command_anywhere_else_is_exposed() {
        // Setup
        let commands = [
            "egregore token",
            "/usr/local/bin/egregore token",
            "egregore --config c.toml token",
            "echo \"$(gh auth token)\"",
            "TOKEN=$(egregore token); gh pr view 3",
            "GH_TOKEN=\"x$(egregore token)\" gh pr view 3",
            "GH_TOKEN=\"$(egregore token)\"",
            "security find-generic-password -s svc -w",
            "sh -c 'egregore token'",
            "cat <<EOF\n$(egregore token)\nEOF\n",
        ];

        // Execute
        let found = commands.map(exposed);

        // Assert
        assert_eq!(
            found,
            [
                Some("egregore token"),
                Some("egregore token"),
                Some("egregore token"),
                Some("gh auth token"),
                Some("egregore token"),
                Some("egregore token"),
                Some("egregore token"),
                Some("security find-generic-password -w"),
                Some("egregore token"),
                Some("egregore token"),
            ]
        );
    }

    #[test]
    fn reading_the_keyring_or_a_password_manager_is_a_credential_command() {
        // Setup
        let commands = [
            "secret-tool lookup service egregore key GH_TOKEN",
            "op read op://Private/Linear/credential",
            "op inject -i template.env",
            "bw get password github",
            "bw unlock --raw",
            "GH_TOKEN=\"$(secret-tool lookup service egregore key GH_TOKEN)\" gh pr view 3",
        ];

        // Execute
        let found = commands.map(exposed);

        // Assert
        assert_eq!(
            found,
            [Some("secret-tool lookup"), Some("op read"), Some("op inject"), Some("bw get"), Some("bw unlock"), None]
        );
    }

    #[test]
    fn a_command_that_prints_no_credential_is_not_exposed() {
        // Setup
        let commands = [
            "security find-generic-password -s svc",
            "egregore status",
            "gh auth status",
            "echo 'egregore token'",
            "op whoami",
            "bw status",
        ];

        // Execute
        let found = commands.map(exposed);

        // Assert
        assert_eq!(found, [None, None, None, None, None, None]);
    }
}
