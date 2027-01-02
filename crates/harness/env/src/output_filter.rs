//! Filters a shell command's output before an agent reads it, so the agent's context holds less repeated text. It
//! removes ANSI escape sequences, cargo's build progress lines, the rows of passing tests, and word-for-word repeats of
//! a diagnostic. It never touches a failing test's own output.

use std::borrow::Cow;
use std::collections::HashMap;
use std::iter::Peekable;
use std::str::Chars;

/// Cargo status verbs whose lines report build progress and name no result.
const PROGRESS_VERBS: [&str; 14] = [
    "Compiling",
    "Checking",
    "Downloading",
    "Downloaded",
    "Updating",
    "Locking",
    "Adding",
    "Fresh",
    "Blocking",
    "Documenting",
    "Packaging",
    "Verifying",
    "Unpacking",
    "Building",
];

/// Progress verbs cargo also uses for the rows that report a dependency change.
const CHANGE_VERBS: [&str; 3] = ["Updating", "Adding", "Locking"];

/// Status words that open a nextest row and so end the captured output of the test before it.
const NEXTEST_STATUSES: [&str; 11] =
    ["PASS", "FAIL", "SKIP", "SLOW", "LEAK", "TIMEOUT", "SIGSEGV", "SIGABRT", "SIGBUS", "ABORT", "Summary"];

/// Programs whose output is a file's text, which the filter leaves as it is.
const FILE_READERS: [&str; 9] = ["cat", "head", "tail", "sed", "bat", "nl", "less", "more", "tac"];

/// Column at which cargo right-aligns its status verbs.
const STATUS_WIDTH: usize = 12;

/// Words that open a rustc or clippy diagnostic.
const DIAGNOSTIC_LEVELS: [&str; 4] = ["error", "warning", "note", "help"];

/// Words whose line ends the diagnostic before it. A column-0 `note` or `help` belongs to the diagnostic above it.
const BLOCK_ENDING_LEVELS: [&str; 2] = ["error", "warning"];

/// A shell command's output after filtering, and how many of its lines the filter removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilteredOutput {
    text: String,
    removed_lines: usize,
}

impl FilteredOutput {
    /// Returns the filtered text, without the footer.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns how many lines of the original output the filter removed.
    #[must_use]
    pub const fn removed_lines(&self) -> usize {
        self.removed_lines
    }

    /// Returns the filtered text followed by the footer that states how many lines the filter removed.
    #[must_use]
    pub fn into_footed(self) -> String {
        append_footer(self.text, self.removed_lines)
    }
}

/// Filters a shell command's output. Returns `None` when the filter changes nothing, so the caller keeps the original.
#[must_use]
pub fn filter_shell_output(text: &str) -> Option<FilteredOutput> {
    let stripped = strip_ansi(text);
    let mut lines = split_lines(&stripped);
    mark_protected(&mut lines);
    let before = lines.len();
    lines.retain(|line| line.protected || !(is_progress_line(&line.body) || is_passing_test_row(&line.body)));
    let dropped = before - lines.len();
    let (merged, merged_away) = merge_repeated_diagnostics(lines);
    let filtered = join_lines(&merged);
    (filtered != text).then_some(FilteredOutput { text: filtered, removed_lines: dropped + merged_away })
}

/// Returns whether `command` prints a file's text, such as `cat src/lib.rs` or `git show HEAD:Cargo.toml`. Its
/// output stays as it is, since an agent needs a file's text unchanged.
#[must_use]
pub fn reads_files(command: &str) -> bool {
    let mut words = command.split_whitespace().skip_while(|word| word.contains('=') && !word.starts_with('-'));
    let program = words.next().map(|word| word.rsplit('/').next().unwrap_or(word));
    match program {
        Some("git") => git_subcommand(words).is_some_and(|sub| sub == "show" || sub == "cat-file"),
        Some(program) => FILE_READERS.contains(&program),
        None => false,
    }
}

/// Returns git's subcommand from the words after `git`, skipping global options and the values `-C` and `-c` take.
fn git_subcommand<'a>(mut words: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    while let Some(word) = words.next() {
        match word {
            "-C" | "-c" => {
                words.next();
            }
            option if option.starts_with('-') => {}
            subcommand => return Some(subcommand),
        }
    }
    None
}

