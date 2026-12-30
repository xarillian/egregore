//! Reads a shell command into the structure the secret guard's rules need: simple commands, their assignment
//! prefixes and words, the command substitutions inside them, heredocs, and the scripts `sh -c` and `eval` run.
//!
//! This is not a shell. It reads quoting, substitution, and command boundaries closely enough to find what a command
//! would run and what it would send, and it refuses what it cannot read.

use std::fmt;

use egregore_harness_core::shell_quote;

/// Every simple command of a script, with subshells and groups flattened in, since the rules ask what runs anywhere.
#[derive(Debug, Default)]
pub(super) struct Script {
    pub(super) commands: Vec<Command>,
    /// Substitutions in heredocs whose delimiter is unquoted, which the shell runs before the heredoc is read.
    pub(super) heredoc_substitutions: Vec<Substitution>,
    /// Whether such a heredoc expands a variable, which the shell also does before the heredoc is read.
    pub(super) heredoc_expands: bool,
}

/// One simple command: `NAME=value` prefixes, then the program and its arguments, then where it reads and writes.
#[derive(Debug, Default)]
pub(super) struct Command {
    pub(super) assignments: Vec<Word>,
    pub(super) words: Vec<Word>,
    /// Files redirected into the command with `<`.
    pub(super) inputs: Vec<Word>,
    /// Output redirect targets and process substitutions.
    pub(super) others: Vec<Word>,
    /// Here-strings, `<<< text`.
    here_strings: Vec<Word>,
    /// Scripts the command hands to another shell: `sh -c '...'`, `eval ...`, and a shell's heredoc or here-string.
    pub(super) nested: Vec<Script>,
}

/// A word with its quotes removed. `text` leaves out every substitution, whose script is kept separately.
#[derive(Debug, Default)]
pub(super) struct Word {
    pub(super) text: String,
    pub(super) substitutions: Vec<Substitution>,
    /// How many variables, unquoted `~`s, and unquoted globs the shell would expand in the word.
    pub(super) expansions: usize,
    /// Whether the word starts with an unquoted `NAME=`.
    assignment: bool,
}

/// A `$( )` or backtick command substitution.
#[derive(Debug)]
pub(super) struct Substitution {
    pub(super) script: Script,
}

/// Why a command could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ParseError {
    UnclosedQuote,
    UnclosedSubstitution,
    UnmatchedParenthesis,
    SubstitutionInArithmetic,
    NestedTooDeep,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnclosedQuote => "a quote is never closed",
            Self::UnclosedSubstitution => "a command substitution is never closed",
            Self::UnmatchedParenthesis => "a `)` closes nothing",
            Self::SubstitutionInArithmetic => {
                "arithmetic `$(( ))` holds a substitution or variable the guard cannot read"
            }
            Self::NestedTooDeep => "it nests subshells, substitutions, or scripts too deeply",
        })
    }
}

/// Deepest nesting of subshells, substitutions, and handed scripts the parser follows. Deeper input could overflow the
/// stack, and a harness runs a command whose hook crashed.
const MAX_DEPTH: usize = 64;

/// Reads `source` as a shell script.
pub(super) fn parse(source: &str) -> Result<Script, ParseError> {
    Parser::new(source).script(Closer::End)
}

/// Words that open or close a compound command; the program is the word after them.
const RESERVED: [&str; 12] = ["!", "{", "}", "if", "then", "else", "elif", "fi", "do", "done", "while", "until"];
/// A program that runs the command named in its arguments, after its own options and `operands` leading operands.
struct Wrapper {
    name: &'static str,
    /// Options that take a value. One that ends in `=` takes it only from its own word, as `-i{}` of xargs does.
    valued: &'static [&'static str],
    operands: usize,
}

