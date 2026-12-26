//! Opening the app again, once this process has ended.

use std::path::{Path, PathBuf};
use std::process::Stdio;

/// Opens the app again when this process exits. Returns whether something waits to do it.
pub fn relaunch() -> bool {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            tracing::warn!("cannot find this program to reopen it: {e}");
            return false;
        }
    };
    match reopen_after_exit(&exe).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!("cannot reopen the app: {e}");
            false
        }
    }
}

#[cfg(windows)]
fn reopen_after_exit(exe: &Path) -> std::process::Command {
    let exe = exe.to_string_lossy().replace('\'', "''");
    let script =
        format!("Wait-Process -Id {} -ErrorAction SilentlyContinue; Start-Process '{exe}'", std::process::id());
    let mut command = crate::spawn::command("powershell");
    command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    command
}

#[cfg(unix)]
fn reopen_after_exit(exe: &Path) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let (open, target) = match bundle(exe) {
        // LaunchServices gives a bundle its name and icon. Running its executable does not.
        Some(bundle) => ("open", bundle),
        None => ("exec", exe.to_path_buf()),
    };
    let mut command = crate::spawn::command("sh");
    command
        .arg("-c")
        .arg(format!("while kill -0 \"$0\" 2>/dev/null; do sleep 0.1; done; {open} \"$1\""))
        .arg(std::process::id().to_string())
        .arg(target)
        .process_group(0);
    command
}

/// The `.app` that holds `exe`, on macOS.
#[cfg(unix)]
fn bundle(exe: &Path) -> Option<PathBuf> {
    let app = exe.parent()?.parent()?.parent()?;
    (cfg!(target_os = "macos") && app.extension()? == "app").then(|| app.to_path_buf())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn target(exe: &str) -> (String, String) {
        let command = reopen_after_exit(Path::new(exe));
        let args: Vec<_> = command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        let open = args[1].rsplit("; ").next().unwrap().to_owned();
        (open, args[3].clone())
    }

    #[test]
    fn a_program_outside_a_bundle_runs_again_from_its_own_path() {
        // Execute
        let (open, target) = target("/home/me/.cargo/bin/egregore-ui");

        // Assert
        assert_eq!((open.as_str(), target.as_str()), ("exec \"$1\"", "/home/me/.cargo/bin/egregore-ui"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_bundle_is_opened_as_a_bundle() {
        // Execute
        let (open, target) = target("/Applications/egregore.app/Contents/MacOS/egregore");

        // Assert
        assert_eq!((open.as_str(), target.as_str()), ("open \"$1\"", "/Applications/egregore.app"));
    }
}
