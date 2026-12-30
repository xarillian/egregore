//! The deprecated functions of the mod API, and where a mod's scripts use them.

use anyhow::Context as _;
use regex::{Captures, Regex};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::MOD_API_VERSION;

/// An export that a declaration file marks with `@deprecated`.
#[derive(Debug, PartialEq)]
struct Deprecation {
    function: String,
    /// The text after `@deprecated`, which names what to use instead.
    replacement: String,
}

/// A line of a mod's script that uses a deprecated function.
#[derive(Debug, PartialEq)]
pub(super) struct DeprecatedUse {
    /// The script, relative to the mod's folder.
    file: PathBuf,
    line: usize,
    module: String,
    function: String,
    replacement: String,
}

impl std::fmt::Display for DeprecatedUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { file, line, module, function, replacement } = self;
        write!(
            f,
            "{}:{line}: {function} of \"{module}\" is deprecated. {replacement} It works until version {} of the mod API.",
            file.display(),
            MOD_API_VERSION + 1
        )
    }
}

/// Returns each export whose doc comment has `@deprecated`. The replacement ends at the next tag.
fn deprecations(declarations: &str) -> anyhow::Result<Vec<Deprecation>> {
    let documented_export = Regex::new(
        r"/\*\*(?<doc>(?:[^*]|\*+[^*/])*)\*+/\s*export (?:declare )?(?:function|const) (?<function>[A-Za-z0-9_$]+)",
    )?;
    let deprecation = |export: Captures| {
        let words: Vec<&str> = export["doc"].split_whitespace().filter(|word| *word != "*").collect();
        let doc = words.join(" ");
        let (_, marked) = doc.split_once("@deprecated")?;
        let replacement = marked.split(" @").next()?.trim().replace('`', "");
        Some(Deprecation { function: export["function"].to_owned(), replacement })
    };
    Ok(documented_export.captures_iter(declarations).filter_map(deprecation).collect())
}

/// Returns where the scripts in `dir` use a deprecated function, by file and line. `modules` pairs the name of each
/// module with its declarations.
///
/// It reads the text of a script, so it misses a name that the script builds while it runs.
pub(super) fn deprecated_uses(dir: &Path, modules: &[(&str, &str)]) -> anyhow::Result<Vec<DeprecatedUse>> {
    let mut searches = Vec::new();
    for (module, declarations) in modules {
        let deprecated = deprecations(declarations)?;
        if !deprecated.is_empty() {
            searches.push((ImportSearch::new(module)?, deprecated));
        }
    }
    if searches.is_empty() {
        return Ok(Vec::new());
    }
    let mut uses = Vec::new();
    for script in scripts(dir)? {
        let source = std::fs::read_to_string(&script).with_context(|| format!("read {}", script.display()))?;
        let file = script.strip_prefix(dir)?;
        let first = uses.len();
        for (search, deprecated) in &searches {
            for Deprecation { function, replacement } in deprecated {
                uses.extend(search.lines_using(&source, function)?.into_iter().map(|line| DeprecatedUse {
                    file: file.to_owned(),
                    line,
                    module: search.module.clone(),
                    function: function.clone(),
                    replacement: replacement.clone(),
                }));
            }
        }
        uses[first..].sort_by_key(|found| found.line);
    }
    Ok(uses)
}

