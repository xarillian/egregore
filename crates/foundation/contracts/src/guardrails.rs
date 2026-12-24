//! Pattern matching for `.agents/guardrails` and `.agents/protected`.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use crate::error::{Error, Result};

/// Parses non-empty, non-comment pattern lines from a guardrail or protected path list.
#[must_use]
pub fn listed_patterns(content: &str) -> Vec<&str> {
    content.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).collect()
}

/// Returns whether `pattern` covers `relative_path`.
///
/// Supports exact paths (`clippy.toml`), directory prefixes (`dir/`), and recursive filename or
/// directory matches (`**/AGENTS.md`, `**/.github/workflows/`). A `*` matches any run of characters
/// within one path component, so `**/*.md` covers `docs/SPEC.md` but `*.md` does not. Component
/// boundaries are respected so `.cargo/` does not match `.cargo-backup/x`.
#[must_use]
pub fn covers(pattern: &str, relative_path: &Path) -> bool {
    let path = components(relative_path);
    if let Some(suffix) = pattern.strip_prefix("**/") {
        if let Some(dir) = suffix.strip_suffix('/') {
            let dir = components(Path::new(dir));
            return !dir.is_empty() && path.windows(dir.len()).any(|window| components_match(&dir, window));
        }
        let name = components(Path::new(suffix));
        let tail = path.len().checked_sub(name.len()).and_then(|start| path.get(start..));
        return !name.is_empty() && tail.is_some_and(|tail| components_match(&name, tail));
    }

    if let Some(directory) = pattern.strip_suffix('/') {
        let directory = components(Path::new(directory));
        let head = path.get(..directory.len());
        return !directory.is_empty() && head.is_some_and(|head| components_match(&directory, head));
    }

    components_match(&components(Path::new(pattern)), &path)
}

fn components(path: &Path) -> Vec<&OsStr> {
    path.components().map(Component::as_os_str).collect()
}

fn components_match(patterns: &[&OsStr], names: &[&OsStr]) -> bool {
    patterns.len() == names.len() && patterns.iter().zip(names).all(|(pattern, name)| component_matches(pattern, name))
}

fn component_matches(pattern: &OsStr, name: &OsStr) -> bool {
    match (pattern.to_str(), name.to_str()) {
        (Some(pattern), Some(name)) => wildcard_matches(pattern, name),
        _ => pattern == name,
    }
}