const ENV: Wrapper = Wrapper {
    name: "env",
    valued: &["-u", "--unset", "-C", "--chdir", "-S", "--split-string", "-a", "--argv0"],
    operands: 0,
};
const WRAPPERS: [Wrapper; 13] = [
    ENV,
    Wrapper { name: "command", valued: &[], operands: 0 },
    Wrapper { name: "builtin", valued: &[], operands: 0 },
    Wrapper { name: "exec", valued: &["-a"], operands: 0 },
    Wrapper { name: "nohup", valued: &[], operands: 0 },
    Wrapper {
        name: "sudo",
        valued: &[
            "-u",
            "--user",
            "-g",
            "--group",
            "-C",
            "--close-from",
            "-D",
            "--chdir",
            "-h",
            "--host",
            "-p",
            "--prompt",
            "-r",
            "--role",
            "-t",
            "--type",
            "-U",
            "--other-user",
            "-T",
            "--command-timeout",
            "-R",
            "--chroot",
        ],
        operands: 0,
    },
    Wrapper { name: "doas", valued: &["-u", "-C"], operands: 0 },
    Wrapper { name: "timeout", valued: &["-s", "--signal", "-k", "--kill-after"], operands: 1 },
    Wrapper { name: "nice", valued: &["-n", "--adjustment"], operands: 0 },
    Wrapper { name: "stdbuf", valued: &["-i", "--input", "-o", "--output", "-e", "--error"], operands: 0 },
    Wrapper { name: "caffeinate", valued: &["-t", "-w"], operands: 0 },
    Wrapper {
        name: "xargs",
        valued: &[
            "-I",
            "-n",
            "--max-args",
            "-L",
            "-P",
            "--max-procs",
            "-d",
            "--delimiter",
            "-E",
            "-s",
            "--max-chars",
            "-a",
            "--arg-file",
            "--process-slot-var",
            "-i=",
            "-e=",
            "-l=",
        ],
        operands: 0,
    },
    Wrapper { name: "time", valued: &["-f", "--format", "-o", "--output"], operands: 0 },
];
/// The options of `cargo` and of `cargo run` that take a value.
const CARGO_OPTIONS: [&str; 18] = [
    "-C",
    "-Z",
    "-p",
    "--package",
    "--bin",
    "--example",
    "-F",
    "--features",
    "-j",
    "--jobs",
    "--profile",
    "--target",
    "--target-dir",
    "-m",
    "--manifest-path",
    "--message-format",
    "--color",
    "--config",
];
const SHELLS: [&str; 4] = ["sh", "bash", "zsh", "dash"];
/// Bash's long options, which it also takes with one hyphen.
const LONG_SHELL_OPTIONS: [&str; 16] = [
    "debug",
    "debugger",
    "dump-po-strings",
    "dump-strings",
    "help",
    "init-file",
    "login",
    "noediting",
    "noprofile",
    "norc",
    "posix",
    "pretty-print",
    "rcfile",
    "restricted",
    "verbose",
    "version",
];
/// The long shell options whose value is the next word.
const VALUED_SHELL_OPTIONS: [&str; 2] = ["rcfile", "init-file"];

/// Programs with options before the subcommand, and those of the options whose value is the next word.
const GLOBAL_OPTIONS: [(&str, &[&str]); 5] = [
    ("egregore", &["--config", "--ledger"]),
    ("git", &["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env", "--attr-source"]),
    ("op", &["--account", "--config", "--encoding", "--format", "--session"]),
    ("bw", &["--session"]),
    ("security", &["-p"]),
];

/// Where a shell command takes its script from, when it is not a file.
enum ScriptSource<'a> {
    Argument(&'a Word),
    Stdin,
}

impl Script {
    /// Returns every command in this script and in every script nested inside it.
    pub(super) fn all_commands(&self) -> Vec<&Command> {
        let mut found = Vec::new();
        self.collect_commands(&mut found);
        found
    }

    fn collect_commands<'a>(&'a self, found: &mut Vec<&'a Command>) {
        for command in &self.commands {
            found.push(command);
            for substitution in command.assignments.iter().flat_map(|word| &word.substitutions) {
                substitution.script.collect_commands(found);
            }
            for substitution in command.substitutions() {
                substitution.script.collect_commands(found);
            }
            for nested in &command.nested {
                nested.collect_commands(found);
            }
        }
        for substitution in &self.heredoc_substitutions {
            substitution.script.collect_commands(found);
        }
    }

    fn absorb(&mut self, other: Self) {
        self.commands.extend(other.commands);
        self.heredoc_substitutions.extend(other.heredoc_substitutions);
        self.heredoc_expands |= other.heredoc_expands;
    }
}

impl Command {
    /// Returns the program and its arguments, past reserved words and wrappers such as `env` and `command`.
    pub(super) fn argv(&self) -> &[Word] {
        let mut rest = self.words.as_slice();
        while let Some((first, tail)) = rest.split_first() {
            // The parser keeps an assignment apart only before the first word, and not after a reserved word.
            if RESERVED.contains(&first.text.as_str()) || first.assignment {
                rest = tail;
            } else if first.text == "function" && tail.get(1).is_some_and(|word| word.text == "{") {
                rest = tail.get(2..).unwrap_or(&[]);
            } else if let Some(wrapper) = WRAPPERS.iter().find(|wrapper| wrapper.name == basename(&first.text)) {
                rest = wrapper.skip_to_command(tail);
            } else {
                break;
            }
        }
        rest
    }

    /// Returns the file name of the program that the shell starts, such as `gh` for `/opt/homebrew/bin/gh`.
    pub(super) fn executable(&self) -> Option<&str> {
        self.argv().first().map(|word| basename(&word.text))
    }

    /// Returns the executable, or `egregore` when the executable is cargo and runs egregore.
    pub(super) fn program(&self) -> Option<&str> {
        self.invocation().map(|(program, _)| program)
    }

    fn invocation(&self) -> Option<(&str, &[Word])> {
        let executable = self.executable()?;
        let arguments = self.argv().get(1..).unwrap_or(&[]);
        let egregore = if executable == "cargo" { egregore_arguments(arguments) } else { None };
        Some(egregore.map_or((executable, arguments), |arguments| ("egregore", arguments)))
    }

