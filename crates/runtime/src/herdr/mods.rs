//! The Egregore mods for the Herdr app and the font they draw in, built into the binary, and their install into
//! Herdr's mods folder and the user's fonts folder.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_domain::error::{Error, Result};

/// Folder name of the decision pane mod under `<herdr app home>/mods/`, which panes name to show it.
pub const MOD_NAME: &str = "egregore";

/// Folder name of the mod that shows a project's dependency graph.
pub const GRAPH_MOD_NAME: &str = "egregore-graph";

/// Every file of each mod under `herdr/mods/`, by mod and file name.
const MODS: &[(&str, &[(&str, &str)])] = &[
    (
        MOD_NAME,
        &[
            ("mod.json", include_str!("../../../../herdr/mods/egregore/mod.json")),
            ("main.js", include_str!("../../../../herdr/mods/egregore/main.js")),
            ("cards.js", include_str!("../../../../herdr/mods/egregore/cards.js")),
            ("ledger.js", include_str!("../../../../herdr/mods/egregore/ledger.js")),
            ("look.js", include_str!("../../../../herdr/mods/egregore/look.js")),
        ],
    ),
    (
        GRAPH_MOD_NAME,
        &[
            ("mod.json", include_str!("../../../../herdr/mods/egregore-graph/mod.json")),
            ("main.js", include_str!("../../../../herdr/mods/egregore-graph/main.js")),
        ],
    ),
];

/// Jost, the geometric sans the graph mod draws in, with its licence. It is built in because a Herdr mod can use only
/// fonts installed on the system, and the Jost packages some systems carry name the family `Jost*`.
const FONTS: &[(&str, &[u8])] = &[
    ("Jost-Regular.ttf", include_bytes!("../../../../assets/fonts/Jost-Regular.ttf")),
    ("Jost-Medium.ttf", include_bytes!("../../../../assets/fonts/Jost-Medium.ttf")),
    ("Jost-Bold.ttf", include_bytes!("../../../../assets/fonts/Jost-Bold.ttf")),
    ("OFL.txt", include_bytes!("../../../../assets/fonts/OFL.txt")),
];

/// Whether installing the fonts added any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontInstall {
    Added,
    /// Every font was already in place.
    Present,
}

/// Returns the Herdr app's home folder: `HERDR_APP_HOME`, else `~/.config/herdr-app`.
///
/// # Errors
///
/// Returns [`Error::Config`] when neither `HERDR_APP_HOME` nor `HOME` is set.
pub fn app_home() -> Result<PathBuf> {
    if let Some(home) = env::var_os("HERDR_APP_HOME").filter(|home| !home.is_empty()) {
        return Ok(PathBuf::from(home));
    }
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".config").join("herdr-app"))
        .ok_or_else(|| {
            Error::Config("neither HERDR_APP_HOME nor HOME is set, so Herdr's mods folder is unknown".to_owned())
        })
}

/// Writes each mod into `<app_home>/mods/<name>/`, leaving alone each file whose content already matches, since Herdr
/// reloads every shown copy of a mod whenever one of its files is saved.
///
/// # Errors
///
/// Returns [`Error::Io`] when a folder cannot be created or a file cannot be written.
pub fn install_mods(app_home: &Path) -> Result<()> {
    for (mod_name, files) in MODS {
        let dir = app_home.join("mods").join(mod_name);
        fs::create_dir_all(&dir)?;
        for (name, content) in *files {
            write_if_changed(&dir.join(name), content.as_bytes())?;
        }
    }
    Ok(())
}

/// Returns the folder egregore keeps its fonts in, where fontconfig finds a user's fonts:
/// `$XDG_DATA_HOME/fonts/egregore`, else `~/.local/share/fonts/egregore`.
///
/// # Errors
///
/// Returns [`Error::Config`] when neither `XDG_DATA_HOME` nor `HOME` is set.
pub fn font_dir() -> Result<PathBuf> {
    let data = match env::var_os("XDG_DATA_HOME").filter(|data| !data.is_empty()) {
        Some(data) => PathBuf::from(data),
        None => env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| PathBuf::from(home).join(".local").join("share"))
            .ok_or_else(|| {
                Error::Config("neither XDG_DATA_HOME nor HOME is set, so the fonts folder is unknown".to_owned())
            })?,
    };
    Ok(data.join("fonts").join("egregore"))
}

