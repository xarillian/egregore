//! Embeds the default mods (defaults/mods/**), the program icons
//! (defaults/icons/*) and the frame's mods (defaults/frame/**) so egregore can
//! install them.
//!
//! Worktrees may share one target dir, and with it this script and its output.
//! So nothing here names this checkout: paths are relative to the package and
//! the generated code includes files through the compiling crate's
//! `CARGO_MANIFEST_DIR`.

use std::path::Path;

/// The files of one mod that another mod uses too, as source, target, and files. A mod can only import from its own
/// folder.
const SHARED_FILES: [(&str, &str, &[&str]); 15] = [
    ("inbox", "item", THREAD_FILES),
    ("inbox", "home", THREAD_FILES),
    ("inbox", "item", DIVIDER),
    ("inbox", "home", DIVIDER),
    ("inbox", "archons", DIVIDER),
    ("inbox", "metrics", DIVIDER),
    ("inbox", "config", DIVIDER),
    ("item", "home", &["acts.js", "drawing.js", "work.js"]),
    ("home", "item", &["menus.js"]),
    ("home", "add-issue", &["keys.js"]),
    ("sheet-pane", "home", &["banner.js"]),
    ("config", "archons", CONFIG_FILES),
    ("config", "item", &["waiting.js"]),
    ("config", "home", &["waiting.js"]),
    ("config", "home", DRAFT_FILES),
];

const DIVIDER: &[&str] = &["divider.js"];

/// The files that draw and answer a thread of the Inbox.
const THREAD_FILES: &[&str] = &["answering.js", "item.js", "items.js", "mentions.js", "picker.js"];

/// The files of the Config page that read, draw, and save its settings. The Archons page draws its icons from the Config
/// page's folder.
const CONFIG_FILES: &[&str] = &[
    "controls.js",
    "drafting.js",
    "fields.js",
    "grid.js",
    "library.js",
    "models.js",
    "page.js",
    "prompts.js",
    "savebar.js",
    "settings.js",
    "shipped.js",
    "values.js",
];

/// The files that draft and save a change of a config file, for the Filter panel of Home.
const DRAFT_FILES: &[&str] = &[
    "controls.js",
    "drafting.js",
    "fields.js",
    "grid.js",
    "library.js",
    "savebar.js",
    "settings.js",
    "shipped.js",
    "values.js",
];

fn walk(dir: &Path, base: &Path, root: &Path, out: &mut Vec<String>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, base, root, out);
        } else {
            let path = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            out.push(include(&rel, &path));
        }
    }
}

/// Embeds the file at `path` of the package as `rel`.
fn include(rel: &str, path: &str) -> String {
    println!("cargo:rerun-if-changed={path}");
    format!("    ({rel:?}, include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/{path}\"))),")
}

fn files(base: &Path, folder: &str) -> Vec<String> {
    println!("cargo:rerun-if-changed={folder}");
    let mut lines = Vec::new();
    let root = base.join(folder);
    walk(&root, base, &root, &mut lines);
    lines
}

/// Embeds each file of [`SHARED_FILES`] in its target mod.
fn shared_files() -> impl Iterator<Item = String> {
    SHARED_FILES.iter().flat_map(|(source, target, files)| {
        files.iter().map(move |file| include(&format!("{target}/{file}"), &format!("defaults/mods/{source}/{file}")))
    })
}

fn embed(lines: &[String], name: &str, file: &str) {
    let code = format!("pub const {name}: &[(&str, &[u8])] = &[\n{}\n];\n", lines.join("\n"));
    std::fs::write(Path::new(&std::env::var("OUT_DIR").unwrap()).join(file), code).unwrap();
}

fn main() {
    egregore_build_commit::embed().expect("cannot name the commit");
    let base = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let mut mods = files(&base, "defaults/mods");
    mods.extend(shared_files());
    embed(&mods, "DEFAULT_MODS", "default_mods.rs");
    embed(&files(&base, "defaults/icons"), "DEFAULT_ICONS", "default_icons.rs");
    embed(&files(&base, "defaults/frame"), "FRAME_MODS", "frame_mods.rs");

    // Windows takes the window, taskbar and Start menu icon from the program file.
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/icons/egregore.ico");
        winresource::WindowsResource::new()
            .set_icon("assets/icons/egregore.ico")
            .compile()
            .expect("cannot embed the icon");
    }
}
