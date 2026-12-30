//! Gate 1 of the mod API lock: ensures `api/gpui-kit.d.ts`, `api/herdr.d.ts`, and `api/egregore.d.ts`
//! stay in sync with what the current build generates (ignoring comment-only
//! edits, which are not API).
//!
//! Gate 2 (`scripts/api-lock.test.ts`, run in `cargo xtask ui mods`) uses
//! the TypeScript compiler to verify that nothing in `api/released/` breaks
//! without a new version of the mod API.

use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn current_gpui_kit_dts() -> String {
    herdr_shell::type_declarations(&herdr_shell::FrozenComponentRegistry::default()).replace("\r\n", "\n")
}

fn declarations(name: &str) -> String {
    std::fs::read_to_string(repo_root().join("defaults").join(name))
        .unwrap_or_else(|e| panic!("read defaults/{name}: {e}"))
        .replace("\r\n", "\n")
}

/// Returns the locked declaration files and what this build generates for each.
fn current_api() -> [(&'static str, String); 3] {
    [
        ("gpui-kit.d.ts", current_gpui_kit_dts()),
        ("herdr.d.ts", declarations("herdr.d.ts")),
        ("egregore.d.ts", declarations("egregore.d.ts")),
    ]
}

/// Strips `//` and `/* ... */` comments outside string/template literals and
/// trims blank lines so doc-comment-only edits do not require regenerating
/// `api/`, while any real declaration change fails Gate 1.
fn strip_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            out.push(quote as char);
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                let ch = source[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if c == b'\\' && i < bytes.len() {
                    let esc = source[i..].chars().next().unwrap();
                    out.push(esc);
                    i += esc.len_utf8();
                    continue;
                }
                if c == quote {
                    break;
                }
            }
            continue;
        }
        let ch = source[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out.lines().map(str::trim_end).filter(|line| !line.trim().is_empty()).collect::<Vec<_>>().join("\n")
}

fn write_lf(path: &Path, content: &str) {
    std::fs::write(path, content.replace("\r\n", "\n")).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

/// Returns the declaration files in `dir` that differ from what this build generates.
fn stale_in(dir: &Path) -> String {
    let differs = |(name, current): &(&str, String)| {
        let path = dir.join(name);
        let committed = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("missing {} ({e}); run `cargo xtask ui api --bless`", path.display()))
            .replace("\r\n", "\n");
        strip_comments(&committed) != strip_comments(current)
    };
    current_api().iter().filter(|file| differs(file)).map(|(name, _)| *name).collect::<Vec<_>>().join(", ")
}

#[test]
fn api_baseline_matches_generated() {
    let stale = stale_in(&repo_root().join("api"));

    assert!(
        stale.is_empty(),
        "Mod API baseline in api/ is out of date ({stale}).\n\
         Run `cargo xtask ui api` to regenerate api/ so the change appears in the PR diff."
    );
}

/// Gate 2 compares with the floor, so it cannot see the removal of a declaration that the floor lacks.
#[test]
fn released_floor_holds_the_current_declarations() {
    let stale = stale_in(&repo_root().join("api/released"));

    assert!(
        stale.is_empty(),
        "The compatibility floor in api/released/ does not match the declarations ({stale}).\n\
         Merge the base branch, then run `cargo xtask ui api --bless` to record them. It refuses a change that \
         breaks mods without a new version of the mod API."
    );
}

#[test]
fn comment_only_edit_matches_gate_one() {
    let a = "/** old */\nexport function home(): \"/* literal */\";\n";
    let b = "// new banner\n/** rewritten\n * multi-line */\nexport function home(): \"/* literal */\";\n";
    assert_eq!(strip_comments(a), strip_comments(b));
    let c = "export function home(): string | null;\n";
    assert_ne!(strip_comments(a), strip_comments(c));
}

