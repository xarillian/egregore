//! egregore's window: how a terminal knows it runs inside one, and which program to call to reach it.

use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The environment variable that names, in the terminals a window starts, the socket of that window.
pub const WINDOW_ENV: &str = "EGREGORE_WINDOW";

const WINDOW_PROGRAM: &str = "egregore-ui";
const HERDR_PROGRAM: &str = "herdr-app";

/// Returns the socket of the window that started this terminal, or `None` outside egregore's window. The window may
/// have closed since.
#[must_use]
pub fn window_socket() -> Option<PathBuf> {
    env::var_os(WINDOW_ENV).filter(|socket| !socket.is_empty()).map(PathBuf::from)
}

/// Returns the installed `egregore-ui`: the one beside this executable, else the first on `PATH`.
#[must_use]
pub fn window_program() -> Option<PathBuf> {
    let own = env::current_exe().ok();
    installed(WINDOW_PROGRAM, own.as_deref().and_then(Path::parent), env::var_os("PATH").as_deref())
}

/// Returns the program that names tabs and focuses terminals: `egregore-ui`, or Herdr's `herdr-app` on a machine
/// without it.
#[must_use]
pub fn desktop_program() -> PathBuf {
    window_program()
        .or_else(|| installed(HERDR_PROGRAM, None, env::var_os("PATH").as_deref()))
        .unwrap_or_else(|| PathBuf::from(WINDOW_PROGRAM))
}

fn installed(program: &str, beside: Option<&Path>, search_path: Option<&OsStr>) -> Option<PathBuf> {
    let beside = beside.map(Path::to_path_buf);
    let searched = search_path.into_iter().flat_map(env::split_paths);
    beside.into_iter().chain(searched).map(|dir| dir.join(program)).find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{WINDOW_PROGRAM, installed};

    #[test]
    fn a_window_beside_the_executable_is_used_before_one_on_the_path() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-window-program-{}", std::process::id()));
        let (beside, searched, empty) = (dir.join("beside"), dir.join("searched"), dir.join("empty"));
        for place in [&beside, &searched, &empty] {
            fs::create_dir_all(place).expect("scratch directory");
        }
        for place in [&beside, &searched] {
            fs::write(place.join(WINDOW_PROGRAM), "").expect("fake window");
        }
        let path = std::env::join_paths([&empty, &searched]).expect("search path");

        // Execute
        let both = installed(WINDOW_PROGRAM, Some(&beside), Some(&path));
        let only_searched = installed(WINDOW_PROGRAM, Some(&empty), Some(&path));
        let neither = installed(WINDOW_PROGRAM, Some(&empty), None);

        // Assert
        assert_eq!(both, Some(beside.join(WINDOW_PROGRAM)));
        assert_eq!(only_searched, Some(searched.join(WINDOW_PROGRAM)));
        assert_eq!(neither, None);
        drop(fs::remove_dir_all(&dir));
    }
}
