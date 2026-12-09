//! Reads the first error line out of a GitHub Actions job log.

/// Returns the first line of `log` that starts with `Error:`, without the timestamp and colour codes GitHub adds.
pub(super) fn first_error_line(log: &str) -> Option<String> {
    log.lines().map(plain_line).find(|line| line.starts_with("Error:"))
}

fn plain_line(line: &str) -> String {
    let line = strip_ansi(line);
    match line.split_once(' ') {
        Some((stamp, rest)) if is_timestamp(stamp) => rest.trim_start().to_owned(),
        _ => line.trim_start().to_owned(),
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
    use super::first_error_line;

    #[test]
    fn the_first_error_line_loses_its_timestamp() {
        let log = "2026-12-08T20:56:20.1000000Z Running review triage\n\
                   2026-12-08T20:56:22.7490096Z Error: Code forge error: Resource not accessible by integration\n\
                   2026-12-08T20:56:23.0000000Z Error: a later error\n";

        assert_eq!(
            first_error_line(log).as_deref(),
            Some("Error: Code forge error: Resource not accessible by integration")
        );
    }

    #[test]
    fn colour_codes_around_the_error_are_dropped() {
        let log = "2026-12-08T20:56:22.7490096Z \u{1b}[31;1mError: max_tokens_exceeded\u{1b}[0m\n";

        assert_eq!(first_error_line(log).as_deref(), Some("Error: max_tokens_exceeded"));
    }

    #[test]
    fn a_log_without_an_error_line_has_none() {
        let log = "2026-12-08T20:56:22.7490096Z ##[error]Process completed with exit code 1.\nError without colon\n";

        assert_eq!(first_error_line(log), None);
    }

    #[test]
    fn a_line_without_a_timestamp_is_read_as_it_is() {
        assert_eq!(first_error_line("Error: plain\n").as_deref(), Some("Error: plain"));
    }
}
