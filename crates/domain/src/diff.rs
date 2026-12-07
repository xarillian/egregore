//! A change's diff, with the files `.gitattributes` marks generated set aside from the lines it authors.

use std::path::PathBuf;

/// Most generated files [`ChangeDiff::for_model`] names; it counts the rest.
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
    /// Counts the lines the authored diff adds or removes; generated files never count.
    #[must_use]
    pub fn changed_lines(&self) -> usize {
        changed_lines(&self.authored)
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

    /// Renders what the decision model judges: the authored diff, then a note naming the generated files left out.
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
    use std::path::PathBuf;

    use super::{ChangeDiff, changed_lines};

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
