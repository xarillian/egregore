//! The Egregore mod for the Herdr app, built into the binary, and its install into Herdr's mods folder.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_domain::error::{Error, Result};

/// Folder name of the mod under `<herdr app home>/mods/`, which panes name to show it.
pub(crate) const MOD_NAME: &str = "egregore";

/// Every file of `herdr/mods/egregore/`, by name.
const MOD_FILES: &[(&str, &str)] = &[
    ("mod.json", include_str!("../../../../herdr/mods/egregore/mod.json")),
    ("main.js", include_str!("../../../../herdr/mods/egregore/main.js")),
    ("cards.js", include_str!("../../../../herdr/mods/egregore/cards.js")),
    ("ledger.js", include_str!("../../../../herdr/mods/egregore/ledger.js")),
    ("look.js", include_str!("../../../../herdr/mods/egregore/look.js")),
];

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

/// Writes the mod into `<app_home>/mods/egregore/`, leaving alone each file whose content already matches, since Herdr
/// reloads every shown copy of a mod whenever one of its files is saved.
///
/// # Errors
///
/// Returns [`Error::Io`] when the folder cannot be created or a file cannot be written.
pub fn install_mod(app_home: &Path) -> Result<()> {
    let dir = app_home.join("mods").join(MOD_NAME);
    fs::create_dir_all(&dir)?;
    for (name, content) in MOD_FILES {
        let path = dir.join(name);
        if fs::read(&path).ok().as_deref() != Some(content.as_bytes()) {
            fs::write(&path, content)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{MOD_FILES, install_mod};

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

    fn source_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../herdr/mods/egregore")
    }

    /// Editor typings `herdr-app check` writes beside a mod it checks, which Herdr never loads.
    const CHECK_OUTPUT: [&str; 3] = [".gitignore", "gpui-kit.d.ts", "jsconfig.json"];

    #[test]
    fn every_file_in_the_mod_folder_is_built_in() {
        let on_disk: BTreeSet<String> = fs::read_dir(source_dir())
            .expect("mod folder")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .filter(|name| !CHECK_OUTPUT.contains(&name.as_str()))
            .collect();

        let built_in: BTreeSet<String> = MOD_FILES.iter().map(|(name, _)| (*name).to_owned()).collect();

        assert_eq!(built_in, on_disk, "list each file of herdr/mods/egregore in MOD_FILES");
    }

    #[test]
    fn install_writes_each_file_byte_for_byte() {
        let home = temp_home();

        install_mod(&home).expect("install");

        for (name, _) in MOD_FILES {
            let installed = fs::read(home.join("mods/egregore").join(name)).expect("installed file");
            let source = fs::read(source_dir().join(name)).expect("source file");
            assert_eq!(installed, source, "{name}");
        }
    }

    #[test]
    fn reinstalling_unchanged_files_leaves_them_untouched() {
        let home = temp_home();
        install_mod(&home).expect("first install");
        let main = home.join("mods/egregore/main.js");
        let stale = home.join("mods/egregore/look.js");
        fs::write(&stale, "stale").expect("make one file stale");
        let before = fs::metadata(&main).and_then(|meta| meta.modified()).expect("mtime");
        std::thread::sleep(std::time::Duration::from_millis(20));

        install_mod(&home).expect("second install");

        let after = fs::metadata(&main).and_then(|meta| meta.modified()).expect("mtime");
        assert_eq!(before, after, "an unchanged file is not rewritten");
        assert_ne!(fs::read_to_string(&stale).expect("look.js"), "stale", "a changed file is rewritten");
    }
}
