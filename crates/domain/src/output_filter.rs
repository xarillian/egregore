//! Filters a shell command's output before an agent reads it, so the agent's context holds less repeated text. It
//! removes ANSI escape sequences, cargo's build progress lines, the rows of passing tests, and word-for-word repeats of
//! a diagnostic. It never touches a failing test's own output.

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

/// Column at which cargo right-aligns its status verbs.
const STATUS_WIDTH: usize = 12;

/// Words that open a rustc or clippy diagnostic. The first two also end the diagnostic before them.
const DIAGNOSTIC_LEVELS: [&str; 4] = ["error", "warning", "note", "help"];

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
    pub fn with_footer(&self) -> String {
        append_footer(&self.text, self.removed_lines)
    }
}

/// Returns `text` followed, on its own line, by the footer stating that the filter removed `removed_lines` lines.
#[must_use]
pub fn append_footer(text: &str, removed_lines: usize) -> String {
    let unit = if removed_lines == 1 { "line" } else { "lines" };
    let separator = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
    format!("{text}{separator}[egregore filtered this output: removed {removed_lines} {unit}]")
}

/// Filters a shell command's output. Returns `None` when the filter changes nothing, so the caller keeps the original.
#[must_use]
pub fn filter_shell_output(text: &str) -> Option<FilteredOutput> {
    let lines = split_lines(&strip_ansi(text));
    let protected = protected_lines(&lines);
    let before = lines.len();
    let (kept, kept_protected): (Vec<Line>, Vec<bool>) = lines
        .into_iter()
        .zip(protected)
        .filter(|(line, guarded)| *guarded || !(is_progress_line(&line.body) || is_passing_test_row(&line.body)))
        .unzip();
    let dropped = before - kept.len();
    let (merged, merged_away) = merge_repeated_diagnostics(kept, &kept_protected);
    let filtered = join_lines(&merged);
    (filtered != text).then_some(FilteredOutput { text: filtered, removed_lines: dropped + merged_away })
}

/// One line of output: what a terminal shows, and the carriage returns that ended it before its newline.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    body: String,
    ending: String,
}

/// Returns `text` without CSI, OSC, and other escape sequences. An OSC sequence never runs past the end of its line.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            skip_escape(&mut chars);
        } else {
            out.push(ch);
        }
    }
    out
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
fn split_lines(text: &str) -> Vec<Line> {
    text.split('\n')
        .map(|raw| {
            let body = raw.trim_end_matches('\r');
            let ending = raw.get(body.len()..).unwrap_or_default();
            let shown = body.rsplit('\r').next().unwrap_or(body);
            Line { body: shown.to_owned(), ending: ending.to_owned() }
        })
        .collect()
}

fn join_lines(lines: &[Line]) -> String {
    lines.iter().map(|line| format!("{}{}", line.body, line.ending)).collect::<Vec<_>>().join("\n")
}

/// Marks each line of a failing test's captured output, from its `---- <name> stdout ----` header to the next
/// `failures:`, `test result:`, or `---- ` header.
fn protected_lines(lines: &[Line]) -> Vec<bool> {
    let mut inside = false;
    lines
        .iter()
        .map(|line| {
            let body = line.body.as_str();
            if is_test_output_header(body) {
                inside = true;
            } else if body.starts_with("---- ") || body == "failures:" || body.starts_with("test result:") {
                inside = false;
            }
            inside
        })
        .collect()
}

fn is_test_output_header(line: &str) -> bool {
    line.strip_prefix("---- ")
        .and_then(|rest| rest.strip_suffix(" ----"))
        .and_then(|rest| rest.strip_suffix(" stdout").or_else(|| rest.strip_suffix(" stderr")))
        .is_some_and(|name| !name.is_empty())
}

/// Returns whether `line` is cargo's right-aligned build progress, such as `   Compiling foo v0.1.0`.
fn is_progress_line(line: &str) -> bool {
    line.get(..STATUS_WIDTH)
        .zip(line.get(STATUS_WIDTH..))
        .is_some_and(|(status, rest)| rest.starts_with(' ') && PROGRESS_VERBS.contains(&status.trim_start_matches(' ')))
}

/// Returns whether `line` is a libtest `test <name> ... ok` row or a nextest `PASS [<time>] <name>` row.
fn is_passing_test_row(line: &str) -> bool {
    let libtest = line
        .strip_prefix("test ")
        .and_then(|rest| rest.strip_suffix(" ... ok"))
        .is_some_and(|name| !name.is_empty() && !name.contains(' '));
    let nextest = line
        .trim_start()
        .strip_prefix("PASS [")
        .and_then(|rest| rest.split_once("] "))
        .is_some_and(|(time, name)| time.trim_end().ends_with('s') && !name.trim().is_empty());
    libtest || nextest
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
/// it to the next blank line, protected line, or `error` or `warning` line. A column-0 `note` or `help` inside a block
/// belongs to it, since rustc writes such lines under the diagnostic they explain.
fn diagnostic_blocks(lines: &[Line], protected: &[bool]) -> Vec<(usize, usize)> {
    let ends_block = |index: usize| {
        protected[index]
            || lines[index].body.trim().is_empty()
            || opens_diagnostic(&lines[index].body, &DIAGNOSTIC_LEVELS[..2])
    };
    let mut blocks = Vec::new();
    let mut start = 0;
    while start < lines.len() {
        let mut end = start + 1;
        if !protected[start] && opens_diagnostic(&lines[start].body, &DIAGNOSTIC_LEVELS) {
            while end < lines.len() && !ends_block(end) {
                end += 1;
            }
            blocks.push((start, end));
        }
        start = end;
    }
    blocks
}

/// Removes each diagnostic block that repeats an earlier one word for word, and adds a line after the first copy
/// saying how many times it occurred. Returns the lines and how many lines the removed copies held.
fn merge_repeated_diagnostics(lines: Vec<Line>, protected: &[bool]) -> (Vec<Line>, usize) {
    let mut last_line_of_first_copy: HashMap<Vec<&str>, usize> = HashMap::new();
    let mut occurrences: HashMap<usize, usize> = HashMap::new();
    let mut repeated = vec![false; lines.len()];
    for (start, end) in diagnostic_blocks(&lines, protected) {
        let key: Vec<&str> = lines[start..end].iter().map(|line| line.body.as_str()).collect();
        if let Some(&last) = last_line_of_first_copy.get(&key) {
            *occurrences.entry(last).or_insert(1) += 1;
            repeated[start..end].fill(true);
        } else {
            last_line_of_first_copy.insert(key, end - 1);
        }
    }
    drop(last_line_of_first_copy);
    let removed = repeated.iter().filter(|repeat| **repeat).count();
    let mut out = Vec::with_capacity(lines.len());
    for ((index, line), repeat) in lines.into_iter().enumerate().zip(repeated) {
        if repeat {
            continue;
        }
        let count = occurrences.get(&index).map(|count| Line {
            body: format!("(this diagnostic occurred {count} times)"),
            ending: line.ending.clone(),
        });
        out.push(line);
        out.extend(count);
    }
    (out, removed)
}

#[cfg(test)]
mod tests {
    use super::{append_footer, filter_shell_output};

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
            format!("{CLIPPY_WARNING}(this diagnostic occurred 2 times)\n\n{OTHER_CLIPPY_WARNING}\n\n")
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
        let footed = filter_shell_output(input).expect("progress is removed").with_footer();

        // Assert
        assert_eq!(footed, "    Finished `dev` profile\n[egregore filtered this output: removed 2 lines]");
        assert_eq!(append_footer("ok", 1), "ok\n[egregore filtered this output: removed 1 line]");
    }
}
