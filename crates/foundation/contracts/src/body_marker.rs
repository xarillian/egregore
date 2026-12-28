//! The hidden marker lines egregore keeps in pull request bodies.

/// Returns `body` without the lines `is_marker` matches and without trailing whitespace, then with `marker` on a line
/// of its own at the end when there is one.
pub(crate) fn replace_marker_lines(body: &str, is_marker: impl Fn(&str) -> bool, marker: Option<&str>) -> String {
    // Split on `\n` alone, so that each kept line holds on to any `\r` and marking twice changes nothing more.
    let kept = body.split('\n').filter(|line| !is_marker(line)).collect::<Vec<_>>().join("\n");
    let text = kept.trim_end();
    match marker {
        None => text.to_owned(),
        Some(marker) if text.is_empty() => marker.to_owned(),
        Some(marker) => format!("{text}\n\n{marker}"),
    }
}