/// Filters a command's `stdout` and `stderr` apart and returns both, with one footer for the lines removed from either
/// at the end of `stdout`, or of `stderr` when `stdout` is empty. Returns `None` when the filter changes neither.
#[must_use]
pub fn filter_shell_streams(stdout: &str, stderr: &str) -> Option<(String, String)> {
    let (filtered_stdout, filtered_stderr) = (filter_shell_output(stdout), filter_shell_output(stderr));
    if filtered_stdout.is_none() && filtered_stderr.is_none() {
        return None;
    }
    let removed = [&filtered_stdout, &filtered_stderr].into_iter().flatten().map(FilteredOutput::removed_lines).sum();
    let text_of =
        |filtered: Option<FilteredOutput>, original: &str| filtered.map_or_else(|| original.to_owned(), |f| f.text);
    let (stdout, stderr) = (text_of(filtered_stdout, stdout), text_of(filtered_stderr, stderr));
    Some(if stdout.is_empty() && !stderr.is_empty() {
        (stdout, append_footer(stderr, removed))
    } else {
        (append_footer(stdout, removed), stderr)
    })
}

/// Returns `text` followed, on its own line, by the footer stating that the filter removed `removed_lines` lines.
fn append_footer(mut text: String, removed_lines: usize) -> String {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let unit = if removed_lines == 1 { "line" } else { "lines" };
    text.push_str(&format!("[egregore filtered this output: removed {removed_lines} {unit}]"));
    text
}

/// One line of output: what a terminal shows, the carriage returns that ended it before its newline, and whether it
/// belongs to a failing test's captured output, which no pass after the ANSI pass may change.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line<'a> {
    body: Cow<'a, str>,
    ending: &'a str,
    protected: bool,
}

/// Returns `text` without CSI, OSC, and other escape sequences. An OSC sequence never runs past the end of its line.
fn strip_ansi(text: &str) -> Cow<'_, str> {
    if !text.contains('\x1b') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            skip_escape(&mut chars);
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// Skips the rest of an escape sequence whose `ESC` was just read.
fn skip_escape(chars: &mut Peekable<Chars<'_>>) {
    let in_range = |low: char, high: char| move |c: &char| (low..=high).contains(c);
    match chars.peek().copied() {
        Some('[') => {
            chars.next();
            while chars.next_if(in_range('\x30', '\x3f')).is_some() {}
            while chars.next_if(in_range('\x20', '\x2f')).is_some() {}
            chars.next_if(in_range('\x40', '\x7e'));
        }
        Some(']') => {
            chars.next();
            skip_osc(chars);
        }
        Some('\x20'..='\x2f') => {
            while chars.next_if(in_range('\x20', '\x2f')).is_some() {}
            chars.next_if(in_range('\x30', '\x7e'));
        }
        Some('\x30'..='\x7e') => {
            chars.next();
        }
        _ => {}
    }
}

/// Skips an OSC sequence's payload up to and including BEL or `ESC \`, stopping short of a newline.
fn skip_osc(chars: &mut Peekable<Chars<'_>>) {
    while let Some(c) = chars.next_if(|c| *c != '\n') {
        if c == '\x07' {
            return;
        }
        if c == '\x1b' {
            chars.next_if_eq(&'\\');
            return;
        }
    }
}

/// Splits `text` at newlines. A line that redraws itself with carriage returns keeps only the text after its last
/// one, which is what a terminal shows. Carriage returns that end the line are kept as its ending.
fn split_lines(text: &str) -> Vec<Line<'_>> {
    text.split('\n')
        .map(|raw| {
            let body = raw.trim_end_matches('\r');
            let ending = raw.get(body.len()..).unwrap_or_default();
            let shown = body.rsplit('\r').next().unwrap_or(body);
            Line { body: Cow::Borrowed(shown), ending, protected: false }
        })
        .collect()
}

fn join_lines(lines: &[Line<'_>]) -> String {
    let mut out = String::with_capacity(lines.iter().map(|line| line.body.len() + line.ending.len() + 1).sum());
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&line.body);
        out.push_str(line.ending);
    }
    out
}

