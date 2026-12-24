//! Reads the first error line and cleaned log tail out of a GitHub Actions job log.

/// Returns the first line of `log` that starts with `Error:`, without the timestamp and colour codes GitHub adds.
pub(super) fn first_error_line(log: &str) -> Option<String> {
    log.lines().map(plain_line).find(|line| line.starts_with("Error:"))
}

/// Returns the cleaned tail of `log`, keeping at most `max_chars` characters on whole-line boundaries when possible.
///
/// Strips ANSI escape sequences and leading RFC 3339 timestamps while preserving indentation after the timestamp. Ends
/// at the last `##[error]` line when one exists so post-job cleanup steps do not crowd out the failing step; otherwise
/// ends at the last non-empty line.
pub(super) fn tail(log: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let cleaned: Vec<String> = log.lines().map(clean_line).collect();
    let Some(end) = cleaned
        .iter()
        .rposition(|line| line.starts_with("##[error]"))
        .or_else(|| cleaned.iter().rposition(|line| !line.is_empty()))
    else {
        return String::new();
    };
    let kept = &cleaned[..=end];
    let mut start = kept.len();
    let mut used_chars = 0usize;
    for (idx, line) in kept.iter().enumerate().rev() {
        let line_chars = line.chars().count();
        let separator = usize::from(start < kept.len());
        let added = line_chars.saturating_add(separator);
        if used_chars.saturating_add(added) > max_chars {
            break;
        }
        used_chars = used_chars.saturating_add(added);
        start = idx;
    }
    if start == kept.len() {
        return kept.last().map_or_else(String::new, |last| tail_chars(last, max_chars));
    }
    kept[start..].join("\n")
}

fn tail_chars(s: &str, max_chars: usize) -> String {
    let char_count = s.chars().count();
    s.chars().skip(char_count.saturating_sub(max_chars)).collect()
}

fn plain_line(line: &str) -> String {
    clean_line(line).trim_start().to_owned()
}

fn clean_line(line: &str) -> String {
    let line = strip_ansi(line);
    let line = line.strip_prefix('\u{feff}').unwrap_or(&line);
    if is_timestamp(line) {
        return String::new();
    }
    match line.split_once(' ') {
        Some((stamp, rest)) if is_timestamp(stamp) => rest.to_owned(),
        _ => line.to_owned(),
    }
}

/// Recognises the RFC 3339 stamp GitHub puts before every log line, such as `2026-12-08T20:56:22.7490096Z`.
fn is_timestamp(word: &str) -> bool {
    word.ends_with('Z') && word.get(4..5) == Some("-") && word.get(10..11) == Some("T")
}

