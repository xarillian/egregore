//! Opening the app again, once this process has ended.

use std::path::Path;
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
    let mut command = crate::spawn::command("sh");
    command
        .arg("-c")
        .arg("while kill -0 \"$0\" 2>/dev/null; do sleep 0.1; done; exec \"$1\"")
        .arg(std::process::id().to_string())
        .arg(exe)
        .process_group(0);
    command
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_app_opens_again_only_after_this_process_ends() {
        // Execute
        let command = reopen_after_exit(Path::new("/home/me/.cargo/bin/egregore-ui"));

        // Assert
        let args: Vec<_> = command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert!(args[1].starts_with("while kill -0 \"$0\"") && args[1].ends_with("; exec \"$1\""), "{args:?}");
        assert_eq!(args[2..], [std::process::id().to_string(), "/home/me/.cargo/bin/egregore-ui".to_owned()]);
    }
}
