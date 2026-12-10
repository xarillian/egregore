//! Rules 2 and 4: which commands write to a forge or tracker, whether the text they send holds command substitution,
//! and which files they send.

use super::credential::is_allowed_credential_prefix;
use super::shell::{Command, Script, Word};

/// `egregore` subcommands that post text to a forge or tracker.
const EGREGORE_POSTING_SUBCOMMANDS: [&str; 6] = ["file", "open", "spec", "ask", "report", "resolve"];
const HTTP_CLIENTS: [&str; 5] = ["curl", "http", "https", "xh", "xhs"];
const FORGE_HOSTS: [&str; 6] =
    ["github.com", "api.github.com", "uploads.github.com", "gitlab.com", "linear.app", "api.linear.app"];

/// Returns whether any command in `script` writes to a forge or tracker. `project_host` is the project's
/// `[forge].host`, a self-hosted forge the HTTP clients may also reach.
pub(super) fn writes_to_forge(script: &Script, project_host: Option<&str>) -> bool {
    script.all_commands().into_iter().any(|command| is_forge_command(command, project_host))
}

/// Returns whether text `script` runs or sends holds a command substitution, the allowed credential prefix aside.
pub(super) fn has_substitution(script: &Script) -> bool {
    !script.heredoc_substitutions.is_empty()
        || script.commands.iter().any(|command| {
            command.assignments.iter().any(|assignment| {
                !assignment.substitutions.is_empty() && !is_allowed_credential_prefix(command, assignment)
            }) || command.substitutions().next().is_some()
                || command.nested.iter().any(has_substitution)
        })
}

/// Returns the files `script` sends to a forge or tracker: the file flags of its forge commands, plus every `<` input
/// and `cat` argument, since a pipeline can carry either into a forge command's stdin.
pub(super) fn sent_files(script: &Script, project_host: Option<&str>) -> Vec<String> {
    let mut files = Vec::new();
    for command in script.all_commands() {
        if is_forge_command(command, project_host) {
            files.extend(flag_files(command));
        }
        files.extend(command.inputs.iter().filter_map(literal));
        if command.program() == Some("cat") {
            files.extend(command.argv().iter().skip(1).filter(|word| !word.text.starts_with('-')).filter_map(literal));
        }
    }
    files.retain(|file| file != "-");
    files.sort_unstable();
    files.dedup();
    files
}

fn is_forge_command(command: &Command, project_host: Option<&str>) -> bool {
    let argv = command.argv();
    match command.program() {
        Some("gh" | "glab") => true,
        Some("egregore") => argv.get(1).is_some_and(|word| EGREGORE_POSTING_SUBCOMMANDS.contains(&word.text.as_str())),
        Some(program) if HTTP_CLIENTS.contains(&program) => {
            argv.iter().skip(1).filter_map(|word| host_of(&word.text)).any(|host| is_forge_host(&host, project_host))
        }
        _ => false,
    }
}

fn is_forge_host(host: &str, project_host: Option<&str>) -> bool {
    FORGE_HOSTS.contains(&host) || project_host.and_then(host_of).is_some_and(|project| project == host)
}

/// Returns the lowercased host of a URL, with or without its scheme, such as `api.github.com` for
/// `https://api.github.com/repos`.
fn host_of(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")).unwrap_or(&lower);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?.split(':').next()?;
    (!host.is_empty()).then(|| host.to_owned())
}

fn flag_files(command: &Command) -> Vec<String> {
    let args: Vec<&str> = command
        .argv()
        .iter()
        .skip(1)
        .map(|word| if word.substitutions.is_empty() { word.text.as_str() } else { "" })
        .collect();
    let files: Vec<&str> = match (command.program(), args.first()) {
        (Some("gh"), Some(&"api")) => {
            let mut files = option_values(&args, &["--input"]);
            files.extend(option_values(&args, &["-F", "--field"]).into_iter().filter_map(|field| after(field, "=@")));
            files
        }
        (Some("gh"), _) => option_values(&args, &["--body-file", "-F", "--notes-file"]),
        (Some("glab"), _) => option_values(&args, &["--description-file"]),
        (Some("egregore"), _) => option_values(&args, &["--body-file", "--file"]),
        (Some("curl"), _) => curl_files(&args),
        (Some(_), _) => args.iter().filter_map(|arg| httpie_file(arg)).collect(),
        (None, _) => Vec::new(),
    };
    files.into_iter().filter(|file| !file.is_empty()).map(str::to_owned).collect()
}

fn curl_files<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let data = ["-d", "--data", "--data-binary", "--data-raw", "--data-ascii", "--data-urlencode", "--json"];
    let mut files: Vec<&str> =
        option_values(args, &data).into_iter().filter_map(|value| value.strip_prefix('@')).collect();
    files.extend(option_values(args, &["-T", "--upload-file"]));
    files.extend(option_values(args, &["-F", "--form"]).into_iter().filter_map(form_file));
    files
}

/// Returns the file of a curl form field such as `body=@notes.md;type=text/plain` or `body=<notes.md`.
fn form_file(field: &str) -> Option<&str> {
    let (_, value) = field.split_once('=')?;
    let path = value.strip_prefix('@').or_else(|| value.strip_prefix('<'))?;
    path.split(';').next()
}