    /// Returns the program's arguments without its options and their values. The first ones name the subcommand.
    pub(super) fn operands(&self) -> Vec<&str> {
        let Some((program, arguments)) = self.invocation() else {
            return Vec::new();
        };
        let valued = GLOBAL_OPTIONS.iter().find(|(name, _)| *name == program).map_or(&[][..], |(_, valued)| valued);
        let is_cobra = ["gh", "glab"].contains(&program);
        let mut operands = Vec::new();
        let mut words = arguments.iter().map(|word| word.text.as_str());
        while let Some(word) = words.next() {
            if !word.starts_with('-') {
                operands.push(word);
            } else if (is_cobra && cobra_takes_next_word(word)) || takes_next_word(valued, word) {
                words.next();
            }
        }
        operands
    }

    /// Returns the substitutions in the command's words, input redirects, and other redirects.
    pub(super) fn substitutions(&self) -> impl Iterator<Item = &Substitution> {
        self.all_words().flat_map(|word| &word.substitutions)
    }

    /// Returns every word of the command but its assignment prefixes.
    pub(super) fn all_words(&self) -> impl Iterator<Item = &Word> {
        self.words.iter().chain(&self.inputs).chain(&self.others).chain(&self.here_strings)
    }

    /// Returns whether the command is a shell that reads its script from stdin, as in `bash <<'EOF'` or `sh -s`.
    fn is_shell_reading_stdin(&self) -> bool {
        matches!(self.shell_script(), Some(ScriptSource::Stdin))
    }

    /// Returns where a shell takes its script from, or `None` for a script file and for any other program.
    fn shell_script(&self) -> Option<ScriptSource<'_>> {
        let shell = self.program().filter(|program| SHELLS.contains(program))?;
        let mut rest = self.argv().get(1..).unwrap_or(&[]);
        let mut reads_argument = false;
        let mut reads_stdin = false;
        while let Some((option, tail)) = rest.split_first().filter(|(first, _)| first.text.starts_with(['-', '+'])) {
            let text = option.text.as_str();
            if text == "-" || text == "--" {
                rest = tail;
                break;
            }
            let name = text.trim_start_matches('-');
            let values = if text.starts_with("--") || LONG_SHELL_OPTIONS.contains(&name) {
                usize::from(VALUED_SHELL_OPTIONS.contains(&name))
            } else {
                reads_argument |= is_short_cluster_with(text, 'c');
                reads_stdin |= is_short_cluster_with(text, 's');
                named_shell_options(shell, text)
            };
            rest = tail.get(values..).unwrap_or(&[]);
        }
        match rest.first() {
            Some(script) if reads_argument => Some(ScriptSource::Argument(script)),
            Some(_) if !reads_stdin => None,
            _ => Some(ScriptSource::Stdin),
        }
    }

    /// Returns the command line `env -S` splits and runs, with the arguments that follow it, each of which stays one word.
    fn env_split_string(&self) -> Option<String> {
        let wrappers = self.words.len() - self.argv().len();
        let mut words = self.words.iter().take(wrappers).map(|word| word.text.as_str());
        words.find(|word| basename(word) == "env")?;
        while let Some(word) = words.next() {
            let split = match valued_in_cluster(word, |letter| is_valued(ENV.valued, letter)) {
                Some(('S', "")) => words.next(),
                Some(('S', split)) => Some(split),
                _ if word == "--split-string" => words.next(),
                _ => word.strip_prefix("--split-string="),
            };
            if let Some(split) = split {
                let arguments = self.argv().iter().map(|word| shell_quote(&word.text));
                // The string may start with options of env, so it stays a command line of env.
                return Some(std::iter::once(format!("env {split}")).chain(arguments).collect::<Vec<_>>().join(" "));
            }
        }
        None
    }

    fn is_empty(&self) -> bool {
        self.assignments.is_empty() && self.all_words().next().is_none()
    }

    /// Returns the script a shell, `eval`, or `env -S` would run from this command's arguments.
    fn handed_script(&self) -> Option<String> {
        if let Some(split) = self.env_split_string() {
            return Some(split);
        }
        if self.program()? == "eval" {
            let words: Vec<&str> = self.argv().iter().skip(1).map(|word| word.text.as_str()).collect();
            return Some(words.join(" "));
        }
        match self.shell_script()? {
            ScriptSource::Argument(script) => Some(script.text.clone()),
            ScriptSource::Stdin => None,
        }
    }
}

impl Word {
    /// Returns whether the word's whole value after `NAME=` is one command substitution, as in `T="$(cmd)"`.
    pub(super) fn is_assigned_one_substitution(&self) -> bool {
        self.assignment
            && self.text.ends_with('=')
            && self.text.matches('=').count() == 1
            && self.substitutions.len() == 1
    }
}

/// Returns whether `word` is a short-option cluster such as `-c`, `-lc`, or `-w` that holds `flag`.
pub(super) fn is_short_cluster_with(word: &str, flag: char) -> bool {
    word.strip_prefix('-').is_some_and(|letters| {
        !letters.is_empty() && letters.chars().all(|ch| ch.is_ascii_alphabetic()) && letters.contains(flag)
    })
}