/// Returns the `.js` and `.mjs` files below `dir` in order, without hidden ones, symlinks, and `node_modules`.
fn scripts(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(&folder).with_context(|| format!("read {}", folder.display()))? {
            let entry = entry?;
            let (path, kind, name) = (entry.path(), entry.file_type()?, entry.file_name());
            if name.to_string_lossy().starts_with('.') || name == "node_modules" {
                continue;
            }
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file()
                && path.extension().is_some_and(|extension| extension == "js" || extension == "mjs")
            {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Finds the imports of one module in a script.
struct ImportSearch {
    module: String,
    /// `import { a, b as c } from` and `export { a } from`.
    named: Regex,
    /// `import * as x from` and `import()`.
    whole: Regex,
    comment: Regex,
}

impl ImportSearch {
    fn new(module: &str) -> anyhow::Result<Self> {
        let from = format!(r#"["']{}["']"#, regex::escape(module));
        let default = r"(?:[\w$]+\s*,\s*)?";
        Ok(Self {
            module: module.to_owned(),
            named: Regex::new(&format!(r"\b(?:import|export)\s*{default}\{{(?<names>[^}}]*)\}}\s*from\s*{from}"))?,
            whole: Regex::new(&format!(
                r"\bimport\s*(?:{default}\*\s*as\s+[\w$]+\s*from\s*{from}|\(\s*{from}\s*[,)])"
            ))?,
            comment: Regex::new(r"//[^\n]*|/\*(?s:.*?)\*/")?,
        })
    }

    /// Returns the lines, counted from 1, that take `function` from the module.
    fn lines_using(&self, source: &str, function: &str) -> anyhow::Result<BTreeSet<usize>> {
        let name = regex::escape(function);
        let imported = Regex::new(&format!(r"(?:^|,)\s*(?<name>{name})\b"))?;
        let mut starts: Vec<usize> = Vec::new();
        for names in self.named.captures_iter(source).filter_map(|import| import.name("names")) {
            let list = self.blank_comments(names.as_str());
            let used = imported.captures_iter(&list).filter_map(|item| item.name("name"));
            starts.extend(used.map(|used| names.start() + used.start()));
        }
        if self.whole.is_match(source) {
            starts.extend(Regex::new(&format!(r"\b{name}\b"))?.find_iter(source).map(|used| used.start()));
        }
        Ok(starts.into_iter().map(|start| line_at(source, start)).collect())
    }

    /// Replaces each comment with as many spaces, so that every name keeps its place.
    fn blank_comments(&self, names: &str) -> String {
        let blank = |comment: &Captures| {
            comment[0].bytes().map(|byte| if byte == b'\n' { '\n' } else { ' ' }).collect::<String>()
        };
        self.comment.replace_all(names, blank).into_owned()
    }
}

fn line_at(source: &str, start: usize) -> usize {
    source[..start].matches('\n').count() + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERDR: &str = r#"
/** @deprecated Only an export with a value is read. */
export interface Unrelated { a: string }
/** Reads it.
 *  @deprecated Use `newName`
 *  from "egregore".
 *  @since 1 */
export function oldName(): string;
/** Stays. */
export function newName(): string;
/** @deprecated Use `Fresh`. */
export const Stale: { new: () => unknown };
"#;

    /// A mod folder that goes away with the test.
    struct ModFolder(PathBuf);

    impl ModFolder {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let dir = crate::test_tmp().join(format!("egregore-ui-deprecated-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for (path, text) in files {
                let path = dir.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            Self(dir)
        }
    }

    impl Drop for ModFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Returns the lines of `source` that use `oldName` of `herdr`.
    fn lines(source: &str) -> Vec<usize> {
        ImportSearch::new("herdr").unwrap().lines_using(source, "oldName").unwrap().into_iter().collect()
    }

    #[test]
    fn a_deprecated_export_is_read_with_its_replacement() {
        let found = deprecations(HERDR).unwrap();

        let expected = [("oldName", r#"Use newName from "egregore"."#), ("Stale", "Use Fresh.")];
        let expected = expected
            .map(|(function, replacement)| Deprecation { function: function.into(), replacement: replacement.into() });
        assert_eq!(found, expected);
    }

    #[test]
    fn every_deprecation_in_the_shipped_declarations_is_on_an_export_and_names_a_replacement() {
        for declarations in [crate::mods::DECLARATIONS, crate::mods::EGREGORE_DECLARATIONS] {
            let found = deprecations(declarations).unwrap();

            assert_eq!(found.len(), declarations.matches("@deprecated").count());
            assert!(found.iter().all(|found| found.replacement.starts_with("Use ")), "{found:?}");
            assert!(found.iter().all(|found| found.replacement.ends_with('.')), "{found:?}");
        }
    }

    #[test]
    fn a_use_is_found_through_every_kind_of_import() {
        let cases = [
            (r#"import { oldName } from "herdr";"#, vec![1]),
            ("import{a,oldName as b}from'herdr'", vec![1]),
            ("import {\n  a, // one, two\n  /* three, */ oldName,\n} from \"herdr\";\noldName();", vec![3]),
            (r#"export { oldName } from "herdr";"#, vec![1]),
            ("import * as herdr from \"herdr\";\nherdr.other();\nherdr.oldName();", vec![3]),
            ("const { other } = await import(\"herdr\");\nconst { oldName } = await import('herdr');", vec![2]),
        ];

        for (source, expected) in cases {
            assert_eq!(lines(source), expected, "{source}");
        }
    }

    #[test]
    fn a_name_that_is_not_the_deprecated_function_is_not_a_use() {
        for source in [
            r#"import { oldName } from "egregore";"#,
            r#"import { newName as oldName } from "herdr";"#,
            r#"import { oldNames, myoldName } from "herdr";"#,
            "import { a } from \"herdr\";\nfunction oldName() {}",
            "import * as herdr from \"herdr\";\nherdr.oldNames();",
        ] {
            assert_eq!(lines(source), [0; 0], "{source}");
        }
    }

    #[test]
    fn a_mods_uses_are_listed_by_file_and_line_without_its_dependencies() {
        // Setup
        let import = r#"import { oldName } from "herdr";"#;
        let folder = ModFolder::new(
            "uses",
            &[
                ("main.js", "import { Stale } from \"herdr\";\n\nimport { oldName } from \"herdr\";"),
                ("lib/helper.mjs", import),
                ("node_modules/dependency/index.js", import),
                (".cache/main.js", import),
                ("notes.md", import),
            ],
        );

        // Execute
        let uses = deprecated_uses(&folder.0, &[("herdr", HERDR), ("egregore", "export function daemon(): 1;")]);

        // Assert
        let printed: Vec<String> = uses.unwrap().iter().map(|found| found.to_string().replace('\\', "/")).collect();
        let next = MOD_API_VERSION + 1;
        assert_eq!(
            printed,
            [
                format!(
                    r#"lib/helper.mjs:1: oldName of "herdr" is deprecated. Use newName from "egregore". It works until version {next} of the mod API."#
                ),
                format!(
                    r#"main.js:1: Stale of "herdr" is deprecated. Use Fresh. It works until version {next} of the mod API."#
                ),
                format!(
                    r#"main.js:3: oldName of "herdr" is deprecated. Use newName from "egregore". It works until version {next} of the mod API."#
                ),
            ]
        );
    }

    #[test]
    fn a_script_that_cannot_be_read_is_an_error() {
        let folder = ModFolder::new("unreadable", &[]);
        std::fs::create_dir_all(&folder.0).unwrap();
        std::fs::write(folder.0.join("main.js"), [0xff, 0xfe]).unwrap();

        let error = deprecated_uses(&folder.0, &[("herdr", HERDR)]).unwrap_err();

        assert!(format!("{error:#}").contains("main.js"), "{error:#}");
    }
}
