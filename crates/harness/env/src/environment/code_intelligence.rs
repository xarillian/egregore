//! Chooses the Claude Code code intelligence plugins a repository's languages call for, so an agent can ask a language
//! server for a definition or a file's symbols instead of searching text.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use egregore_contracts::error::Result;
use egregore_harness_core::environment::CodeIntelligence;

/// Variables through which git would read another repository than the one `-C` names.
pub(super) const GIT_LOCATION_VARS: [&str; 3] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"];

/// Each language's file extensions and the plugin that serves it.
const LANGUAGES: [(&[&str], &str); 3] = [
    (&["rs"], "rust-analyzer-lsp@claude-plugins-official"),
    (&["go"], "gopls-lsp@claude-plugins-official"),
    (&["py", "pyi"], "pyright-lsp@claude-plugins-official"),
];

/// Returns the plugins for the languages of the files in the repository at `root`, when `mode` enables detection.
///
/// The files are the ones git tracks plus the untracked ones it does not ignore, so build output and virtual
/// environments do not count. A root git cannot list, such as one outside any repository, calls for no plugin.
///
/// # Errors
///
/// Returns [`egregore_contracts::error::Error::Io`] when git cannot be run, which fails the launch: worktrees need git
/// too.
pub(super) fn plugins(mode: CodeIntelligence, root: &Path) -> Result<BTreeSet<&'static str>> {
    if mode == CodeIntelligence::Disabled {
        return Ok(BTreeSet::new());
    }
    let mut git = Command::new("git");
    for var in GIT_LOCATION_VARS {
        git.env_remove(var);
    }
    let listed =
        git.arg("-C").arg(root).args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"]).output()?;
    if !listed.status.success() {
        return Ok(BTreeSet::new());
    }
    let files = String::from_utf8_lossy(&listed.stdout);
    Ok(plugins_for(files.split('\0')))
}

/// Returns the plugins whose languages have a file among `files`.
fn plugins_for<'a>(files: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'static str> {
    let extensions: BTreeSet<&str> =
        files.into_iter().filter_map(|file| Path::new(file).extension().and_then(|ext| ext.to_str())).collect();
    LANGUAGES
        .iter()
        .filter(|(language_extensions, _)| language_extensions.iter().any(|ext| extensions.contains(ext)))
        .map(|(_, plugin)| *plugin)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_language_turns_on_its_own_plugin_only() {
        // Setup
        let cases = [
            ("src/main.rs", "rust-analyzer-lsp@claude-plugins-official"),
            ("cmd/server/main.go", "gopls-lsp@claude-plugins-official"),
            ("pkg/app.py", "pyright-lsp@claude-plugins-official"),
            ("stubs/app.pyi", "pyright-lsp@claude-plugins-official"),
        ];

        for (file, plugin) in cases {
            // Execute
            let chosen = plugins_for(["README.md", file]);

            // Assert
            assert_eq!(chosen, BTreeSet::from([plugin]), "{file}");
        }
    }

    #[test]
    fn a_repository_of_no_known_language_gets_no_plugin() {
        // Setup
        let files = ["README.md", "Makefile", "web/index.ts", "rs", "docs/go.md"];

        // Execute
        let chosen = plugins_for(files);

        // Assert
        assert!(chosen.is_empty(), "{chosen:?}");
    }

    #[test]
    fn a_repository_of_several_languages_gets_each_plugin() {
        // Setup
        let files = ["Cargo.toml", "crates/a/src/lib.rs", "tools/gen.go", "scripts/bench.py"];

        // Execute
        let chosen = plugins_for(files);

        // Assert
        assert_eq!(
            chosen,
            BTreeSet::from([
                "gopls-lsp@claude-plugins-official",
                "pyright-lsp@claude-plugins-official",
                "rust-analyzer-lsp@claude-plugins-official",
            ])
        );
    }
}
