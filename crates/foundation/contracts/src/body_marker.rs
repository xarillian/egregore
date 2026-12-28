//! The hidden marker lines egregore keeps in pull request bodies.

/// Returns `kept`, the lines of a body with its old marker lines left out, without trailing whitespace, then with
/// `marker` on a line of its own at the end when there is one.
///
/// A caller splits the body on `\n` alone, so that each kept line holds on to any `\r` and marking a body twice changes
/// nothing more.
pub(crate) fn end_with_marker<'a>(kept: impl Iterator<Item = &'a str>, marker: Option<&str>) -> String {
    let kept = kept.collect::<Vec<_>>().join("\n");
    let text = kept.trim_end();
    match marker {
        None => text.to_owned(),
        Some(marker) if text.is_empty() => marker.to_owned(),
        Some(marker) => format!("{text}\n\n{marker}"),
    }
}