/// Returns the file of an HTTPie argument such as `@body.json`, `body=@notes.md`, or `data:=@data.json`.
fn httpie_file(arg: &str) -> Option<&str> {
    arg.strip_prefix('@').or_else(|| after(arg, ":=@")).or_else(|| after(arg, "=@"))
}

fn after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    text.split_once(marker).map(|(_, rest)| rest)
}

/// Returns the value of each option in `names`, written as `--name value`, `--name=value`, or `-n value` / `-nvalue`.
fn option_values<'a>(args: &[&'a str], names: &[&str]) -> Vec<&'a str> {
    let mut values = Vec::new();
    let mut words = args.iter();
    while let Some(arg) = words.next() {
        for name in names {
            if arg == name {
                values.extend(words.clone().next().copied());
            } else if let Some(rest) = arg.strip_prefix(name) {
                let short = !name.starts_with("--");
                if let Some(value) = rest.strip_prefix('=').filter(|_| !short) {
                    values.push(value);
                } else if short && !rest.is_empty() {
                    values.push(rest);
                }
            }
        }
    }
    values
}

fn literal(word: &Word) -> Option<String> {
    (word.substitutions.is_empty() && !word.text.is_empty()).then(|| word.text.clone())
}

#[cfg(test)]
mod tests {
    use super::{has_substitution, sent_files, writes_to_forge};
    use crate::secret_guard::shell::parse;

    fn forge(command: &str) -> bool {
        writes_to_forge(&parse(command).expect("parse"), Some("https://gitlab.example.com/"))
    }

    fn substituted(command: &str) -> bool {
        has_substitution(&parse(command).expect("parse"))
    }

    fn files(command: &str) -> Vec<String> {
        sent_files(&parse(command).expect("parse"), None)
    }

    #[test]
    fn forge_and_tracker_clients_write_to_a_forge() {
        assert!(forge("gh issue view 3"));
        assert!(forge("glab mr note 3 -m hi"));
        assert!(forge("egregore file o/r --title t --body-file b.md"));
        assert!(forge("curl -X POST https://api.github.com/repos/o/r/issues"));
        assert!(forge("http POST api.linear.app/graphql"));
        assert!(forge("curl https://gitlab.example.com/api/v4/projects"));
        assert!(forge("echo hi | gh issue comment 1 --body-file -"));
    }

    #[test]
    fn near_misses_do_not_write_to_a_forge() {
        assert!(!forge("ghx issue view 3"));
        assert!(!forge("egregore status"));
        assert!(!forge("curl https://example.com/github.com"));
        assert!(!forge("echo gh"));
    }

    #[test]
    fn substitution_counts_wherever_the_shell_would_run_it() {
        assert!(substituted("gh issue comment 1 --body \"$(x)\""));
        assert!(substituted("gh issue comment 1 --body $(x)"));
        assert!(substituted("gh issue comment 1 --body \"see `x`\""));
        assert!(substituted("gh issue comment 1 --body-file - <<EOF\n$(x)\nEOF\n"));
        assert!(substituted("sh -c 'gh issue comment 1 --body \"$(x)\"'"));
        assert!(substituted("B=$(x); gh issue comment 1 --body \"$B\""));
    }

    #[test]
    fn quoted_or_escaped_substitution_and_the_credential_prefix_do_not_count() {
        assert!(!substituted("gh issue comment 1 --body '$(x)'"));
        assert!(!substituted("gh issue comment 1 --body \"see \\`x\\`\""));
        assert!(!substituted("gh issue comment 1 --body-file - <<'EOF'\n$(x)\nEOF\n"));
        assert!(!substituted("GH_TOKEN=\"$(egregore token)\" gh pr edit 3 --body-file b.md"));
    }

    #[test]
    fn each_file_flag_names_the_file_it_sends() {
        assert_eq!(files("gh issue comment 1 --body-file b.md"), ["b.md"]);
        assert_eq!(files("gh pr create -F b.md"), ["b.md"]);
        assert_eq!(files("gh release create v1 --notes-file=n.md"), ["n.md"]);
        assert_eq!(files("gh api repos/o/r/issues --input i.json -F body=@f.md -f title=t"), ["f.md", "i.json"]);
        assert_eq!(files("glab mr create --description-file d.md"), ["d.md"]);
        assert_eq!(files("egregore resolve 3 --file c.md"), ["c.md"]);
        assert_eq!(
            files("curl https://api.github.com -d @d.json --data-binary @e.json -T u.bin -F 'a=@f.md;type=text/plain'"),
            ["d.json", "e.json", "f.md", "u.bin"]
        );
        assert_eq!(files("http POST api.github.com/x @a.json b=@b.md c:=@c.json"), ["a.json", "b.md", "c.json"]);
    }

    #[test]
    fn redirected_and_catted_files_count_and_stdin_does_not() {
        assert_eq!(files("cat body.md | gh issue comment 1 --body-file -"), ["body.md"]);
        assert_eq!(files("gh issue comment 1 --body-file - < body.md"), ["body.md"]);
    }
}