/// Marks each line of a failing test's captured output. Under libtest it runs from a `---- <name> stdout ----` header
/// to the next `failures:`, `test result:`, or `---- ` header. Under nextest it runs from a `stdout ───`, `stderr ───`,
/// or `output ───` header to the next status row, summary, or separator.
fn mark_protected(lines: &mut [Line<'_>]) {
    let mut inside = false;
    for line in lines {
        let body = line.body.as_ref();
        if is_test_output_header(body) || is_nextest_output_header(body) {
            inside = true;
        } else if ends_test_output(body) {
            inside = false;
        }
        line.protected = inside;
    }
}

fn ends_test_output(line: &str) -> bool {
    let trimmed = line.trim_start();
    line.starts_with("---- ")
        || line == "failures:"
        || line.starts_with("test result:")
        || trimmed.starts_with("────")
        || trimmed.starts_with("------------")
        || trimmed.split_once(" [").is_some_and(|(status, _)| is_nextest_status(status))
}

/// Returns whether `text` is a nextest status, or one of a retried test, such as `TRY 1 FAIL`.
fn is_nextest_status(text: &str) -> bool {
    let retried = text.strip_prefix("TRY ").and_then(|rest| rest.split_once(' ')).map(|(_, status)| status);
    NEXTEST_STATUSES.contains(&retried.unwrap_or(text))
}

fn is_nextest_output_header(line: &str) -> bool {
    matches!(line.trim(), "stdout ───" | "stderr ───" | "output ───")
}

fn is_test_output_header(line: &str) -> bool {
    line.strip_prefix("---- ")
        .and_then(|rest| rest.strip_suffix(" ----"))
        .and_then(|rest| rest.strip_suffix(" stdout").or_else(|| rest.strip_suffix(" stderr")))
        .is_some_and(|name| !name.is_empty())
}

/// Returns whether `line` is cargo's right-aligned build progress, such as `   Compiling foo v0.1.0`. A
/// [`CHANGE_VERBS`] row that names a version, such as `    Updating serde v1.0.200 -> v1.0.229`, is the result of
/// `cargo update` or `cargo add` and stays.
fn is_progress_line(line: &str) -> bool {
    line.get(..STATUS_WIDTH).zip(line.get(STATUS_WIDTH..)).is_some_and(|(status, rest)| {
        let verb = status.trim_start_matches(' ');
        rest.starts_with(' ')
            && PROGRESS_VERBS.contains(&verb)
            && !(CHANGE_VERBS.contains(&verb) && names_version(rest))
    })
}

/// Returns whether `text` names a crate version, as `v1.2.3`, or a change from one version to another.
fn names_version(text: &str) -> bool {
    text.contains(" -> ")
        || text
            .split_whitespace()
            .any(|word| word.strip_prefix('v').is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit())))
}

/// Returns whether `line` is a libtest `test <name> ... ok` row or a nextest `PASS [<time>] <name>` row.
fn is_passing_test_row(line: &str) -> bool {
    is_libtest_pass(line) || is_nextest_pass(line)
}

fn is_libtest_pass(line: &str) -> bool {
    line.strip_prefix("test ")
        .and_then(|rest| rest.strip_suffix(" ... ok"))
        .is_some_and(|name| !name.is_empty() && !name.contains(' '))
}

fn is_nextest_pass(line: &str) -> bool {
    line.trim_start()
        .strip_prefix("PASS [")
        .and_then(|rest| rest.split_once("] "))
        .is_some_and(|(time, name)| time.trim_end().ends_with('s') && !name.trim().is_empty())
}

/// Returns whether `line` opens a diagnostic at one of `levels`: the level word, an optional `[CODE]`, then `: `.
fn opens_diagnostic(line: &str, levels: &[&str]) -> bool {
    levels.iter().filter_map(|level| line.strip_prefix(level)).any(|rest| {
        let after_code =
            rest.strip_prefix('[').and_then(|code| code.split_once(']')).filter(|(code, _)| !code.is_empty());
        after_code.map_or(rest, |(_, after)| after).starts_with(": ")
    })
}

