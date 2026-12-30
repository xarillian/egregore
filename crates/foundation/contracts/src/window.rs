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

/// Checks whether `program` is `egregore-ui`, whose commands take arguments that `herdr-app` does not know.
#[must_use]
pub fn is_window_program(program: &Path) -> bool {
    program.file_name() == Some(OsStr::new(WINDOW_PROGRAM))
}

fn installed(program: &str, beside: Option<&Path>, search_path: Option<&OsStr>) -> Option<PathBuf> {
    let beside = beside.map(Path::to_path_buf);
    let searched = search_path.into_iter().flat_map(env::split_paths);
    beside.into_iter().chain(searched).map(|dir| dir.join(program)).find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::{env, fs, io};

    use super::{
        HERDR_PROGRAM, WINDOW_ENV, WINDOW_PROGRAM, desktop_program, installed, is_window_program, window_program,
        window_socket,
    };

    const TERMINAL: &str = "window::tests::print_the_window_of_this_terminal";

    /// Runs only as the child that [`terminal`] starts, since a test cannot change its own environment.
    #[test]
    fn print_the_window_of_this_terminal() {
        if env::var_os("EGREGORE_TEST_TERMINAL").is_some() {
            println!("window: {:?}", (window_socket(), window_program(), desktop_program()));
        }
    }

    /// Returns what a terminal with `socket` in `EGREGORE_WINDOW` and `path` as its `PATH` finds.
    fn terminal(socket: &str, path: &Path) -> io::Result<String> {
        let output = Command::new(env::current_exe()?)
            .args([TERMINAL, "--exact", "--nocapture"])
            .env("EGREGORE_TEST_TERMINAL", "1")
            .env(WINDOW_ENV, socket)
            .env("PATH", path)
            .output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        let found = text.lines().find_map(|line| line.split_once("window: "));
        found.map(|(_, found)| found.to_owned()).ok_or_else(|| io::Error::other(text.into_owned()))
    }

    #[test]
    fn a_terminal_finds_its_window_and_falls_back_to_herdrs_program() {
        // Setup
        let dir = env::temp_dir().join(format!("egregore-terminal-{}", std::process::id()));
        let (ours, herdrs, empty) = (dir.join("ours"), dir.join("herdrs"), dir.join("empty"));
        for (place, program) in [(&ours, WINDOW_PROGRAM), (&herdrs, HERDR_PROGRAM), (&empty, "unrelated")] {
            fs::create_dir_all(place).expect("scratch directory");
            fs::write(place.join(program), "").expect("fake program");
        }

        // Execute
        let inside = terminal("/run/window.sock", &ours).expect("terminal in the window");
        let in_herdr = terminal("", &herdrs).expect("terminal in Herdr");
        let neither = terminal("", &empty).expect("terminal without a desktop program");

        // Assert
        let none = None::<PathBuf>;
        let window = ours.join(WINDOW_PROGRAM);
        assert_eq!(inside, format!("{:?}", (Some("/run/window.sock"), Some(&window), &window)));
        assert_eq!(in_herdr, format!("{:?}", (&none, &none, herdrs.join(HERDR_PROGRAM))));
        assert_eq!(neither, format!("{:?}", (&none, &none, WINDOW_PROGRAM)));
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn only_a_program_named_egregore_ui_takes_the_arguments_of_egregores_window() {
        // Setup
        let programs = ["egregore-ui", "/opt/bin/egregore-ui", "/opt/bin/herdr-app", "/opt/egregore-ui/herdr-app"];

        // Execute
        let taken = programs.map(|program| is_window_program(Path::new(program)));

        // Assert
        assert_eq!(taken, [true, true, false, false]);
    }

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