/// Writes the built-in fonts into `dir`. Herdr reads fonts when it starts, so a window open before they were added
/// draws the graph in its own font until it restarts.
///
/// # Errors
///
/// Returns [`Error::Io`] when the folder cannot be created or a font cannot be written.
pub fn install_fonts(dir: &Path) -> Result<FontInstall> {
    fs::create_dir_all(dir)?;
    let mut install = FontInstall::Present;
    for (name, content) in FONTS {
        if write_if_changed(&dir.join(name), content)? {
            install = FontInstall::Added;
        }
    }
    Ok(install)
}

/// Writes `content` to `path` unless the file already holds it, and returns whether it wrote.
fn write_if_changed(path: &Path, content: &[u8]) -> Result<bool> {
    if fs::read(path).ok().as_deref() == Some(content) {
        return Ok(false);
    }
    fs::write(path, content)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{FONTS, FontInstall, MODS, install_fonts, install_mods};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_home() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "egregore-herdr-mod-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("temp home");
        dir
    }

    fn source_dir(mod_name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../herdr/mods").join(mod_name)
    }

    /// Editor typings `herdr-app check` writes beside a mod it checks, which Herdr never loads.
    const CHECK_OUTPUT: [&str; 3] = [".gitignore", "gpui-kit.d.ts", "jsconfig.json"];

    #[test]
    fn every_mod_folder_and_every_file_in_it_is_built_in() {
        let folders: BTreeSet<String> = fs::read_dir(source_dir(""))
            .expect("mods folder")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        let built_in_mods: BTreeSet<String> = MODS.iter().map(|(name, _)| (*name).to_owned()).collect();
        assert_eq!(built_in_mods, folders, "list each folder of herdr/mods in MODS");

        for (mod_name, files) in MODS {
            let on_disk: BTreeSet<String> = fs::read_dir(source_dir(mod_name))
                .expect("mod folder")
                .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
                .filter(|name| !CHECK_OUTPUT.contains(&name.as_str()))
                .collect();

            let built_in: BTreeSet<String> = files.iter().map(|(name, _)| (*name).to_owned()).collect();

            assert_eq!(built_in, on_disk, "list each file of herdr/mods/{mod_name} in MODS");
        }
    }

    #[test]
    fn install_writes_each_file_of_each_mod_byte_for_byte() {
        let home = temp_home();

        install_mods(&home).expect("install");

        for (mod_name, files) in MODS {
            for (name, _) in *files {
                let installed = fs::read(home.join("mods").join(mod_name).join(name)).expect("installed file");
                let source = fs::read(source_dir(mod_name).join(name)).expect("source file");
                assert_eq!(installed, source, "{mod_name}/{name}");
            }
        }
    }

    #[test]
    fn reinstalling_unchanged_files_leaves_them_untouched() {
        let home = temp_home();
        install_mods(&home).expect("first install");
        let main = home.join("mods/egregore/main.js");
        let stale = home.join("mods/egregore/look.js");
        fs::write(&stale, "stale").expect("make one file stale");
        let before = fs::metadata(&main).and_then(|meta| meta.modified()).expect("mtime");
        std::thread::sleep(std::time::Duration::from_millis(20));

        install_mods(&home).expect("second install");

        let after = fs::metadata(&main).and_then(|meta| meta.modified()).expect("mtime");
        assert_eq!(before, after, "an unchanged file is not rewritten");
        assert_ne!(fs::read_to_string(&stale).expect("look.js"), "stale", "a changed file is rewritten");
    }

    #[test]
    fn installing_the_fonts_writes_each_once_and_then_finds_them_in_place() {
        let dir = temp_home().join("fonts");

        let first = install_fonts(&dir).expect("first install");
        let second = install_fonts(&dir).expect("second install");

        assert_eq!((first, second), (FontInstall::Added, FontInstall::Present));
        for (name, content) in FONTS {
            assert_eq!(fs::read(dir.join(name)).expect("installed font"), *content, "{name}");
        }
    }
}