fn basename(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// Returns the first option in a short cluster that takes a value, and what follows it in the cluster.
pub(super) fn valued_in_cluster(word: &str, is_valued: impl Fn(char) -> bool) -> Option<(char, &str)> {
    let letters = word.strip_prefix('-').filter(|letters| !letters.starts_with('-'))?;
    let (at, letter) = letters.char_indices().find(|(_, letter)| is_valued(*letter))?;
    Some((letter, letters.get(at + letter.len_utf8()..).unwrap_or("")))
}

/// Returns whether `letter` is an option in `valued`, which marks an option with `=` as [`Wrapper::valued`] does.
fn is_valued(valued: &[&str], letter: char) -> bool {
    valued.iter().any(|option| option.trim_end_matches('=').chars().eq(['-', letter]))
}

/// Returns whether the next word is the value of `word`, a long option or a short cluster.
fn takes_next_word(valued: &[&str], word: &str) -> bool {
    if word.starts_with("--") {
        return valued.contains(&word);
    }
    valued_in_cluster(word, |letter| is_valued(valued, letter))
        .is_some_and(|(letter, value)| value.is_empty() && valued.iter().any(|option| option.chars().eq(['-', letter])))
}

/// Returns whether Cobra, which `gh` and `glab` use, takes the word after `option` for its value while it looks for the
/// subcommand. It does so for every option that it does not know as a switch at that point.
fn cobra_takes_next_word(option: &str) -> bool {
    let is_switch = ["--", "--help", "--version"].contains(&option);
    !is_switch && !option.contains('=') && (option.starts_with("--") || option.len() == 2)
}

/// Returns how many of the next words name shell options for a short `cluster`, one for each `o` or `O`, as
/// `pipefail` does after `-euo`. In zsh, the rest of the cluster is the name.
fn named_shell_options(shell: &str, cluster: &str) -> usize {
    if shell == "zsh" { usize::from(cluster.ends_with(['o', 'O'])) } else { cluster.matches(['o', 'O']).count() }
}

/// Returns the arguments that `cargo run --package egregore -- ...` gives to egregore, or `None` when `arguments` make
/// cargo do anything else.
fn egregore_arguments(arguments: &[Word]) -> Option<&[Word]> {
    let arguments = match arguments {
        [toolchain, rest @ ..] if toolchain.text.starts_with('+') => rest,
        _ => arguments,
    };
    let (run, options) = skip_options(&CARGO_OPTIONS, arguments).split_first()?;
    let given = skip_options(&CARGO_OPTIONS, options);
    let mut options = options.iter().take(options.len() - given.len());
    (["run", "r"].contains(&run.text.as_str()) && options.any(|word| names_egregore(&word.text))).then_some(given)
}

/// Returns whether a word among the options of `cargo run` names the package egregore, alone or behind its option, as a
/// package ID, or by its manifest. A longer name that ends in `egregore` counts too, so the guard then checks more.
fn names_egregore(word: &str) -> bool {
    word.ends_with("crates/egregore/Cargo.toml")
        || word.split(['@', '#']).next().is_some_and(|package| package.ends_with("egregore"))
}

/// Returns `words` past the options and assignments that they start with.
fn skip_options<'a>(valued: &[&str], words: &'a [Word]) -> &'a [Word] {
    let mut rest = words;
    while let Some((first, tail)) = rest.split_first() {
        if first.text == "--" {
            return tail;
        } else if takes_next_word(valued, &first.text) {
            rest = tail.get(1..).unwrap_or(&[]);
        } else if first.text.starts_with('-') || first.assignment {
            rest = tail;
        } else {
            break;
        }
    }
    rest
}

impl Wrapper {
    /// Returns `words`, the wrapper's arguments, from the command it runs.
    fn skip_to_command<'a>(&self, words: &'a [Word]) -> &'a [Word] {
        skip_options(self.valued, words).get(self.operands..).unwrap_or(&[])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Closer {
    End,
    Paren,
}

struct PendingHeredoc {
    /// Index the heredoc's command takes in its script, so a shell reading the body can be given it as a script.
    command: usize,
    delimiter: String,
    strip_tabs: bool,
    body: HeredocBody,
}

/// Whether the shell expands a heredoc's body: it does unless the delimiter is quoted, as in `<<'EOF'`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeredocBody {
    Literal,
    Expanding,
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    /// How many scripts enclose the cursor.
    depth: usize,
    pending: Vec<PendingHeredoc>,
}

impl Parser {
    fn new(source: &str) -> Self {
        Self { chars: source.chars().collect(), pos: 0, depth: 0, pending: Vec::new() }
    }