/// Matches `name` against `pattern`, where each `*` stands for any run of characters.
///
/// Takes the first place each piece between two stars fits. A later place leaves less of the name for the pieces after
/// it, so trying one would only cost time.
fn wildcard_matches(pattern: &str, name: &str) -> bool {
    let Some((head, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let (pieces, tail) = rest.rsplit_once('*').unwrap_or(("", rest));
    let Some(mut unmatched) = name.strip_prefix(head).and_then(|name| name.strip_suffix(tail)) else {
        return false;
    };
    pieces.split('*').all(|piece| match unmatched.split_once(piece) {
        Some((_, after)) => {
            unmatched = after;
            true
        }
        None => false,
    })
}

/// Checks that `path` names one file in the checkout, as an approval request must. `is_dir` reports whether a path
/// names an existing directory there. A file that does not exist yet passes, since an agent may need to add one.
///
/// # Errors
///
/// Returns [`Error::Validation`] telling the agent to name each file when `path` is empty, the checkout itself, a
/// pattern, a directory, absolute, or outside the checkout.
pub fn validate_requested_file(path: &str, is_dir: impl Fn(&str) -> bool) -> Result<()> {
    let problem = if path.trim().is_empty() {
        Some("is empty".to_owned())
    } else if path.contains(['*', '?', '[', ']', '{', '}']) {
        Some(format!("\"{path}\" is a pattern"))
    } else if matches!(path, "." | "/") || path.ends_with('/') || is_dir(path) {
        Some(format!("\"{path}\" is a directory"))
    } else if Path::new(path).is_absolute() || Path::new(path).components().any(|c| c == Component::ParentDir) {
        Some(format!("\"{path}\" is outside the checkout"))
    } else {
        None
    };
    problem.map_or(Ok(()), |problem| {
        Err(Error::Validation(format!("--file must name one file; {problem}. Name each file you need to change.")))
    })
}

/// Returns the subset of `paths` covered by at least one pattern in `patterns`.
#[must_use]
pub fn covered_paths<'a>(paths: &'a [PathBuf], patterns: &[&str]) -> Vec<&'a Path> {
    paths.iter().map(PathBuf::as_path).filter(|path| patterns.iter().any(|pattern| covers(pattern, path))).collect()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{covered_paths, covers, listed_patterns, validate_requested_file};

    #[test]
    fn stars_match_their_pieces_in_order_without_sharing_characters() {
        // Setup
        let name = Path::new("abcabc");

        // Execute
        let matching = ["a*c", "*bc*bc", "a*b*c*", "**", "abc*abc"].map(|pattern| covers(pattern, name));
        let other = ["a*b", "*c*c*c*", "abca*cabc", "*ca*ab*"].map(|pattern| covers(pattern, name));

        // Assert
        assert_eq!(matching, [true; 5]);
        assert_eq!(other, [false; 4]);
    }

    #[test]
    fn a_pattern_of_many_stars_is_decided_without_trying_every_split() {
        // Setup
        let pattern = format!("{}z", "*a".repeat(40));
        let name = "a".repeat(200);

        // Execute
        let covered = covers(&pattern, Path::new(&name));

        // Assert
        assert!(!covered);
    }

    #[test]
    fn listed_patterns_skips_comments_and_blank_lines() {
        let raw = "\n# header comment\n  .agents/protected \n\n# another\n**/AGENTS.md\n";
        assert_eq!(listed_patterns(raw), vec![".agents/protected", "**/AGENTS.md"]);
    }

    #[test]
    fn exact_and_directory_patterns_respect_component_boundaries() {
        assert!(covers("clippy.toml", Path::new("clippy.toml")));
        assert!(!covers("clippy.toml", Path::new("sub/clippy.toml")));

        assert!(covers(".cargo/", Path::new(".cargo/config.toml")));
        assert!(covers(".cargo/", Path::new(".cargo/nested/mutants.toml")));
        assert!(!covers(".cargo/", Path::new(".cargo-backup/config.toml")));
    }

    #[test]
    fn double_star_prefix_matches_at_root_and_nested_depths() {
        assert!(covers("**/AGENTS.md", Path::new("AGENTS.md")));
        assert!(covers("**/AGENTS.md", Path::new("crates/runtime/AGENTS.md")));
        assert!(!covers("**/AGENTS.md", Path::new("crates/runtime/OTHER_AGENTS.md")));
        assert!(covers("**/.github/workflows/", Path::new(".github/workflows/ci.yml")));
        assert!(covers("**/.github/workflows/", Path::new("sub/.github/workflows/ci.yml")));
        assert!(!covers("**/.github/workflows/", Path::new(".github/workflows-backup/ci.yml")));
        assert!(!covers("**/", Path::new("README.md")));
        assert!(!covers("**//", Path::new("README.md")));
        assert!(!covers("/", Path::new("README.md")));
    }

    #[test]
    fn star_matches_any_run_of_characters_within_one_component() {
        assert!(covers("**/*.md", Path::new("docs/SPEC.md")));
        assert!(covers("**/*.md", Path::new("README.md")));
        assert!(covers("**/*_test.rs", Path::new("src/a/foo_test.rs")));
        assert!(covers("**/*_test.rs", Path::new("_test.rs")));
        assert!(!covers("**/*_test.rs", Path::new("src/a/foo_test.rs.orig")));
        assert!(covers("src/*/mod.rs", Path::new("src/a/mod.rs")));
        assert!(covers("crates/*/", Path::new("crates/domain/src/lib.rs")));
    }

    #[test]
    fn star_never_crosses_a_slash() {
        assert!(!covers("*.md", Path::new("docs/SPEC.md")));
        assert!(!covers("src/*.rs", Path::new("src/a/lib.rs")));
        assert!(!covers("**/*.md", Path::new("notes.md/todo.txt")));
    }

    #[test]
    fn covered_paths_filters_matching_paths_in_order() {
        let paths = vec![
            PathBuf::from("src/lib.rs"),
            PathBuf::from(".agents/guardrails"),
            PathBuf::from("crates/a/Cargo.toml"),
        ];
        let patterns = [".agents/", "**/Cargo.toml"];
        assert_eq!(
            covered_paths(&paths, &patterns),
            vec![Path::new(".agents/guardrails"), Path::new("crates/a/Cargo.toml")]
        );
    }

    #[test]
    fn an_approval_request_names_files_not_directories_or_patterns() {
        let refused = [
            (".agents/classifiers/", false),
            (".agents/*", false),
            (".", false),
            ("/", false),
            ("", false),
            ("src/{a,b}.rs", false),
            (".agents/lints", true),
            ("/etc/passwd", false),
            ("../other/file", false),
        ];

        for (path, is_dir) in refused {
            let message = validate_requested_file(path, |_| is_dir).expect_err(path).to_string();
            assert!(message.contains("Name each file you need to change."), "{path}: {message}");
        }
        assert!(validate_requested_file(".agents/guardrails", |_| false).is_ok());
        assert!(validate_requested_file(".agents/lints/new_lint.toml", |_| false).is_ok());
    }

    #[test]
    fn a_refusal_says_why_the_path_is_not_one_file() {
        let directory = validate_requested_file(".agents/lints", |_| true).expect_err("directory").to_string();
        let pattern = validate_requested_file("*", |_| false).expect_err("everything").to_string();

        assert!(directory.contains("\".agents/lints\" is a directory"), "{directory}");
        assert!(pattern.contains("\"*\" is a pattern"), "{pattern}");
    }
}

