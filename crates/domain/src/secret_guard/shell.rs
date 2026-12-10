//! Reads a shell command into the structure the secret guard's rules need: simple commands, their assignment
//! prefixes and words, the command substitutions inside them, heredocs, and the scripts `sh -c` and `eval` run.
//!
//! This is not a shell. It reads quoting, substitution, and command boundaries closely enough to find what a command
//! would run and what it would send, and it refuses what it cannot read.

use std::fmt;

/// Every simple command of a script, with subshells and groups flattened in, since the rules ask what runs anywhere.
#[derive(Debug, Default)]
pub(super) struct Script {
    pub(super) commands: Vec<Command>,
    /// Substitutions in heredocs whose delimiter is unquoted, which the shell runs before the heredoc is read.
    pub(super) heredoc_substitutions: Vec<Substitution>,
}

/// One simple command: `NAME=value` prefixes, then the program and its arguments, then where it reads and writes.
#[derive(Debug, Default)]
pub(super) struct Command {
    pub(super) assignments: Vec<Word>,
    pub(super) words: Vec<Word>,
    /// Files redirected into the command with `<`.
    pub(super) inputs: Vec<Word>,
    /// Output redirect targets, here-strings, and process substitutions.
    pub(super) others: Vec<Word>,
    /// Scripts the command hands to another shell: `sh -c '...'` and `eval ...`.
    pub(super) nested: Vec<Script>,
}

/// A word with its quotes removed. `text` leaves out every substitution, whose script is kept separately.
#[derive(Debug, Default)]
pub(super) struct Word {
    pub(super) text: String,
    pub(super) substitutions: Vec<Substitution>,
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
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnclosedQuote => "a quote is never closed",
            Self::UnclosedSubstitution => "a command substitution is never closed",
            Self::UnmatchedParenthesis => "a `)` closes nothing",
        })
    }
}

/// Reads `source` as a shell script.
pub(super) fn parse(source: &str) -> Result<Script, ParseError> {
    Parser::new(source).script(Closer::End)
}

/// Words that open or close a compound command; the program is the word after them.
const RESERVED: [&str; 13] =
    ["!", "{", "}", "if", "then", "else", "elif", "fi", "do", "done", "while", "until", "time"];
/// Programs that run the command named in their arguments.
const WRAPPERS: [&str; 6] = ["env", "command", "exec", "nohup", "sudo", "builtin"];
const SHELLS: [&str; 4] = ["sh", "bash", "zsh", "dash"];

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
    }
}

impl Command {
    /// Returns the program and its arguments, past reserved words and wrappers such as `env` and `command`.
    pub(super) fn argv(&self) -> &[Word] {
        let mut rest = self.words.as_slice();
        while let Some((first, tail)) = rest.split_first() {
            if RESERVED.contains(&first.text.as_str()) {
                rest = tail;
            } else if WRAPPERS.contains(&basename(&first.text)) {
                rest = skip_wrapper_options(tail);
            } else {
                break;
            }
        }
        rest
    }

    /// Returns the program's file name, such as `gh` for `/opt/homebrew/bin/gh`.
    pub(super) fn program(&self) -> Option<&str> {
        self.argv().first().map(|word| basename(&word.text))
    }

    /// Returns the substitutions in the command's words, input redirects, and other redirects.
    pub(super) fn substitutions(&self) -> impl Iterator<Item = &Substitution> {
        self.words.iter().chain(&self.inputs).chain(&self.others).flat_map(|word| &word.substitutions)
    }

    fn is_empty(&self) -> bool {
        self.assignments.is_empty() && self.words.is_empty() && self.inputs.is_empty() && self.others.is_empty()
    }

    /// Returns the script a shell or `eval` would run from this command's arguments.
    fn handed_script(&self) -> Option<String> {
        let argv = self.argv();
        let program = self.program()?;
        if program == "eval" {
            let words: Vec<&str> = argv.iter().skip(1).map(|word| word.text.as_str()).collect();
            return Some(words.join(" "));
        }
        if !SHELLS.contains(&program) {
            return None;
        }
        let flag = argv.iter().skip(1).position(|word| is_short_cluster_with(&word.text, 'c'))?;
        argv.get(flag + 2).map(|word| word.text.clone())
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

pub(super) fn basename(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

fn skip_wrapper_options(words: &[Word]) -> &[Word] {
    let mut rest = words;
    while let Some((first, tail)) = rest.split_first()
        && (first.text.starts_with('-') || first.assignment)
    {
        rest = tail;
    }
    rest
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Closer {
    End,
    Paren,
}

struct PendingHeredoc {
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
    pending: Vec<PendingHeredoc>,
}

impl Parser {
    fn new(source: &str) -> Self {
        Self { chars: source.chars().collect(), pos: 0, pending: Vec::new() }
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
                Some('(') => {
                    self.pos += 1;
                    let inner = self.script(Closer::Paren)?;
                    script.absorb(inner);
                }
                Some('&') if self.peek_at(1) == Some('>') => {
                    self.pos += 1;
                    self.redirect(&mut current)?;
                }
                Some(';' | '&' | '|') => {
                    while matches!(self.peek(), Some(';' | '&' | '|')) {
                        self.pos += 1;
                    }
                    self.finish(&mut script, &mut current)?;
                }
                Some('<' | '>') => self.redirect(&mut current)?,
                Some('#') => self.skip_comment(),
                Some(_) => {
                    let word = self.word()?;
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
            command.nested.push(parse(&handed)?);
        }
        script.commands.push(command);
        Ok(())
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

    /// Reads a redirect operator and its target at `<` or `>`.
    fn redirect(&mut self, current: &mut Command) -> Result<(), ParseError> {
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
            self.pending.push(PendingHeredoc { delimiter: delimiter.text, strip_tabs: operator == "<<-", body });
            return Ok(());
        }
        let target = self.word()?;
        if operator == "<" {
            current.inputs.push(target);
        } else {
            current.others.push(target);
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
                script.heredoc_substitutions.extend(Parser::new(&body).expanding_text()?);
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

    /// Reads text the way the shell expands an unquoted heredoc body, returning its substitutions.
    fn expanding_text(&mut self) -> Result<Vec<Substitution>, ParseError> {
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
                other => word.text.push(other),
            }
        }
        Ok(word.substitutions)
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
                Some('\\') => {
                    if let Some(escaped) = self.next() {
                        word.text.push(escaped);
                    }
                }
                Some(ch) => word.text.push(ch),
            }
        }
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
                Some(ch) => word.text.push(ch),
            }
        }
    }

    /// Reads `$( ... )` with the cursor on its `(`.
    fn dollar_paren(&mut self, word: &mut Word) -> Result<(), ParseError> {
        self.pos += 1;
        let script = self.script(Closer::Paren)?;
        word.substitutions.push(Substitution { script });
        Ok(())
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
        word.substitutions.push(Substitution { script: parse(&body)? });
        Ok(())
    }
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
