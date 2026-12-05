//! Pattern matching for `.agents/guardrails` and `.agents/protected`.

use std::path::{Component, Path, PathBuf};

/// Parses non-empty, non-comment pattern lines from a guardrail or protected path list.
#[must_use]
pub fn listed_patterns(content: &str) -> Vec<&str> {
    content.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).collect()
}

/// Returns whether `pattern` covers `relative_path`.
///
/// Supports exact paths (`clippy.toml`), directory prefixes (`dir/`), and recursive filename or
/// directory matches (`**/AGENTS.md`, `**/.github/workflows/`). Component boundaries are respected
/// so `.cargo/` does not match `.cargo-backup/x`.
#[must_use]
pub fn covers(pattern: &str, relative_path: &Path) -> bool {
    if let Some(suffix) = pattern.strip_prefix("**/") {
        if let Some(dir) = suffix.strip_suffix('/') {
            if dir.is_empty() {
                return false;
            }
            let dir_parts: Vec<Component<'_>> = Path::new(dir).components().collect();
            let path_parts: Vec<Component<'_>> = relative_path.components().collect();
            return path_parts.windows(dir_parts.len()).any(|window| window == dir_parts.as_slice());
        }
        if suffix.is_empty() {
            return false;
        }
        let suffix_parts: Vec<Component<'_>> = Path::new(suffix).components().collect();
        let path_parts: Vec<Component<'_>> = relative_path.components().collect();
        return path_parts.len() >= suffix_parts.len() && path_parts.ends_with(&suffix_parts);
    }

    if let Some(directory) = pattern.strip_suffix('/') {
        if directory.is_empty() {
            return false;
        }
        return relative_path.starts_with(Path::new(directory));
    }

    relative_path == Path::new(pattern)
}

/// Returns the subset of `paths` covered by at least one pattern in `patterns`.
#[must_use]
pub fn covered_paths<'a>(paths: &'a [PathBuf], patterns: &[&str]) -> Vec<&'a Path> {
    paths.iter().map(PathBuf::as_path).filter(|path| patterns.iter().any(|pattern| covers(pattern, path))).collect()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{covered_paths, covers, listed_patterns};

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
}
