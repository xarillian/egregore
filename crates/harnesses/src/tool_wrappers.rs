//! The `gh` and `glab` a servitor terminal finds first on its `PATH`. Each asks egregore for a token, puts it in its
//! own environment, and runs the real tool, so a token lives only as long as one command and a long session never
//! holds an expired one.

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use egregore_domain::error::Result;

use crate::identity::ServitorLaunch;
use crate::shell_quote;

/// Each wrapped tool: its program, the variable it reads its token from, and the credential egregore makes for it.
const TOOLS: [(&str, &str, &str); 2] = [("gh", "GH_TOKEN", "github"), ("glab", "GITLAB_TOKEN", "gitlab")];

/// Writes a wrapper into `servitor.tool_dir` for each tool found on `search_path`, and removes the wrapper of a tool
/// no longer found. A wrapper is rewritten only when it would change, by rename, so a running agent never reads half
/// of one.
pub(crate) fn install(servitor: &ServitorLaunch, search_path: Option<&OsStr>) -> Result<()> {
    fs::create_dir_all(&servitor.tool_dir)?;
    for (program, variable, credential) in TOOLS {
        let wrapper = servitor.tool_dir.join(program);
        match find_program(program, search_path, &servitor.tool_dir) {
            Some(real) => write_if_changed(&wrapper, &script(variable, &servitor.token_command(credential), &real))?,
            None => remove_if_present(&wrapper)?,
        }
    }
    Ok(())
}

fn script(variable: &str, token_command: &str, real: &Path) -> String {
    format!(
        "#!/bin/sh\n# Written by egregore: runs {program} with a token egregore makes for this one command.\n\
         {variable}=\"$({token_command})\" || exit 1\nexport {variable}\nexec {real} \"$@\"\n",
        program = real.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
        real = shell_quote(&real.display().to_string()),
    )
}

/// Returns the first executable `program` on `search_path`, skipping `own_dir` so a wrapper never wraps itself.
fn find_program(program: &str, search_path: Option<&OsStr>, own_dir: &Path) -> Option<PathBuf> {
    std::env::split_paths(search_path?).filter(|dir| dir != own_dir).map(|dir| dir.join(program)).find(|candidate| {
        fs::metadata(candidate).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}

fn write_if_changed(path: &Path, text: &str) -> Result<()> {
    if fs::read_to_string(path).is_ok_and(|current| current == text) {
        return Ok(());
    }
    let staged = path.with_extension(format!("egregore-tmp-{}", std::process::id()));
    fs::write(&staged, text)?;
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
    fs::rename(&staged, path)?;
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != ErrorKind::NotFound => Err(err.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-tool-wrappers-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn executable(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("write");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    /// Runs `command`, retrying while another test thread's fork still holds a just-written script open (ETXTBSY).
    fn run(command: &mut Command) -> std::process::Output {
        for _ in 0..20 {
            match command.output() {
                Err(err) if err.raw_os_error() == Some(26) => std::thread::sleep(std::time::Duration::from_millis(10)),
                outcome => return outcome.expect("runs"),
            }
        }
        command.output().expect("runs")
    }

    fn servitor(dir: &Path) -> ServitorLaunch {
        ServitorLaunch {
            egregore_bin: dir.join("egregore"),
            config_path: None,
            tool_dir: dir.join("wrappers"),
            gh_config_dir: dir.join("gh"),
            preflight: None,
        }
    }

    #[test]
    fn the_gh_wrapper_runs_the_real_gh_with_a_fresh_token_each_call() {
        // Setup
        let dir = scratch("gh");
        let real_bin = dir.join("real-bin");
        executable(&real_bin.join("gh"), "printf '%s %s' \"$GH_TOKEN\" \"$*\"");
        executable(
            &dir.join("egregore"),
            &format!(
                "n=$(cat '{0}/n' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{0}/n'; echo \"ghs_$1_$2_$n\"",
                dir.display()
            ),
        );
        let servitor = servitor(&dir);
        install(&servitor, Some(real_bin.as_os_str())).expect("installs");

        // Execute
        let first = run(Command::new(servitor.tool_dir.join("gh")).args(["pr", "view"]));
        let second = run(Command::new(servitor.tool_dir.join("gh")).arg("api"));

        // Assert
        assert_eq!(String::from_utf8_lossy(&first.stdout), "ghs_token_github_1 pr view");
        assert_eq!(String::from_utf8_lossy(&second.stdout), "ghs_token_github_2 api");
    }

    #[test]
    fn a_wrapper_fails_when_egregore_cannot_make_the_token() {
        // Setup
        let dir = scratch("fails");
        let real_bin = dir.join("real-bin");
        executable(&real_bin.join("glab"), "echo ran");
        executable(&dir.join("egregore"), "echo 'GITLAB_TOKEN is not set' >&2; exit 1");
        let servitor = servitor(&dir);
        install(&servitor, Some(real_bin.as_os_str())).expect("installs");

        // Execute
        let output = run(Command::new(servitor.tool_dir.join("glab")).arg("mr"));

        // Assert
        assert!(!output.status.success());
        assert!(output.stdout.is_empty(), "glab never ran without a token");
        assert!(String::from_utf8_lossy(&output.stderr).contains("GITLAB_TOKEN is not set"));
    }

    #[test]
    fn a_tool_that_is_not_installed_gets_no_wrapper_and_loses_a_stale_one() {
        // Setup
        let dir = scratch("absent");
        let servitor = servitor(&dir);
        executable(&servitor.tool_dir.join("glab"), "echo stale");
        let empty_path = dir.join("empty-bin");
        fs::create_dir_all(&empty_path).expect("dir");

        // Execute
        install(&servitor, Some(empty_path.as_os_str())).expect("installs");

        // Assert
        assert!(!servitor.tool_dir.join("gh").exists());
        assert!(!servitor.tool_dir.join("glab").exists());
    }

    #[test]
    fn the_wrapper_never_finds_itself_on_the_path() {
        // Setup
        let dir = scratch("self");
        let servitor = servitor(&dir);
        executable(&servitor.tool_dir.join("gh"), "echo wrapper");
        let real = dir.join("real-bin/gh");
        executable(&real, "echo real");
        let path = std::env::join_paths([servitor.tool_dir.clone(), dir.join("real-bin")]).expect("path");

        // Execute
        let found = find_program("gh", Some(&path), &servitor.tool_dir);

        // Assert
        assert_eq!(found, Some(real));
    }
}