    /// Returns a parser for `source`, text of this script that the shell reads as a script of its own.
    fn nested(&self, source: &str) -> Self {
        Self { depth: self.depth, ..Self::new(source) }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn script(&mut self, closer: Closer) -> Result<Script, ParseError> {
        if self.depth >= MAX_DEPTH {
            return Err(ParseError::NestedTooDeep);
        }
        self.depth += 1;
        let script = self.commands_until(closer);
        self.depth -= 1;
        script
    }

    fn commands_until(&mut self, closer: Closer) -> Result<Script, ParseError> {
        let mut script = Script::default();
        let mut current = Command::default();
        loop {
            self.skip_blanks();
            match self.peek() {
                None => {
                    if closer == Closer::Paren {
                        return Err(ParseError::UnclosedSubstitution);
                    }
                    self.finish(&mut script, &mut current)?;
                    return Ok(script);
                }
                Some('\n') => {
                    self.pos += 1;
                    self.finish(&mut script, &mut current)?;
                    self.read_heredocs(&mut script)?;
                }
                Some(')') => {
                    if closer == Closer::End {
                        return Err(ParseError::UnmatchedParenthesis);
                    }
                    self.pos += 1;
                    self.finish(&mut script, &mut current)?;
                    return Ok(script);
                }
                Some('(') if !current.words.is_empty() => self.function_definition(&mut current)?,
                Some('(') => {
                    self.pos += 1;
                    let inner = self.script(Closer::Paren)?;
                    script.absorb(inner);
                }
                Some('&') if self.peek_at(1) == Some('>') => {
                    self.pos += 1;
                    self.redirect(&mut current, script.commands.len())?;
                }
                Some(';' | '&' | '|') => {
                    while matches!(self.peek(), Some(';' | '&' | '|')) {
                        self.pos += 1;
                    }
                    self.finish(&mut script, &mut current)?;
                }
                Some('<' | '>') => self.redirect(&mut current, script.commands.len())?,
                Some('#') => self.skip_comment(),
                Some(_) => {
                    let start = self.pos;
                    let word = self.word()?;
                    if self.is_redirect_fd(start) {
                        continue;
                    }
                    if current.words.is_empty() && word.assignment {
                        current.assignments.push(word);
                    } else {
                        current.words.push(word);
                    }
                }
            }
        }
    }

    fn finish(&mut self, script: &mut Script, current: &mut Command) -> Result<(), ParseError> {
        let mut command = std::mem::take(current);
        if command.is_empty() {
            return Ok(());
        }
        if let Some(handed) = command.handed_script() {
            command.nested.push(self.nested(&handed).script(Closer::End)?);
        }
        if command.is_shell_reading_stdin() {
            for here_string in &command.here_strings {
                command.nested.push(self.nested(&here_string.text).script(Closer::End)?);
            }
        }
        script.commands.push(command);
        Ok(())
    }

    /// Reads `name() { ...; }` with the cursor on its `(`. The body follows as ordinary commands, and the name, which
    /// runs nothing here, is dropped.
    fn function_definition(&mut self, current: &mut Command) -> Result<(), ParseError> {
        self.pos += 1;
        self.skip_blanks();
        if self.next() != Some(')') {
            return Err(ParseError::UnmatchedParenthesis);
        }
        *current = Command::default();
        Ok(())
    }

    /// Returns whether the word read from `start` is a file descriptor number, as the `2` in `2>/dev/null`.
    fn is_redirect_fd(&self, start: usize) -> bool {
        matches!(self.peek(), Some('<' | '>'))
            && self
                .chars
                .get(start..self.pos)
                .is_some_and(|read| !read.is_empty() && read.iter().all(char::is_ascii_digit))
    }

    fn skip_blanks(&mut self) {
        loop {
            match (self.peek(), self.peek_at(1)) {
                (Some(' ' | '\t' | '\r'), _) => self.pos += 1,
                (Some('\\'), Some('\n')) => self.pos += 2,
                _ => return,
            }
        }
    }

    fn skip_comment(&mut self) {
        while self.peek().is_some_and(|ch| ch != '\n') {
            self.pos += 1;
        }
    }

    /// Reads a redirect operator and its target at `<` or `>`. `index` is the one `current` takes in its script.
    fn redirect(&mut self, current: &mut Command, index: usize) -> Result<(), ParseError> {
        let mut operator = String::new();
        while let Some(ch @ ('<' | '>' | '&' | '|' | '-')) = self.peek() {
            if ch == '-' && operator != "<<" {
                break;
            }
            operator.push(ch);
            self.pos += 1;
        }
        if self.peek() == Some('(') && (operator == "<" || operator == ">") {
            self.pos += 1;
            let script = self.script(Closer::Paren)?;
            current.others.push(Word { substitutions: vec![Substitution { script }], ..Word::default() });
            return Ok(());
        }
        self.skip_blanks();
        if operator == "<<" || operator == "<<-" {
            let start = self.pos;
            let delimiter = self.word()?;
            let quoted = self.chars.iter().skip(start).take(self.pos - start).any(|ch| matches!(ch, '\'' | '"' | '\\'));
            let body = if quoted { HeredocBody::Literal } else { HeredocBody::Expanding };
            let strip_tabs = operator == "<<-";
            self.pending.push(PendingHeredoc { command: index, delimiter: delimiter.text, strip_tabs, body });
            return Ok(());
        }
        let target = self.word()?;
        match operator.as_str() {
            "<" => current.inputs.push(target),
            "<<<" => current.here_strings.push(target),
            _ => current.others.push(target),
        }
        Ok(())
    }

    /// Reads the bodies of the heredocs opened on the line just ended.
    fn read_heredocs(&mut self, script: &mut Script) -> Result<(), ParseError> {
        for heredoc in std::mem::take(&mut self.pending) {
            let mut body = String::new();
            while self.peek().is_some() {
                let line = self.line();
                let compared = if heredoc.strip_tabs { line.trim_start_matches('\t') } else { line.as_str() };
                if compared == heredoc.delimiter {
                    break;
                }
                body.push_str(&line);
                body.push('\n');
            }
            if heredoc.body == HeredocBody::Expanding {
                let expanded = self.nested(&body).expanding_text()?;
                script.heredoc_substitutions.extend(expanded.substitutions);
                script.heredoc_expands |= expanded.expansions > 0;
            }
            if let Some(shell) =
                script.commands.get_mut(heredoc.command).filter(|command| command.is_shell_reading_stdin())
            {
                shell.nested.push(self.nested(&body).script(Closer::End)?);
            }
        }
        Ok(())
    }

    fn line(&mut self) -> String {
        let mut line = String::new();
        while let Some(ch) = self.next() {
            if ch == '\n' {
                break;
            }
            line.push(ch);
        }
        line
    }

    /// Reads text the way the shell expands an unquoted heredoc body, as one word.
    fn expanding_text(&mut self) -> Result<Word, ParseError> {
        let mut word = Word::default();
        while let Some(ch) = self.next() {
            match ch {
                '\\' => {
                    if let Some(escaped) = self.next() {
                        word.text.push(escaped);
                    }
                }
                '`' => self.backtick(&mut word)?,
                '$' if self.peek() == Some('(') => self.dollar_paren(&mut word)?,
                '$' if self.peek().is_some_and(starts_parameter) => word.expansions += 1,
                other => word.text.push(other),
            }
        }
        Ok(word)
    }

    fn word(&mut self) -> Result<Word, ParseError> {
        let mut word = Word::default();
        let mut plain = true;
        while let Some(ch) = self.peek() {
            match ch {
                ' ' | '\t' | '\r' | '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>' => break,
                '\\' => {
                    self.pos += 1;
                    plain = false;
                    match self.next() {
                        Some('\n') | None => {}
                        Some(escaped) => word.text.push(escaped),
                    }
                }
                '\'' => {
                    self.pos += 1;
                    plain = false;
                    self.single_quoted(&mut word)?;
                }
                '"' => {
                    self.pos += 1;
                    plain = false;
                    self.double_quoted(&mut word)?;
                }
                '`' => {
                    self.pos += 1;
                    plain = false;
                    self.backtick(&mut word)?;
                }
                '$' if self.peek_at(1) == Some('(') => {
                    self.pos += 1;
                    plain = false;
                    self.dollar_paren(&mut word)?;
                }
                '$' if self.peek_at(1) == Some('\'') => {
                    self.pos += 2;
                    plain = false;
                    self.ansi_quoted(&mut word)?;
                }
                '=' if plain && !word.assignment && is_name(&word.text) => {
                    self.pos += 1;
                    word.assignment = true;
                    word.text.push('=');
                }
                '$' if self.peek_at(1).is_some_and(starts_parameter) => {
                    self.pos += 1;
                    word.expansions += 1;
                    word.text.push('$');
                }
                '*' | '?' => {
                    self.pos += 1;
                    word.expansions += 1;
                    word.text.push(ch);
                }
                '~' if word.text.is_empty() || word.text.ends_with('=') => {
                    self.pos += 1;
                    word.expansions += 1;
                    word.text.push('~');
                }
                other => {
                    self.pos += 1;
                    word.text.push(other);
                }
            }
        }
        Ok(word)
    }

    fn single_quoted(&mut self, word: &mut Word) -> Result<(), ParseError> {
        loop {
            match self.next() {
                None => return Err(ParseError::UnclosedQuote),
                Some('\'') => return Ok(()),
                Some(ch) => word.text.push(ch),
            }
        }
    }

    fn ansi_quoted(&mut self, word: &mut Word) -> Result<(), ParseError> {
        loop {
            match self.next() {
                None => return Err(ParseError::UnclosedQuote),
                Some('\'') => return Ok(()),
                Some('\\') => self.ansi_escape(&mut word.text),
                Some(ch) => word.text.push(ch),
            }
        }
    }

    /// Reads an escape inside `$'...'` with the cursor just past its backslash.
    fn ansi_escape(&mut self, text: &mut String) {
        let Some(escape) = self.next() else {
            return;
        };
        let character = match escape {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'a' => '\x07',
            'b' => '\x08',
            'e' | 'E' => '\x1b',
            'f' => '\x0c',
            'v' => '\x0b',
            'x' => self.character_code(16, 2),
            'u' => self.character_code(16, 4),
            'U' => self.character_code(16, 8),
            '0'..='7' => {
                self.pos -= 1;
                self.character_code(8, 3)
            }
            '\\' | '\'' | '"' | '?' => escape,
            unknown => {
                text.push('\\');
                unknown
            }
        };
        text.push(character);
    }

    /// Reads the character whose code follows in at most `longest` digits of `radix`.
    fn character_code(&mut self, radix: u32, longest: usize) -> char {
        let mut code = 0;
        for _ in 0..longest {
            let Some(digit) = self.peek().and_then(|ch| ch.to_digit(radix)) else {
                break;
            };
            self.pos += 1;
            code = code * radix + digit;
        }
        char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
    }

    fn double_quoted(&mut self, word: &mut Word) -> Result<(), ParseError> {
        loop {
            match self.next() {
                None => return Err(ParseError::UnclosedQuote),
                Some('"') => return Ok(()),
                Some('\\') => match self.next() {
                    None => return Err(ParseError::UnclosedQuote),
                    Some('\n') => {}
                    Some(escaped @ ('$' | '`' | '"' | '\\')) => word.text.push(escaped),
                    Some(other) => {
                        word.text.push('\\');
                        word.text.push(other);
                    }
                },
                Some('`') => self.backtick(word)?,
                Some('$') if self.peek() == Some('(') => self.dollar_paren(word)?,
                Some('$') if self.peek().is_some_and(starts_parameter) => {
                    word.expansions += 1;
                    word.text.push('$');
                }
                Some(ch) => word.text.push(ch),
            }
        }
    }

    /// Reads `$( ... )` with the cursor on its `(`, or arithmetic `$(( ... ))`, which runs nothing.
    fn dollar_paren(&mut self, word: &mut Word) -> Result<(), ParseError> {
        if self.peek_at(1) == Some('(') {
            return self.arithmetic(word);
        }
        self.pos += 1;
        let script = self.script(Closer::Paren)?;
        word.substitutions.push(Substitution { script });
        Ok(())
    }

    /// Reads `$(( ... ))` with the cursor on its first `(`. Its variables count as expansions.
    fn arithmetic(&mut self, word: &mut Word) -> Result<(), ParseError> {
        self.pos += 2;
        let mut depth = 0_usize;
        loop {
            match self.next() {
                None => return Err(ParseError::UnclosedSubstitution),
                Some('(') => depth += 1,
                Some(')') if depth == 0 => {
                    return if self.next() == Some(')') { Ok(()) } else { Err(ParseError::UnmatchedParenthesis) };
                }
                Some(')') => depth -= 1,
                Some('$' | '`') => return Err(ParseError::SubstitutionInArithmetic),
                Some(ch) if ch.is_ascii_alphabetic() => word.expansions += 1,
                Some(_) => {}
            }
        }
    }

    /// Reads a backtick substitution with the cursor just past its opening backtick.
    fn backtick(&mut self, word: &mut Word) -> Result<(), ParseError> {
        let mut body = String::new();
        loop {
            match self.next() {
                None => return Err(ParseError::UnclosedSubstitution),
                Some('`') => break,
                Some('\\') => match self.next() {
                    None => return Err(ParseError::UnclosedSubstitution),
                    Some(escaped @ ('`' | '\\' | '$')) => body.push(escaped),
                    Some(other) => {
                        body.push('\\');
                        body.push(other);
                    }
                },
                Some(ch) => body.push(ch),
            }
        }
        word.substitutions.push(Substitution { script: self.nested(&body).script(Closer::End)? });
        Ok(())
    }
}

/// Returns whether `ch`, after `$`, starts a parameter the shell expands: a name, `{`, a digit, or a special one.
fn starts_parameter(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '{' | '?' | '@' | '*' | '#' | '!' | '$' | '-')
}

