//! The launcher entry and icon that Linux desktops name this window by.

use std::io;
use std::path::{Path, PathBuf};

const ICON: &[u8] = include_bytes!("../assets/icons/egregore.svg");

/// Installs both for this user. A window with a home of its own (tests, experiments) leaves them alone.
pub fn install() {
    if std::env::var_os("EGREGORE_UI_HOME").is_some() {
        return;
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| crate::mods::home().join(".local/share"), PathBuf::from);
    if let Err(e) = std::env::current_exe().and_then(|exe| install_in(&data, &exe)) {
        tracing::warn!("cannot install the desktop entry: {e}");
    }
}

fn install_in(data: &Path, exe: &Path) -> io::Result<()> {
    write_if_changed(&data.join("icons/hicolor/scalable/apps/egregore-ui.svg"), ICON)?;
    write_if_changed(&data.join("applications/egregore-ui.desktop"), entry(exe).as_bytes())
}

/// The file name and `StartupWMClass` match the window's app ID, which is how a desktop finds the entry.
fn entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=egregore\n\
         Comment=Terminals and coding agents that keep running\n\
         Exec=\"{}\"\n\
         Icon=egregore-ui\n\
         Terminal=false\n\
         Categories=Development;\n\
         StartupWMClass=egregore-ui\n",
        exe.display()
    )
}

fn write_if_changed(path: &Path, content: &[u8]) -> io::Result<()> {
    if std::fs::read(path).is_ok_and(|current| current == content) {
        return Ok(());
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(path, content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launcher_starts_the_program_that_installed_it() {
        // Setup
        let data = crate::test_tmp().join(format!("egregore-desktop-entry-{}", std::process::id()));
        let entry = data.join("applications/egregore-ui.desktop");

        // Execute
        install_in(&data, Path::new("/old/egregore-ui")).unwrap();
        install_in(&data, Path::new("/new path/egregore-ui")).unwrap();

        // Assert
        let text = std::fs::read_to_string(&entry).unwrap();
        assert!(text.contains("\nExec=\"/new path/egregore-ui\"\n"), "{text}");
        assert_eq!(std::fs::read(data.join("icons/hicolor/scalable/apps/egregore-ui.svg")).unwrap(), ICON);
        std::fs::remove_dir_all(data).unwrap();
    }
}
