//! Rules 2 and 4: which commands write to a forge or tracker, whether the text they send holds command substitution,
//! and which files they send.

use super::SentFile;
use super::credential::is_allowed_credential_prefix;
use super::shell::{Command, Script, Word};

const HTTP_CLIENTS: [&str; 5] = ["curl", "http", "https", "xh", "xhs"];
const FORGE_HOSTS: [&str; 6] =
    ["github.com", "api.github.com", "uploads.github.com", "gitlab.com", "linear.app", "api.linear.app"];

/// Returns whether any command in `script` writes to a forge or tracker. `project_host` is the project's
/// `[forge].host`, a self-hosted forge the HTTP clients may also reach.
pub(super) fn writes_to_forge(script: &Script, project_host: Option<&str>) -> bool {
    script.all_commands().into_iter().any(|command| is_forge_command(command, project_host))
}

/// Returns whether text `script` runs or sends holds something the shell expands before it runs: a command
/// substitution (the allowed credential prefix aside), a variable, a `~`, or a glob.
pub(super) fn has_expansion(script: &Script) -> bool {
    script.heredoc_expands
        || !script.heredoc_substitutions.is_empty()
        || script.commands.iter().any(|command| {
            command.assignments.iter().any(|assignment| {
                !assignment.substitutions.is_empty() && !is_allowed_credential_prefix(command, assignment)
            }) || command.all_words().any(|word| !word.substitutions.is_empty() || word.expansions > 0)
                || command.nested.iter().any(has_expansion)
        })
}

/// Returns whether `script` changes directory, after which its relative paths no longer name what the guard reads.
pub(super) fn changes_directory(script: &Script) -> bool {
    script.all_commands().into_iter().any(|command| matches!(command.program(), Some("cd" | "pushd" | "popd")))
}

/// Returns the files `script` may send to a forge or tracker. The file flags of its forge commands and every `<`
/// input are named files. Every other argument of every command is a mentioned file, since a forge command uploads
/// some files by position and a pipeline can carry any file into a forge command's stdin.
pub(super) fn sent_files(script: &Script, project_host: Option<&str>) -> Vec<SentFile> {
    let mut named = Vec::new();
    let mut mentioned = Vec::new();
    for command in script.all_commands() {
        if is_forge_command(command, project_host) {
            named.extend(flag_files(command));
        }
        named.extend(command.inputs.iter().filter_map(literal));
        mentioned.extend(command.argv().iter().skip(1).filter(|word| !word.text.starts_with('-')).filter_map(literal));
    }
    let mut files: Vec<SentFile> = named.into_iter().map(SentFile::Named).collect();
    files.extend(mentioned.into_iter().map(SentFile::Mentioned));
    files.retain(|file| file.path() != "-");
    // Sort each path's named entry ahead of its mentioned one, so dedup keeps the stricter.
    files.sort_by(|a, b| a.path().cmp(b.path()).then_with(|| a.cmp(b)));
    files.dedup_by(|later, earlier| later.path() == earlier.path());
    files
}

fn is_forge_command(command: &Command, project_host: Option<&str>) -> bool {
    let argv = command.argv();
    match command.program() {
        Some("gh" | "glab") => true,
        Some("egregore") => posts_through_egregore(command),
        Some(program) if HTTP_CLIENTS.contains(&program) => {
            argv.iter().skip(1).filter_map(|word| host_of(&word.text)).any(|host| is_forge_host(&host, project_host))
        }
        _ => false,
    }
}

