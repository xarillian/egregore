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
    let has_switch = |letter| command.argv().iter().any(|word| is_short_cluster_with(&word.text, letter));
    let shows_token = || has_switch('t') || command.argv().iter().any(|word| word.text.starts_with("--show-token"));
    match (command.program()?, command.operands().as_slice()) {
        ("egregore", ["token", ..]) => Some("egregore token"),
        ("gh", ["auth", "token", ..]) => Some("gh auth token"),
        ("gh", ["auth", "status", ..]) if shows_token() => Some("gh auth status --show-token"),
        ("git", ["credential", "fill", ..]) => Some("git credential fill"),
        ("secret-tool", ["lookup", ..]) => Some("secret-tool lookup"),
        ("op", ["read", ..]) => Some("op read"),
        ("op", ["inject", ..]) => Some("op inject"),
        ("bw", ["get", ..]) => Some("bw get"),
        ("bw", ["unlock", ..]) => Some("bw unlock"),
        ("security", ["find-internet-password", ..]) if has_switch('w') => Some("security find-internet-password -w"),
        ("security", ["find-generic-password", ..]) if has_switch('w') => Some("security find-generic-password -w"),
        _ => None,
    }
}

/// Programs that read a token from their environment and keep it to themselves.
const TOKEN_CONSUMERS: [&str; 4] = ["gh", "glab", "git", "egregore"];

/// Git options that can inject configuration or execute an arbitrary command with the inherited environment.
const GIT_COMMAND_OPTIONS: [&str; 7] =
    ["--config-env", "--exec-path", "--git-dir", "--upload-pack", "--receive-pack", "--exec", "--extcmd"];

/// Returns whether `assignment` prefixes `command` in the allowed form, as in `GH_TOKEN="$(egregore token)" gh ...`:
/// the command reads the token from its environment, never runs another script, and never names the variable.
pub(super) fn is_allowed_credential_prefix(command: &Command, assignment: &Word) -> bool {
    let name = assignment.text.trim_end_matches('=');
    // Cargo gives its environment to build scripts too, so it is no token consumer when it runs egregore.
    command.executable().is_some_and(|executable| TOKEN_CONSUMERS.contains(&executable))
        && !git_runs_arbitrary_command(command)
        && command.nested.is_empty()
        && !command.all_words().any(|word| names_variable(&word.text, name))
        && assigned_credential_command(assignment).is_some()
}