fn is_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

#[cfg(test)]
mod tests {
    use super::{ParseError, Script, parse};

    fn programs(script: &Script) -> Vec<String> {
        script.all_commands().iter().filter_map(|command| command.program()).map(str::to_owned).collect()
    }

    #[test]
    fn list_operators_and_newlines_separate_commands() {
        let script = parse("a 1 && b || c; d | e & f\ng").expect("parse");

        assert_eq!(programs(&script), ["a", "b", "c", "d", "e", "f", "g"]);
    }

    #[test]
    fn subshells_and_groups_are_read_as_their_commands() {
        let script = parse("(a; b) | { c; }").expect("parse");

        assert_eq!(programs(&script), ["a", "b", "c"]);
    }

    #[test]
    fn nested_substitutions_are_read_as_commands_inside_commands() {
        let script = parse("echo \"$(a $(b))\"").expect("parse");

        assert_eq!(programs(&script), ["echo", "a", "b"]);
        assert!(script.commands[0].words[1].text.is_empty());
    }

    #[test]
    fn backticks_are_substitutions_unless_escaped_or_single_quoted() {
        let live = parse("echo \"see `a`\"").expect("parse");
        let escaped = parse("echo \"see \\`a\\`\"").expect("parse");
        let single = parse("echo 'see `a`'").expect("parse");

        assert_eq!(live.commands[0].words[1].substitutions.len(), 1);
        assert_eq!(escaped.commands[0].words[1].text, "see `a`");
        assert!(escaped.commands[0].words[1].substitutions.is_empty());
        assert!(single.commands[0].words[1].substitutions.is_empty());
    }