#[cfg(test)]
mod properties {
    use std::path::PathBuf;

    use proptest::prelude::*;

    use super::covers;

    /// A path component without wildcards that is never `.` or `..`.
    fn component() -> impl Strategy<Value = String> {
        "[a-z][a-z0-9_.-]{0,8}"
    }

    fn components(range: std::ops::Range<usize>) -> impl Strategy<Value = Vec<String>> {
        prop::collection::vec(component(), range)
    }

    fn path(parts: &[String]) -> PathBuf {
        parts.iter().collect()
    }

    proptest! {
        #[test]
        fn an_exact_path_covers_itself(parts in components(1..5)) {
            prop_assert!(covers(&parts.join("/"), &path(&parts)));
        }

        #[test]
        fn a_directory_pattern_covers_every_path_under_it(dir in components(1..3), rest in components(1..3)) {
            let pattern = format!("{}/", dir.join("/"));

            prop_assert!(covers(&pattern, &path(&[dir, rest].concat())));
        }

        #[test]
        fn a_directory_pattern_never_covers_a_sibling_sharing_its_prefix(
            dir in components(1..3),
            rest in components(1..3),
        ) {
            let pattern = format!("{}/", dir.join("/"));
            let mut sibling = dir;
            if let Some(last) = sibling.last_mut() {
                last.push_str("-backup");
            }

            prop_assert!(!covers(&pattern, &path(&[sibling, rest].concat())));
        }

        #[test]
        fn a_recursive_name_pattern_covers_the_name_under_any_directory(
            parents in components(0..4),
            name in component(),
        ) {
            let pattern = format!("**/{name}");
            let mut parts = parents;
            parts.push(name);

            prop_assert!(covers(&pattern, &path(&parts)));
        }

        #[test]
        fn a_lone_star_covers_exactly_one_component(parts in components(1..4)) {
            prop_assert_eq!(covers("*", &path(&parts)), parts.len() == 1);
        }
    }
}