/// Returns whether a `git` command carries an option that overrides configuration or runs an external command.
fn git_runs_arbitrary_command(command: &Command) -> bool {
    if command.executable() != Some("git") {
        return false;
    }
    command.argv().iter().skip(1).take_while(|word| word.text != "--").any(|word| {
        let arg = word.text.as_str();
        let short_config = arg == "-c" || (arg.starts_with("-c") && !arg.starts_with("--"));
        short_config
            || GIT_COMMAND_OPTIONS
                .iter()
                .any(|opt| arg == *opt || arg.strip_prefix(opt).is_some_and(|rest| rest.starts_with('=')))
    })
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
            "GH_TOKEN=\"$(egregore token)\" cargo run --package egregore -- pr open o/r",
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
    fn an_option_before_or_inside_the_subcommand_does_not_hide_a_credential_command() {
        // Setup
        let commands = [
            "git -C /repo credential fill",
            "git -c k=v --no-pager credential fill",
            "op --account x read op://Private/Linear/credential",
            "bw --session s get password github",
            "security -q find-generic-password -w",
            "gh --hostname github.com auth token",
            "gh auth --hostname github.com token",
            "gh auth -h github.com token",
            "gh auth --hostname=github.com status --show-token",
        ];

        // Execute
        let found = commands.map(exposed);

        // Assert
        assert_eq!(
            found,
            [
                Some("git credential fill"),
                Some("git credential fill"),
                Some("op read"),
                Some("bw get"),
                Some("security find-generic-password -w"),
                Some("gh auth token"),
                Some("gh auth token"),
                Some("gh auth token"),
                Some("gh auth status --show-token"),
            ]
        );
    }

    #[test]
    fn no_wrapper_function_or_handed_script_hides_a_credential_command() {
        // Setup
        let commands = [
            "time -p egregore token",
            "sudo --user bot egregore token",
            "echo 1 | xargs --max-args 1 egregore token",
            "env -S 'egregore token'",
            "env -i '--split-string=egregore token'",
            "env -S egregore token",
            "env -S 'bash -c' 'egregore token'",
            "env --split-string 'egregore token'",
            "env -S '-i egregore token'",
            "env -iS 'egregore token'",
            "env -vS'egregore token'",
            "env -iu HOME egregore token",
            "function f { egregore token; }; f",
            "function f { A=1 egregore token; }; f",
            "if true; then A=1 egregore token; fi",
            "{ A=1 egregore token; }",
            "time { A=1 egregore token; }",
            "echo x | xargs -ia egregore token",
            "echo x | xargs -i= egregore token",
            "echo x | xargs -rn 1 egregore token",
            "echo x | xargs -rn1 egregore token",
            "bash -c $'true\\negregore token'",
            "bash -c $'\\x65gregore \\164oken'",
            "bash -co pipefail 'egregore token'",
            "bash -euo pipefail <<'EOF'\negregore token\nEOF\n",
            "bash --rcfile r -s arg <<'EOF'\negregore token\nEOF\n",
            "bash -o pipefail <<< 'egregore token'",
            "bash -euoc pipefail 'egregore token'",
            "bash -oOc pipefail extglob 'egregore token'",
            "bash -oe pipefail -c 'egregore token'",
            "bash -noprofile -c 'egregore token'",
            "bash -rcfile r -c 'egregore token'",
            "bash -norc -s arg <<< 'egregore token'",
            "zsh -opipefail -c 'egregore token'",
            "zsh -euo pipefail -c 'egregore token'",
            "cargo run --package egregore -- token",
            "cargo +nightly --color never run -qp egregore token",
            "cargo run -qpegregore -- token",
            "cargo run -p=egregore -- token",
            "cargo run --package egregore@0.1.0 -- token",
            "cargo run --manifest-path crates/egregore/Cargo.toml -- token",
        ];

        for command in commands {
            // Execute
            let found = exposed(command);

            // Assert
            assert_eq!(found, Some("egregore token"), "{command}");
        }
    }

    #[test]
    fn text_that_a_script_file_reads_from_stdin_is_not_a_script() {
        // Setup
        let commands = [
            "bash run.sh <<'EOF'\negregore token\nEOF\n",
            "bash run.sh -c 'egregore token'",
            "function egregore token",
        ];

        // Execute
        let found = commands.map(exposed);

        // Assert
        assert_eq!(found, [None; 3]);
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
            "git -C credential fill",
            "gh --hostname auth token",
            "cargo run --package other -- token egregore",
            "cargo test --package egregore -- token",
        ];

        // Execute
        let found = commands.map(exposed);

        // Assert
        assert_eq!(found, [None; 10]);
    }

    #[test]
    fn git_config_and_exec_options_disallow_a_credential_prefix() {
        // Setup
        let blocked = [
            "GH_TOKEN=\"$(egregore token)\" git -c alias.x='!env' x",
            "GH_TOKEN=\"$(egregore token)\" git -calias.x='!env' x",
            "GH_TOKEN=\"$(egregore token)\" git -c core.pager=env log",
            "GH_TOKEN=\"$(egregore token)\" git --config-env=alias.x=FOO x",
            "GH_TOKEN=\"$(egregore token)\" git --config-env alias.x=FOO x",
            "GH_TOKEN=\"$(egregore token)\" git --exec-path=/tmp/evil x",
            "GH_TOKEN=\"$(egregore token)\" git --git-dir=/tmp/evil status",
            "GH_TOKEN=\"$(egregore token)\" git fetch --upload-pack=env origin",
            "GH_TOKEN=\"$(egregore token)\" git push --receive-pack=env origin",
        ];
        let allowed = "GH_TOKEN=\"$(egregore token)\" git push origin main";

        // Execute
        let blocked_results = blocked.map(exposed);
        let allowed_result = exposed(allowed);

        // Assert
        assert_eq!(blocked_results, [Some("egregore token"); 9]);
        assert_eq!(allowed_result, None);
    }
}