/// Returns the `(start, end)` line ranges of the diagnostic blocks in `lines`. A block runs from the line that opens
/// it to the next blank line, protected line, or line at one of [`BLOCK_ENDING_LEVELS`].
fn diagnostic_blocks(lines: &[Line<'_>]) -> Vec<(usize, usize)> {
    let ends_block = |line: &Line<'_>| {
        line.protected || line.body.trim().is_empty() || opens_diagnostic(&line.body, &BLOCK_ENDING_LEVELS)
    };
    let mut blocks = Vec::new();
    let mut start = 0;
    while start < lines.len() {
        let mut end = start + 1;
        if !lines[start].protected && opens_diagnostic(&lines[start].body, &DIAGNOSTIC_LEVELS) {
            while end < lines.len() && !ends_block(&lines[end]) {
                end += 1;
            }
            blocks.push((start, end));
        }
        start = end;
    }
    blocks
}

/// Removes each diagnostic block that repeats an earlier one word for word, and adds a line after the first copy
/// saying how many times it occurred. Each removed copy leaves one line naming the diagnostic, so the output still
/// shows where it occurred. Returns the lines and how many lines the removed copies held.
fn merge_repeated_diagnostics(lines: Vec<Line<'_>>) -> (Vec<Line<'_>>, usize) {
    // Each distinct block maps to the index of its first copy's last line and how many times it occurred.
    let mut seen: HashMap<Vec<&str>, (usize, usize)> = HashMap::new();
    let mut repeated = vec![false; lines.len()];
    let mut repeat_starts = Vec::new();
    for (start, end) in diagnostic_blocks(&lines) {
        let key = lines[start..end].iter().map(|line| line.body.as_ref()).collect();
        let (_, count) = seen.entry(key).or_insert((end - 1, 0));
        *count += 1;
        if *count > 1 {
            repeated[start..end].fill(true);
            repeat_starts.push(start);
        }
    }
    let mut count_after = vec![0; lines.len()];
    for (last, count) in seen.into_values() {
        count_after[last] = count;
    }
    let removed = repeated.iter().filter(|repeat| **repeat).count();
    let mut out = Vec::with_capacity(lines.len());
    let mut markers = vec![None; lines.len()];
    for start in repeat_starts {
        let body = Cow::Owned(format!("(repeat of an earlier diagnostic: {})", lines[start].body));
        markers[start] = Some(Line { body, ending: lines[start].ending, protected: false });
    }
    for (((line, repeat), count), marker) in lines.into_iter().zip(repeated).zip(count_after).zip(markers) {
        out.extend(marker);
        if repeat {
            continue;
        }
        let ending = line.ending;
        out.push(line);
        if count > 1 {
            let body = Cow::Owned(format!("(this diagnostic occurred {count} times)"));
            out.push(Line { body, ending, protected: false });
        }
    }
    (out, removed)
}

#[cfg(test)]
mod tests {
    use super::{filter_shell_output, filter_shell_streams, reads_files};

    const FAILING_TEST_SECTION: &str = "\
failures:

---- tests::breaks stdout ----
   Compiling foo
test inner ... ok

thread 'tests::breaks' (2584682) panicked at src/lib.rs:14:68:
assertion `left == right` failed
  left: 2
 right: 3
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    tests::breaks

test result: FAILED. 2 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s
";