    #[test]
    fn leading_assignments_are_separated_from_the_program() {
        let script = parse("A=1 B=\"$(x)\" prog arg C=2").expect("parse");
        let command = &script.commands[0];

        assert_eq!(command.assignments.len(), 2);
        assert!(command.assignments[1].is_assigned_one_substitution());
        assert_eq!(command.program(), Some("prog"));
        assert_eq!(command.words.len(), 3);
    }

    #[test]
    fn an_ansi_quoted_word_holds_the_characters_its_escapes_stand_for() {
        // Setup
        let source = r#"echo $'a\nb\tc\rd\x41\102\u0043\U00000044\\\'\"\?\q\a\b\e\f\v'"#;

        // Execute
        let script = parse(source).expect("parse");

        // Assert
        let expected = "a\nb\tc\rdABCD\\'\"?\\q\x07\x08\x1b\x0c\x0b";
        assert_eq!(script.commands[0].words[1].text, expected);
    }

    #[test]
    fn a_quoted_name_is_not_an_assignment() {
        let script = parse("\"A=$(x)\" prog").expect("parse");

        assert!(script.commands[0].assignments.is_empty());
    }

    #[test]
    fn unclosed_quotes_and_substitutions_cannot_be_read() {
        assert_eq!(parse("echo \"open").expect_err("quote"), ParseError::UnclosedQuote);
        assert_eq!(parse("echo 'open").expect_err("quote"), ParseError::UnclosedQuote);
        assert_eq!(parse("echo $(open").expect_err("sub"), ParseError::UnclosedSubstitution);
        assert_eq!(parse("echo `open").expect_err("sub"), ParseError::UnclosedSubstitution);
        assert_eq!(parse("echo )").expect_err("paren"), ParseError::UnmatchedParenthesis);
    }