/// Regenerates the declaration files in `api/`. Invoked by `cargo xtask ui api`.
#[test]
#[ignore = "writes api/ baseline files; run via `cargo xtask ui api`"]
fn update_api_baseline() {
    let api_dir = repo_root().join("api");
    std::fs::create_dir_all(&api_dir).expect("create api/");
    for (name, current) in current_api() {
        write_lf(&api_dir.join(name), &current);
        println!("Updated api/{name}");
    }
}

/// Advances the locked compatibility floor in `api/released/`.
#[test]
#[ignore = "writes api/released/ compatibility floor; run via `cargo xtask ui api --bless`"]
fn bless_api_baseline() {
    let api_dir = repo_root().join("api");
    let released_dir = api_dir.join("released");
    std::fs::create_dir_all(&released_dir).expect("create api/released/");
    for (name, current) in current_api() {
        write_lf(&api_dir.join(name), &current);
        write_lf(&released_dir.join(name), &current);
    }
    println!("Blessed api/ and api/released/ baselines");
}

/// The daemon runs on Unix alone, and so does the crate that lists the published tables.
#[cfg(unix)]
mod metrics {
    use super::declarations;
    use egregore_contracts::metrics::{ColumnKind, MAX_ROWS, PUBLISHED_TABLES, QUERY_TIME_LIMIT};

    /// Returns the names that `source` declares at `indent`, each with whether a comment stands right above it and what
    /// follows its colon.
    fn commented_members<'a>(source: &'a str, indent: &str) -> Vec<(&'a str, bool, &'a str)> {
        let mut after_comment = false;
        let mut members = Vec::new();
        for line in source.lines() {
            let at_indent = line.strip_prefix(indent).filter(|rest| rest.starts_with(|c: char| c.is_ascii_lowercase()));
            if let Some((name, declared)) = at_indent.and_then(|rest| rest.split_once(": ")) {
                members.push((name, after_comment, declared));
            }
            after_comment = line.ends_with("*/");
        }
        members
    }

    #[test]
    fn metrics_tables_declares_every_published_table_and_column_with_a_comment() {
        // Setup
        let declarations = declarations("egregore.d.ts");
        let (_, tables) = declarations.split_once("export interface MetricsTables {\n").expect("MetricsTables");
        let (tables, _) = tables.split_once("\n}\n").expect("the end of MetricsTables");
        let published: Vec<(&str, Vec<(&str, bool, &str)>)> = PUBLISHED_TABLES
            .iter()
            .map(|table| {
                let columns = table.columns.iter().map(|column| match column.kind {
                    ColumnKind::Text => (column.name, true, "string"),
                    ColumnKind::Integer | ColumnKind::Real => (column.name, true, "number"),
                });
                (table.name, columns.collect())
            })
            .collect();

        // Execute
        let names = commented_members(tables, "  ");
        let columns = tables.split_inclusive("\n  };").map(|table| commented_members(table, "    "));
        let declared: Vec<(&str, Vec<(&str, bool, &str)>)> = names
            .iter()
            .zip(columns)
            .map(|((name, _, _), columns)| {
                let columns = columns.into_iter().map(|(name, commented, declared)| {
                    (name, commented, declared.trim_end_matches(';').trim_end_matches(" | null"))
                });
                (*name, columns.collect())
            })
            .collect();

        // Assert
        assert_eq!(declared, published);
        assert!(names.iter().all(|(_, commented, _)| *commented), "each table has a comment: {names:?}");
    }

    #[test]
    fn the_documentation_of_query_metrics_names_its_limits() {
        // Setup
        let declarations = declarations("egregore.d.ts");

        // Execute
        let (above, _) = declarations.split_once("export function queryMetrics(").expect("queryMetrics");
        let documentation = above.rsplit_once("/**").expect("its comment").1;

        // Assert
        let seconds = format!("longer than {} seconds", QUERY_TIME_LIMIT.as_secs());
        assert!(documentation.contains(&seconds), "{documentation}");
        assert!(documentation.contains(&format!("{MAX_ROWS} rows")), "{documentation}");
    }
}
