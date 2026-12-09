//! A change's diff, with the files `.gitattributes` marks generated set aside from the lines it authors.

use std::path::{Path, PathBuf};

use crate::guardrails::covers;

/// Maximum generated files [`ChangeDiff::for_model`] names before counting the rest.
const NAMED_GENERATED_FILES: usize = 20;

/// A change's unified diff without its generated files, and the generated files it also touches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeDiff {
    /// Unified diff of every changed file not marked generated.
    pub authored: String,
    /// Changed files marked generated, in the order git lists them.
    pub generated: Vec<PathBuf>,
}

impl ChangeDiff {
    /// Counts the lines the authored diff adds or removes, excluding generated files.
    #[must_use]
    pub fn changed_lines(&self) -> usize {
        changed_lines(&self.authored)
    }

    /// Counts the authored lines in all, and again leaving out files `exclude` covers.
    ///
    /// A file whose path cannot be read counts as code, so a misread errs toward holding the change.
    #[must_use]
    pub fn size(&self, exclude: &[String]) -> ChangeSize {
        let excluded = |path: &str| exclude.iter().any(|pattern| covers(pattern, Path::new(path)));
        file_sections(&self.authored).fold(ChangeSize { code: 0, all: 0 }, |size, section| {
            let lines = changed_lines(section);
            let code = if section_path(section).is_some_and(excluded) { 0 } else { lines };
            ChangeSize { code: size.code + code, all: size.all + lines }
        })
    }

    /// Names how many generated files the change touches, such as `3 generated files`, or `None` when it touches none.
    #[must_use]
    pub fn generated_files(&self) -> Option<String> {
        match self.generated.len() {
            0 => None,
            1 => Some("1 generated file".to_owned()),
            n => Some(format!("{n} generated files")),
        }
    }

    /// Renders the authored diff followed by a note naming any generated files left out.
    #[must_use]
    pub fn for_model(&self) -> String {
        if self.generated.is_empty() {
            return self.authored.clone();
        }
        let named = self.generated.iter().take(NAMED_GENERATED_FILES).map(|path| format!("# {}\n", path.display()));
        let unnamed = self.generated.len().saturating_sub(NAMED_GENERATED_FILES);
        let rest = (unnamed > 0).then(|| format!("# and {unnamed} more\n"));
        let header = "# Generated files left out of this diff, as .gitattributes marks them:\n".to_owned();
        [self.authored.clone(), header].into_iter().chain(named).chain(rest).collect()
    }
}

/// Lines a change adds or removes, counted outside the files its size leaves out and in all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeSize {
    pub code: usize,
    pub all: usize,
}

/// Splits a unified diff into one section per file. A hunk line starts with a space, `+`, `-`, or `\`, so a line
/// starting `diff --git ` always opens the next file.
fn file_sections(diff: &str) -> impl Iterator<Item = &str> {
    diff.split("\ndiff --git ")
}

/// Reads a file section's path from its `+++ b/` header, or its `--- a/` header when the change deletes the file.
fn section_path(section: &str) -> Option<&str> {
    let header = section.lines().take_while(|line| !line.starts_with("@@"));
    let (mut old, mut new) = (None, None);
    for line in header {
        if let Some(path) = line.strip_prefix("--- ") {
            old = Some(path);
        } else if let Some(path) = line.strip_prefix("+++ ") {
            new = Some(path);
        }
    }
    match new? {
        "/dev/null" => old?.strip_prefix("a/"),
        path => path.strip_prefix("b/"),
    }
}