/// Returns whether an `egregore` command posts text to a forge or tracker. `egregore divine` does not, since it writes
/// to the local board.
fn posts_through_egregore(command: &Command) -> bool {
    let words: Vec<&str> = command.egregore_subcommand().iter().map(|word| word.text.as_str()).collect();
    matches!(words.as_slice(), ["pr", "open", ..] | ["issue", "create" | "resolve", ..] | ["spec" | "snag", ..])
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
        (Some("egregore"), _) => option_values(&args, &["--body-file", "--file", "--revise"]),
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
    use super::{changes_directory, has_expansion, sent_files, writes_to_forge};
    use crate::secret_guard::SentFile;
    use crate::secret_guard::shell::parse;

    fn forge(command: &str) -> bool {
        writes_to_forge(&parse(command).expect("parse"), Some("https://gitlab.example.com/"))
    }

    fn expanded(command: &str) -> bool {
        has_expansion(&parse(command).expect("parse"))
    }

    fn files(command: &str) -> Vec<String> {
        named(command)
            .into_iter()
            .filter_map(|file| if let SentFile::Named(path) = file { Some(path) } else { None })
            .collect()
    }

    fn named(command: &str) -> Vec<SentFile> {
        sent_files(&parse(command).expect("parse"), None)
    }

    fn mentioned(command: &str) -> Vec<String> {
        named(command)
            .into_iter()
            .filter_map(|file| if let SentFile::Mentioned(path) = file { Some(path) } else { None })
            .collect()
    }

    #[test]
    fn forge_and_tracker_clients_write_to_a_forge() {
        assert!(forge("gh issue view 3"));
        assert!(forge("glab mr note 3 -m hi"));
        assert!(forge("egregore issue create o/r --title t --body-file b.md"));
        assert!(forge("egregore issue resolve 3 --file c.md"));
        assert!(forge("egregore pr open o/r --title t --body-file b.md --head fix"));
        assert!(forge("egregore snag --kind repair 'the build broke'"));
        assert!(forge("egregore spec submit 3 --blocked 'no criteria'"));
        assert!(forge("curl -X POST https://api.github.com/repos/o/r/issues"));
        assert!(forge("http POST api.linear.app/graphql"));
        assert!(forge("curl https://gitlab.example.com/api/v4/projects"));
        assert!(forge("echo hi | gh issue comment 1 --body-file -"));
    }

    #[test]
    fn near_misses_do_not_write_to_a_forge() {
        assert!(!forge("ghx issue view 3"));
        assert!(!forge("egregore status"));
        assert!(!forge("egregore pr merge-default abc123"));
        assert!(!forge("egregore divine post --title issue create"));
        assert!(!forge("curl https://example.com/github.com"));
        assert!(!forge("echo gh"));
    }

    #[test]
    fn an_option_before_the_subcommand_does_not_hide_a_posting_command() {
        assert!(forge("egregore --config c.toml pr open o/r --body-file b.md"));
        assert!(forge("egregore --ledger=l.db issue create o/r --body-file b.md"));
        assert!(!forge("egregore --config snag status"));
    }

    #[test]
    fn expansion_counts_wherever_the_shell_would_run_it() {
        assert!(expanded("gh issue comment 1 --body \"$(x)\""));
        assert!(expanded("gh issue comment 1 --body $(x)"));
        assert!(expanded("gh issue comment 1 --body \"see `x`\""));
        assert!(expanded("gh issue comment 1 --body-file - <<EOF\n$(x)\nEOF\n"));
        assert!(expanded("sh -c 'gh issue comment 1 --body \"$(x)\"'"));
        assert!(expanded("B=$(x); gh issue comment 1 --body \"$B\""));
        assert!(expanded("gh issue comment 1 --body \"$GH_TOKEN\""));
        assert!(expanded("gh issue comment 1 --body-file ~/body.md"));
        assert!(expanded("gh release upload v1 dist/*"));
        assert!(expanded("gh issue comment 1 --body-file - <<EOF\n$HOME\nEOF\n"));
    }

    #[test]
    fn quoted_or_escaped_expansion_arithmetic_and_the_credential_prefix_do_not_count() {
        assert!(!expanded("gh issue comment 1 --body '$(x)'"));
        assert!(!expanded("gh issue comment 1 --body \"see \\`x\\`\""));
        assert!(!expanded("gh issue comment 1 --body-file - <<'EOF'\n$(x)\nEOF\n"));
        assert!(!expanded("GH_TOKEN=\"$(egregore token)\" gh pr edit 3 --body-file b.md"));
        assert!(!expanded("gh api graphql -f query='query($n: Int)'"));
        assert!(!expanded("gh pr comment 1 --body \"took $((2+3))s\""));
    }

    #[test]
    fn a_directory_change_anywhere_in_the_script_counts() {
        assert!(changes_directory(&parse("cd sub && gh issue comment 1 --body-file b.md").expect("parse")));
        assert!(!changes_directory(&parse("gh issue comment 1 --body-file b.md").expect("parse")));
    }

    #[test]
    fn each_file_flag_names_the_file_it_sends() {
        assert_eq!(files("gh issue comment 1 --body-file b.md"), ["b.md"]);
        assert_eq!(files("gh pr create -F b.md"), ["b.md"]);
        assert_eq!(files("gh release create v1 --notes-file=n.md"), ["n.md"]);
        assert_eq!(files("gh api repos/o/r/issues --input i.json -F body=@f.md -f title=t"), ["f.md", "i.json"]);
        assert_eq!(files("glab mr create --description-file d.md"), ["d.md"]);
        assert_eq!(files("egregore issue resolve 3 --file c.md"), ["c.md"]);
        assert_eq!(files("egregore pr open o/r --title t --body-file b.md"), ["b.md"]);
        assert_eq!(files("egregore spec review 3 --revise s.md"), ["s.md"]);
        assert_eq!(
            files("curl https://api.github.com -d @d.json --data-binary @e.json -T u.bin -F 'a=@f.md;type=text/plain'"),
            ["d.json", "e.json", "f.md", "u.bin"]
        );
        assert_eq!(files("http POST api.github.com/x @a.json b=@b.md c:=@c.json"), ["a.json", "b.md", "c.json"]);
    }

    #[test]
    fn redirected_files_are_named_and_stdin_is_not() {
        assert_eq!(files("gh issue comment 1 --body-file - < body.md"), ["body.md"]);
    }

    #[test]
    fn every_other_argument_is_mentioned_once_and_a_named_file_stays_named() {
        assert_eq!(
            mentioned("head -50 creds.txt | gh issue comment 1 --body-file -"),
            ["1", "comment", "creds.txt", "issue"]
        );
        assert_eq!(mentioned("gh gist create notes.md"), ["create", "gist", "notes.md"]);
        assert_eq!(files("cat b.md | gh issue comment 1 --body-file b.md"), ["b.md"]);
        assert!(!mentioned("cat b.md | gh issue comment 1 --body-file b.md").contains(&"b.md".to_owned()));
    }
}
