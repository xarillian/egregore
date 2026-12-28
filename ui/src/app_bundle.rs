//! The `egregore.app` that gives the window its name, icon, and bundle ID on macOS. `cargo install` places a bare
//! program, so the program keeps a copy of itself in a bundle and runs from there.

use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

const INFO: &str = include_str!("../assets/Info.plist");
const ICON: &[u8] = include_bytes!("../assets/icons/egregore.icns");

/// Continues this launch in an up-to-date `~/Applications/egregore.app`. Returns when this process already is one, or
/// when it cannot become one. A window with a home of its own (tests, experiments) stays where it is.
pub fn enter() {
    if std::env::var_os("EGREGORE_UI_HOME").is_some() {
        return;
    }
    let bundle = Bundle(crate::mods::home().join("Applications/egregore.app"));
    match std::env::current_exe().and_then(|exe| bundle.update_from(&exe)) {
        Ok(Update::Current) => {}
        // Only returns on failure.
        Ok(Update::Installed) => {
            let error = Command::new(bundle.program()).exec();
            eprintln!("egregore-ui: cannot open {}: {error}", bundle.0.display());
        }
        Err(error) => eprintln!("egregore-ui: cannot install {}: {error}", bundle.0.display()),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Update {
    /// `exe` is the bundle's own program, and matches the one it was copied from.
    Current,
    /// The bundle's program is ready to run in place of `exe`.
    Installed,
}

struct Bundle(PathBuf);

impl Bundle {
    fn program(&self) -> PathBuf {
        self.0.join("Contents/MacOS/egregore")
    }

    /// Holds the path of the program that the bundle's own was copied from, so a launch from the Dock finds a newer one.
    fn source(&self) -> PathBuf {
        self.0.join("Contents/Resources/source")
    }

    fn update_from(&self, exe: &Path) -> io::Result<Update> {
        let inside = exe == self.program();
        let source = if inside { PathBuf::from(std::fs::read_to_string(self.source())?) } else { exe.to_path_buf() };
        if inside && !source.exists() {
            return Ok(Update::Current);
        }
        if same_file(&source, &self.program())? {
            return Ok(if inside { Update::Current } else { Update::Installed });
        }
        self.install(&source)?;
        Ok(Update::Installed)
    }

    fn install(&self, source: &Path) -> io::Result<()> {
        let program = self.program();
        std::fs::create_dir_all(self.0.join("Contents/MacOS"))?;
        std::fs::create_dir_all(self.0.join("Contents/Resources"))?;
        std::fs::write(self.0.join("Contents/Info.plist"), INFO.replace("$VERSION", env!("CARGO_PKG_VERSION")))?;
        std::fs::write(self.0.join("Contents/Resources/egregore.icns"), ICON)?;
        std::fs::write(self.source(), source.to_string_lossy().as_bytes())?;
        // A rename leaves a window that still runs the old program alone.
        let staged = program.with_extension("new");
        std::fs::copy(source, &staged)?;
        std::fs::File::open(&staged)?.set_modified(std::fs::metadata(source)?.modified()?)?;
        std::fs::rename(&staged, &program)
    }
}

/// Compares size and modification time, which `install` copies along.
fn same_file(a: &Path, b: &Path) -> io::Result<bool> {
    let Ok(b) = std::fs::metadata(b) else { return Ok(false) };
    let a = std::fs::metadata(a)?;
    Ok(a.len() == b.len() && a.modified()? == b.modified()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Self {
            let root = crate::test_tmp().join(format!("egregore-bundle-{test}-{}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn program(&self, content: &str) -> PathBuf {
            let path = self.0.join("egregore-ui");
            std::fs::write(&path, content).unwrap();
            path
        }

        fn bundle(&self) -> Bundle {
            Bundle(self.0.join("egregore.app"))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn a_launch_from_a_shell_runs_from_a_bundle_named_egregore() {
        // Setup
        let scratch = Scratch::new("shell");
        let (exe, bundle) = (scratch.program("first"), scratch.bundle());

        // Execute
        let update = bundle.update_from(&exe).unwrap();

        // Assert
        let info = std::fs::read_to_string(bundle.0.join("Contents/Info.plist")).unwrap();
        assert_eq!(update, Update::Installed);
        assert_eq!(std::fs::read_to_string(bundle.program()).unwrap(), "first");
        assert!(info.contains("<key>CFBundleName</key><string>egregore</string>"), "{info}");
        assert!(info.contains(env!("CARGO_PKG_VERSION")) && !info.contains("$VERSION"), "{info}");
    }

    #[test]
    fn a_launch_from_the_dock_picks_up_a_newly_installed_program_once() {
        // Setup
        let scratch = Scratch::new("dock");
        let bundle = scratch.bundle();
        bundle.update_from(&scratch.program("first")).unwrap();
        scratch.program("the second");

        // Execute
        let first = bundle.update_from(&bundle.program()).unwrap();
        let second = bundle.update_from(&bundle.program()).unwrap();

        // Assert
        assert_eq!((first, second), (Update::Installed, Update::Current));
        assert_eq!(std::fs::read_to_string(bundle.program()).unwrap(), "the second");
    }

    #[test]
    fn the_bundle_still_opens_after_the_program_it_came_from_is_gone() {
        // Setup
        let scratch = Scratch::new("gone");
        let (exe, bundle) = (scratch.program("first"), scratch.bundle());
        bundle.update_from(&exe).unwrap();
        std::fs::remove_file(&exe).unwrap();

        // Execute
        let update = bundle.update_from(&bundle.program()).unwrap();

        // Assert
        assert_eq!(update, Update::Current);
    }
}