/// Counts the lines a unified diff adds or removes, as a forge counts a pull request's additions and deletions.
///
/// Only lines inside hunks count, so a file header never does, even when a removed line itself starts with `--`.
#[must_use]
pub fn changed_lines(diff: &str) -> usize {
    let mut in_hunk = false;
    let mut count = 0;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            in_hunk = false;
        } else if line.starts_with("@@") {
            in_hunk = true;
        } else if in_hunk && (line.starts_with('+') || line.starts_with('-')) {
            count += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use std::iter;
    use std::path::PathBuf;

    use super::{ChangeDiff, ChangeSize, changed_lines};
    use crate::config::DEFAULT_SIZE_EXCLUDE;

    const AUTHORED: &str = "diff --git a/x.go b/x.go\n--- a/x.go\n+++ b/x.go\n@@ -1 +1 @@\n-a\n+b\n";

    fn with_generated(count: usize) -> ChangeDiff {
        let generated = (0..count).map(|i| PathBuf::from(format!("api/v{i}.pb.go"))).collect();
        ChangeDiff { authored: AUTHORED.to_owned(), generated }
    }

    #[test]
    fn changed_lines_counts_additions_and_removals_inside_hunks_only() {
        let diff = "diff --git a/x.sql b/x.sql\n--- a/x.sql\n+++ b/x.sql\n@@ -1,3 +1,3 @@\n context\n--- a removed SQL comment\n+-- an added SQL comment\n+select 1;\ndiff --git a/y b/y\nnew file mode 100644\n--- /dev/null\n+++ b/y\n@@ -0,0 +1 @@\n+y\n";

        assert_eq!(changed_lines(diff), 4);
    }

    #[test]
    fn changed_lines_of_an_empty_diff_is_zero() {
        assert_eq!(changed_lines(""), 0);
    }

    #[test]
    fn generated_files_never_count_as_changed_lines() {
        assert_eq!(with_generated(3).changed_lines(), 2);
    }

    fn file_diff(path: &str, lines: usize) -> String {
        let added: String = (0..lines).map(|i| format!("+line {i}\n")).collect();
        format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -0,0 +1,{lines} @@\n{added}")
    }

    fn default_exclude() -> Vec<String> {
        DEFAULT_SIZE_EXCLUDE.map(str::to_owned).to_vec()
    }

    #[test]
    fn size_leaves_test_and_documentation_files_out_of_the_code_count() {
        let deleted = "diff --git a/old/tests/gone.rs b/old/tests/gone.rs\ndeleted file mode 100644\n--- a/old/tests/gone.rs\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-a\n-b\n";
        let excluded =
            ["crates/x/tests/t.rs", "crates/integration/src/lib.rs", "src/a/tests.rs", "src/b_test.rs", "docs/SPEC.md"];
        let authored: String = iter::once(file_diff("src/lib.rs", 3))
            .chain(excluded.iter().map(|path| file_diff(path, 5)))
            .chain(iter::once(deleted.to_owned()))
            .collect();
        let diff = ChangeDiff { authored, generated: Vec::new() };

        let size = diff.size(&default_exclude());

        assert_eq!(size, ChangeSize { code: 3, all: 30 });
        assert_eq!(size.all, diff.changed_lines());
    }

    #[test]
    fn size_counts_a_file_whose_path_cannot_be_read_as_code() {
        let quoted = "diff --git \"a/docs/caf\\303\\251.md\" \"b/docs/caf\\303\\251.md\"\n--- \"a/docs/caf\\303\\251.md\"\n+++ \"b/docs/caf\\303\\251.md\"\n@@ -0,0 +1 @@\n+x\n";
        let unprefixed =
            "diff --git docs/SPEC.md docs/SPEC.md\n--- docs/SPEC.md\n+++ docs/SPEC.md\n@@ -0,0 +1 @@\n+x\n";
        let diff = ChangeDiff { authored: format!("{quoted}{unprefixed}"), generated: Vec::new() };

        assert_eq!(diff.size(&default_exclude()), ChangeSize { code: 2, all: 2 });
    }

    #[test]
    fn size_with_no_exclusions_counts_every_file_as_code() {
        let diff = ChangeDiff { authored: file_diff("docs/SPEC.md", 4), generated: Vec::new() };

        assert_eq!(diff.size(&[]), ChangeSize { code: 4, all: 4 });
    }

    #[test]
    fn names_how_many_generated_files_a_change_touches() {
        assert_eq!(with_generated(0).generated_files(), None);
        assert_eq!(with_generated(1).generated_files().as_deref(), Some("1 generated file"));
        assert_eq!(with_generated(2).generated_files().as_deref(), Some("2 generated files"));
    }

    #[test]
    fn a_diff_without_generated_files_reaches_the_model_unchanged() {
        assert_eq!(with_generated(0).for_model(), AUTHORED);
    }

    #[test]
    fn the_model_reads_which_generated_files_were_left_out() {
        let text = with_generated(2).for_model();

        assert_eq!(
            text,
            format!(
                "{AUTHORED}# Generated files left out of this diff, as .gitattributes marks them:\n# api/v0.pb.go\n# api/v1.pb.go\n"
            )
        );
    }

    #[test]
    fn the_model_reads_twenty_generated_file_names_and_a_count_of_the_rest() {
        let text = with_generated(23).for_model();

        assert!(text.contains("# api/v19.pb.go\n"), "{text}");
        assert!(!text.contains("api/v20.pb.go"), "{text}");
        assert!(text.ends_with("# and 3 more\n"), "{text}");
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::{ChangeDiff, changed_lines};

    /// A hunk line: a context, added, or removed line whose text may itself start with `-` or `+`.
    fn hunk_line() -> impl Strategy<Value = (char, String)> {
        (prop_oneof![Just(' '), Just('+'), Just('-')], "[a-z +-]{0,12}")
    }

    /// One file's section of a unified diff, with the number of lines it adds or removes.
    fn file_section() -> impl Strategy<Value = (String, usize)> {
        ("[a-z]{1,8}", prop::collection::vec(hunk_line(), 0..10)).prop_map(|(name, lines)| {
            let changed = lines.iter().filter(|(marker, _)| *marker != ' ').count();
            let hunk: String = lines.iter().map(|(marker, text)| format!("{marker}{text}\n")).collect();
            let section = format!("diff --git a/{name} b/{name}\n--- a/{name}\n+++ b/{name}\n@@ -1,1 +1,1 @@\n{hunk}");
            (section, changed)
        })
    }

    fn diff() -> impl Strategy<Value = (String, usize)> {
        prop::collection::vec(file_section(), 0..5).prop_map(|sections| {
            let total = sections.iter().map(|(_, changed)| changed).sum();
            (sections.into_iter().map(|(section, _)| section).collect(), total)
        })
    }

    proptest! {
        #[test]
        fn changed_lines_counts_every_added_or_removed_hunk_line((text, expected) in diff()) {
            prop_assert_eq!(changed_lines(&text), expected);
        }

        #[test]
        fn changed_lines_of_two_diffs_is_the_sum_of_each((first, _) in diff(), (second, _) in diff()) {
            prop_assert_eq!(changed_lines(&format!("{first}{second}")), changed_lines(&first) + changed_lines(&second));
        }

        #[test]
        fn a_size_never_counts_more_code_than_lines_in_all(
            (authored, _) in diff(),
            exclude in prop::collection::vec("[a-z]{1,8}|\\*\\*/[a-z]{1,8}|[a-z]{1,3}/", 0..4),
        ) {
            let change = ChangeDiff { authored, generated: Vec::new() };

            let size = change.size(&exclude);

            prop_assert!(size.code <= size.all, "{size:?}");
            prop_assert_eq!(size.all, change.changed_lines());
        }
    }
}