/// Drops ANSI control sequences: an escape, `[`, parameters, and one final letter.
fn strip_ansi(line: &str) -> String {
    let mut plain = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            plain.push(c);
            continue;
        }
        if chars.next() == Some('[') {
            chars.by_ref().find(char::is_ascii_alphabetic);
        }
    }
    plain
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::ports::JOB_LOG_TAIL_MAX_CHARS;

    use super::{first_error_line, tail};

    #[test]
    fn the_first_error_line_loses_its_timestamp() {
        // Setup
        let log = "2026-12-08T20:56:20.1000000Z Running review triage\n\
                   2026-12-08T20:56:22.7490096Z Error: Code forge error: Resource not accessible by integration\n\
                   2026-12-08T20:56:23.0000000Z Error: a later error\n";

        // Execute
        let line = first_error_line(log);

        // Assert
        assert_eq!(line.as_deref(), Some("Error: Code forge error: Resource not accessible by integration"));
    }

    #[test]
    fn colour_codes_around_the_error_are_dropped() {
        // Setup
        let log = "2026-12-08T20:56:22.7490096Z \u{1b}[31;1mError: max_tokens_exceeded\u{1b}[0m\n";

        // Execute
        let line = first_error_line(log);

        // Assert
        assert_eq!(line.as_deref(), Some("Error: max_tokens_exceeded"));
    }

    #[test]
    fn a_log_without_an_error_line_has_none() {
        // Setup
        let log = "2026-12-08T20:56:22.7490096Z ##[error]Process completed with exit code 1.\nError without colon\n";

        // Execute
        let line = first_error_line(log);

        // Assert
        assert_eq!(line, None);
    }

    #[test]
    fn a_line_without_a_timestamp_is_read_as_it_is() {
        // Setup
        let log = "Error: plain\n";

        // Execute
        let line = first_error_line(log);

        // Assert
        assert_eq!(line.as_deref(), Some("Error: plain"));
    }

    #[test]
    fn tail_strips_timestamps_and_ansi_while_preserving_indentation() {
        // Setup
        let log = "\u{feff}2026-12-08T20:56:20.1000000Z \u{1b}[36mrunning 1 test\u{1b}[0m\n\
                   2026-12-08T20:56:21.0000000Z\n\
                   2026-12-08T20:56:21.1000000Z     assertion `left == right` failed\n\
                   2026-12-08T20:56:22.7490096Z ##[error]Process completed with exit code 1.\n";

        // Execute
        let result = tail(log, JOB_LOG_TAIL_MAX_CHARS);

        // Assert
        assert!(!result.contains('\u{1b}'), "{result}");
        assert!(!result.contains("2026-12-08T"), "{result}");
        assert_eq!(
            result,
            "running 1 test\n\n    assertion `left == right` failed\n##[error]Process completed with exit code 1."
        );
    }

    #[test]
    fn tail_ends_at_the_last_github_error_marker_before_post_job_cleanup() {
        // Setup
        let log = "2026-12-08T20:56:20.1000000Z test failed\n\
                   2026-12-08T20:56:22.7490096Z ##[error]Process completed with exit code 1.\n\
                   2026-12-08T20:56:23.0000000Z Post job cleanup.\n\
                   2026-12-08T20:56:24.0000000Z Cleaning up orphan processes\n";

        // Execute
        let result = tail(log, JOB_LOG_TAIL_MAX_CHARS);

        // Assert
        assert_eq!(result, "test failed\n##[error]Process completed with exit code 1.");
    }

    #[test]
    fn tail_without_error_marker_ends_at_last_non_empty_line() {
        // Setup
        let log = "2026-12-08T20:56:20.1000000Z step one\n\
                   2026-12-08T20:56:21.0000000Z step two\n\
                   2026-12-08T20:56:22.0000000Z\n\
                   \n";

        // Execute
        let result = tail(log, JOB_LOG_TAIL_MAX_CHARS);

        // Assert
        assert_eq!(result, "step one\nstep two");
    }

    #[test]
    fn tail_keeps_whole_lines_within_max_chars_for_long_logs() {
        // Setup
        let log: String = (0..10_000).map(|i| format!("2026-12-08T20:56:20.1000000Z line-{i:05}\n")).collect();

        // Execute
        let result = tail(&log, JOB_LOG_TAIL_MAX_CHARS);

        // Assert
        assert!(result.chars().count() <= JOB_LOG_TAIL_MAX_CHARS);
        assert!(result.ends_with("line-09999"), "{result}");
        let first_line = result.lines().next().expect("non-empty tail");
        assert!(first_line.starts_with("line-"), "expected whole line boundary, got: {first_line}");
    }

    #[test]
    fn tail_truncates_an_oversized_single_line_by_char_count() {
        // Setup
        let prefix = "é".repeat(5_000);
        let suffix = "─".repeat(4_000);
        let log = format!("2026-12-08T20:56:20.1000000Z {prefix}{suffix}\n");

        // Execute
        let result = tail(&log, JOB_LOG_TAIL_MAX_CHARS);

        // Assert
        assert_eq!(result.chars().count(), JOB_LOG_TAIL_MAX_CHARS);
        assert_eq!(result, "─".repeat(JOB_LOG_TAIL_MAX_CHARS));
    }

    #[test]
    fn tail_returns_empty_for_blank_logs() {
        // Setup
        let log = "2026-12-08T20:56:20.1000000Z\n\n";

        // Execute
        let result = tail(log, JOB_LOG_TAIL_MAX_CHARS);

        // Assert
        assert_eq!(result, "");
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::tail;

    fn log_lines() -> impl Strategy<Value = Vec<String>> {
        prop::collection::vec("[a-zé][a-zé ]{0,20}", 1..12)
    }

    proptest! {
        #[test]
        fn a_tail_is_the_end_of_the_log_within_the_limit(lines in log_lines(), max_chars in 1_usize..200) {
            // Setup
            let log = lines.join("\n");

            // Execute
            let tail = tail(&log, max_chars);

            // Assert
            prop_assert!(tail.chars().count() <= max_chars, "{tail:?}");
            prop_assert!(!tail.is_empty() && log.ends_with(&tail), "{tail:?}");
        }

        #[test]
        fn the_stamps_and_colours_github_adds_never_change_the_tail(lines in log_lines(), max_chars in 1_usize..200) {
            // Setup
            let decorated: Vec<String> =
                lines.iter().map(|line| format!("2026-12-08T20:56:22.7490096Z \u{1b}[36;1m{line}\u{1b}[0m")).collect();

            // Execute
            let tail_of_decorated = tail(&decorated.join("\n"), max_chars);

            // Assert
            prop_assert_eq!(tail_of_decorated, tail(&lines.join("\n"), max_chars));
        }
    }
}