    #[test]
    fn an_unquoted_heredoc_body_carries_its_substitutions_and_a_quoted_one_does_not() {
        let unquoted = parse("cat <<EOF\n$(a)\nEOF\n").expect("parse");
        let quoted = parse("cat <<'EOF'\n$(a) don't )\nEOF\n").expect("parse");

        assert_eq!(unquoted.heredoc_substitutions.len(), 1);
        assert!(quoted.heredoc_substitutions.is_empty());
    }

    #[test]
    fn a_heredoc_inside_a_substitution_may_hold_quotes_and_parentheses() {
        let script =
            parse("git commit -m \"$(cat <<'EOF'\nfix: it's done (mostly\nEOF\n)\" && git push").expect("parse");

        assert_eq!(programs(&script), ["git", "cat", "git"]);
    }

    #[test]
    fn shell_dash_c_and_eval_strings_are_read_as_scripts() {
        let shell = parse("bash -lc 'a \"$(b)\"'").expect("parse");
        let eval = parse("eval 'c; d'").expect("parse");

        assert_eq!(programs(&shell), ["bash", "a", "b"]);
        assert_eq!(programs(&eval), ["eval", "c", "d"]);
    }

    #[test]
    fn wrappers_and_reserved_words_are_skipped_to_find_the_program() {
        let script = parse("if true; then env -i FOO=1 /usr/bin/gh pr view; fi").expect("parse");

        assert_eq!(programs(&script), ["true", "gh"]);
    }

    #[test]
    fn a_comment_runs_to_the_end_of_its_line() {
        let script = parse("a # $(b\nc").expect("parse");

        assert_eq!(programs(&script), ["a", "c"]);
    }

    #[test]
    fn input_redirects_are_kept_apart_from_arguments() {
        let script = parse("gh issue comment 1 --body-file - < body.md 2>/dev/null").expect("parse");
        let command = &script.commands[0];

        assert_eq!(command.inputs[0].text, "body.md");
        assert_eq!(command.others[0].text, "/dev/null");
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::parse;
    use crate::shell_quote;

    proptest! {
        #[test]
        fn a_quoted_argument_reads_back_as_one_word_that_expands_nothing(argument in any::<String>()) {
            // Setup
            let source = format!("echo {}", shell_quote(&argument));

            // Execute
            let script = parse(&source).expect("quoted argument");

            // Assert
            let words: Vec<_> = script.commands.iter().flat_map(|command| &command.words).collect();
            prop_assert_eq!(words.iter().map(|word| word.text.as_str()).collect::<Vec<_>>(), ["echo", &argument]);
            prop_assert!(words.iter().all(|word| word.expansions == 0 && word.substitutions.is_empty()), "{words:?}");
        }
    }
}