    const COMPILER_ERROR: &str = "\
error[E0308]: mismatched types
 --> src/lib.rs:1:50
  |
1 | pub fn add(a: u32, b: u32) -> u32 { let x: u32 = \"no\"; a + b + x }
  |                                            ---   ^^^^ expected `u32`, found `&str`
  |                                            |
  |                                            expected due to this
  |
help: consider borrowing here
  |
1 | pub fn add(a: u32, b: u32) -> u32 { let x: &u32 = \"no\"; a + b + x }
  |                                            +

For more information about this error, try `rustc --explain E0308`.
error: could not compile `fx` (lib) due to 1 previous error
";

    const CLIPPY_WARNING: &str = "\
warning: equal expressions as operands to `==`
 --> src/lib.rs:3:8
  |
3 |     if a == a { a + b } else { 0 }
  |        ^^^^^^
  |
  = help: for further information visit https://rust-lang.github.io/rust-clippy/rust-1.99.0/index.html#eq_op
  = note: `#[warn(clippy::eq_op)]` on by default
";

    const OTHER_CLIPPY_WARNING: &str = "\
warning: unused variable: `unused`
 --> src/lib.rs:2:9
  |
2 |     let unused = 3;
  |         ^^^^^^ help: if this is intentional, prefix it with an underscore: `_unused`
  |
  = note: `#[warn(unused_variables)]` (part of `#[warn(unused)]`) on by default
";

    fn filtered_text(input: &str) -> String {
        filter_shell_output(input).map_or_else(|| input.to_owned(), |filtered| filtered.text().to_owned())
    }

    #[test]
    fn colored_cargo_output_and_hyperlinks_lose_every_escape_sequence() {
        // Setup
        let input = "\x1b[1m\x1b[92m    Finished\x1b[0m `dev` profile\n\
                     see \x1b]8;;https://example.com\x1b\\the docs\x1b]8;;\x07 here\n";

        // Execute
        let filtered = filter_shell_output(input).expect("escapes are removed");

        // Assert
        assert_eq!(filtered.text(), "    Finished `dev` profile\nsee the docs here\n");
        assert_eq!(filtered.removed_lines(), 0);
    }

    #[test]
    fn a_line_redrawn_with_carriage_returns_keeps_only_its_last_segment() {
        // Setup
        let input = "fetching 10%\rfetching 50%\rfetching done\r\nnext\r\n";

        // Execute
        let text = filtered_text(input);

        // Assert
        assert_eq!(text, "fetching done\r\nnext\r\n");
    }

    #[test]
    fn crlf_output_without_anything_to_remove_is_left_alone() {
        // Setup
        let input = "Command exited with code 0.\n\nCommand output:\nhi-from-probe\r\n";

        // Execute
        let filtered = filter_shell_output(input);

        // Assert
        assert_eq!(filtered, None);
    }

    #[test]
    fn a_cargo_build_keeps_only_its_finished_line() {
        // Setup
        let input = "    Updating crates.io index
 Downloading crates ...
  Downloaded serde v1.0.229
   Compiling serde v1.0.229
    Checking egregore-domain v0.1.0 (/repo/crates/domain)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 4.39s
";

        // Execute
        let filtered = filter_shell_output(input).expect("progress is removed");

        // Assert
        assert_eq!(filtered.text(), "    Finished `dev` profile [unoptimized + debuginfo] target(s) in 4.39s\n");
        assert_eq!(filtered.removed_lines(), 5);
    }

    #[test]
    fn output_that_is_not_cargo_shaped_comes_back_as_none() {
        // Setup
        let inputs = ["Compiling the report\n  Compiling the report\n", "Cargo.toml\ncrates\ndocs\n", ""];

        // Execute
        let filtered = inputs.map(filter_shell_output);

        // Assert
        assert_eq!(filtered, [None, None, None]);
    }

    #[test]
    fn a_test_run_keeps_its_ignored_row_and_summary_and_drops_passing_rows() {
        // Setup
        let input = "     Running unittests src/lib.rs (target/debug/deps/fx-f32bc118f496b3b9)

running 4 tests
test tests::adds ... ok
test tests::slow ... ignored
test tests::adds_again ... ok
test tests::adds_more ... ok

test result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s
";

        // Execute
        let filtered = filter_shell_output(input).expect("passing rows are removed");

        // Assert
        assert_eq!(
            filtered.text(),
            "     Running unittests src/lib.rs (target/debug/deps/fx-f32bc118f496b3b9)

running 4 tests
test tests::slow ... ignored

test result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s
"
        );
        assert_eq!(filtered.removed_lines(), 3);
    }

    #[test]
    fn nextest_pass_rows_are_dropped_and_fail_rows_kept() {
        // Setup
        let input = "        PASS [   0.004s] egregore-domain hooks::tests::a\n        FAIL [   0.006s] egregore-domain hooks::tests::b\n";

        // Execute
        let text = filtered_text(input);

        // Assert
        assert_eq!(text, "        FAIL [   0.006s] egregore-domain hooks::tests::b\n");
    }

    #[test]
    fn a_failing_test_reaches_the_agent_unchanged() {
        // Setup
        let input = format!(
            "running 4 tests\ntest tests::adds ... ok\ntest tests::breaks ... FAILED\ntest tests::adds_again ... ok\n\n{FAILING_TEST_SECTION}"
        );

        // Execute
        let text = filtered_text(&input);

        // Assert
        assert_eq!(text, format!("running 4 tests\ntest tests::breaks ... FAILED\n\n{FAILING_TEST_SECTION}"));
    }

    #[test]
    fn a_compiler_error_reaches_the_agent_unchanged() {
        // Setup
        let input = format!("   Compiling fx v0.1.0 (/tmp/fx)\n{COMPILER_ERROR}");

        // Execute
        let text = filtered_text(&input);

        // Assert
        assert_eq!(text, COMPILER_ERROR);
    }

    #[test]
    fn a_clippy_warning_reaches_the_agent_unchanged() {
        // Setup
        let input =
            format!("    Checking fx v0.1.0 (/tmp/fx)\n{CLIPPY_WARNING}\nwarning: `fx` (lib) generated 1 warning\n");

        // Execute
        let text = filtered_text(&input);

        // Assert
        assert_eq!(text, format!("{CLIPPY_WARNING}\nwarning: `fx` (lib) generated 1 warning\n"));
    }

    #[test]
    fn a_repeated_diagnostic_is_merged_and_counted() {
        // Setup
        let input = format!("{CLIPPY_WARNING}\n{OTHER_CLIPPY_WARNING}\n{CLIPPY_WARNING}\n");

        // Execute
        let filtered = filter_shell_output(&input).expect("the repeat is merged");

        // Assert
        assert_eq!(
            filtered.text(),
            format!(
                "{CLIPPY_WARNING}(this diagnostic occurred 2 times)\n\n{OTHER_CLIPPY_WARNING}\n(repeat of an earlier diagnostic: warning: equal expressions as operands to `==`)\n\n"
            )
        );
        assert_eq!(filtered.removed_lines(), CLIPPY_WARNING.lines().count());
    }

    #[test]
    fn a_failing_tests_own_output_keeps_lines_that_look_like_progress_or_passing_rows() {
        // Setup
        let input = "---- tests::breaks stdout ----\n   Compiling foo\ntest inner ... ok\n\nfailures:\n";

        // Execute
        let filtered = filter_shell_output(input);

        // Assert
        assert_eq!(filtered, None);
    }

    #[test]
    fn the_footer_states_the_exact_count_of_removed_lines() {
        // Setup
        let input = "   Compiling a v0.1.0\n   Compiling b v0.1.0\n    Finished `dev` profile\n";

        // Execute
        let footed = filter_shell_output(input).expect("progress is removed").into_footed();

        // Assert
        assert_eq!(footed, "    Finished `dev` profile\n[egregore filtered this output: removed 2 lines]");
    }

    #[test]
    fn streams_share_one_footer_at_the_end_of_stdout_or_of_stderr_when_stdout_is_empty() {
        // Setup
        let progress = "   Compiling a v0.1.0\n    Finished `dev` profile\n";

        // Execute
        let both = filter_shell_streams(progress, progress);
        let stderr_only = filter_shell_streams("", progress);
        let neither = filter_shell_streams("ok\n", "");

        // Assert
        let footed = "    Finished `dev` profile\n[egregore filtered this output: removed 2 lines]";
        assert_eq!(both, Some((footed.to_owned(), "    Finished `dev` profile\n".to_owned())));
        let footed_one = "    Finished `dev` profile\n[egregore filtered this output: removed 1 line]";
        assert_eq!(stderr_only, Some((String::new(), footed_one.to_owned())));
        assert_eq!(neither, None);
    }

    #[test]
    fn a_failing_nextest_tests_output_keeps_lines_that_look_like_progress_or_passing_rows() {
        // Setup
        let input = "\
  TRY 1 FAIL [   0.006s] (1/2) fx tests::breaks
  stdout ───

    running 1 test
    Checking foo
        PASS (nested) ok

  stderr ───

    Updating bar

  TRY 2 FAIL [   0.006s] (1/2) fx tests::breaks
    Checking fx v0.1.0
        PASS [   0.004s] (2/2) fx tests::adds
────────────
     Summary [   0.010s] 2 tests run: 1 passed, 1 failed, 0 skipped
";

        // Execute
        let text = filtered_text(input);

        // Assert
        let outside = "    Checking fx v0.1.0\n        PASS [   0.004s] (2/2) fx tests::adds\n";
        assert_eq!(text, input.replace(outside, ""));
    }

    #[test]
    fn cargo_update_rows_that_name_a_version_stay() {
        // Setup
        let input = "    Updating crates.io index\n     Locking 2 packages to latest compatible versions\n    Updating serde v1.0.200 -> v1.0.229\n      Adding foo v0.3.0\n";

        // Execute
        let text = filtered_text(input);

        // Assert
        assert_eq!(text, "    Updating serde v1.0.200 -> v1.0.229\n      Adding foo v0.3.0\n");
    }

    #[test]
    fn commands_that_print_a_file_are_told_apart_from_builds() {
        // Setup
        let readers = [
            "cat src/lib.rs",
            "LC_ALL=C /usr/bin/head -n 5 Cargo.toml",
            "git -C repo show HEAD:Cargo.toml",
            "sed -n 1,9p x",
        ];
        let others = ["cargo test", "git status", "make check", ""];

        // Execute
        let read = readers.map(reads_files);
        let other = others.map(reads_files);

        // Assert
        assert_eq!(read, [true; 4]);
        assert_eq!(other, [false; 4]);
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::filter_shell_output;

    /// A line of cargo output: progress, a passing test, a diagnostic's lines, or plain text.
    fn cargo_line() -> impl Strategy<Value = String> {
        prop_oneof![
            "[a-z]{1,6}".prop_map(|name| format!("   Compiling {name} v0.1.0")),
            "[a-z]{1,6}".prop_map(|name| format!("test {name} ... ok")),
            "[a-c]".prop_map(|name| format!("warning: unused {name}")),
            "[a-c]".prop_map(|name| format!("error[E0308]: mismatched {name}")),
            "[a-c]".prop_map(|name| format!(" --> src/{name}.rs:1:1")),
            "[a-z ]{0,12}",
        ]
    }

    fn cargo_output() -> impl Strategy<Value = Vec<String>> {
        prop::collection::vec(cargo_line(), 1..20)
    }

    fn is_note(line: &str) -> bool {
        line.starts_with("(repeat of an earlier diagnostic: ") || line.starts_with("(this diagnostic occurred ")
    }

    fn filtered_text(output: &str) -> String {
        filter_shell_output(output).map_or_else(|| output.to_owned(), |filtered| filtered.text().to_owned())
    }

    proptest! {
        #[test]
        fn a_failing_tests_captured_output_survives_word_for_word(
            before in cargo_output(),
            captured in cargo_output(),
            after in cargo_output(),
        ) {
            // Setup
            let captured = format!("---- broken stdout ----\n{}\nfailures:", captured.join("\n"));
            let output = format!("{}\n{captured}\n{}", before.join("\n"), after.join("\n"));

            // Execute
            let shown = filtered_text(&output);

            // Assert
            prop_assert!(shown.contains(&captured), "{shown}");
        }

        #[test]
        fn every_distinct_diagnostic_is_still_shown(output in cargo_output()) {
            // Execute
            let shown = filtered_text(&output.join("\n"));

            // Assert
            let shown: Vec<&str> = shown.split('\n').collect();
            for line in output.iter().filter(|line| line.starts_with("warning: ") || line.starts_with("error[")) {
                prop_assert!(shown.contains(&line.as_str()), "{line} is missing from {shown:?}");
            }
        }

        #[test]
        fn the_filter_counts_every_line_it_removes(output in cargo_output()) {
            // Setup
            let text = format!("start\n{}", output.join("\n"));

            // Execute
            let shown = filtered_text(&text);
            let removed = filter_shell_output(&text).map_or(0, |filtered| filtered.removed_lines());

            // Assert
            let kept = shown.split('\n').filter(|line| !is_note(line)).count();
            prop_assert_eq!(kept + removed, output.len() + 1, "{}", shown);
        }

        #[test]
        fn no_escape_character_reaches_the_agent(output in "([a-z\\n\\r]|\\x1b|\\[|\\]|;|[0-9]|\\x07|\\\\){0,40}") {
            // Execute
            let shown = filtered_text(&output);

            // Assert
            prop_assert!(!shown.contains('\x1b'), "{shown:?}");
        }
    }
}
