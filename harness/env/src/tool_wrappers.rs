//! The `gh` and `glab` a servitor terminal finds first on its `PATH`. Each asks egregore for a token, puts it in its
//! own environment, and runs the real tool, so a token lives only as long as one command and a long session never
//! holds an expired one.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use egregore_contracts::error::Result;

use crate::identity::ServitorLaunch;
use crate::shell_quote;

/// First line and comment prefix written into every servitor tool wrapper.
pub const WRAPPER_HEADER: &str = "#!/bin/sh\n# Written by egregore:";

/// Environment variable set while a wrapper invokes `egregore token` so neither side re-enters the wrapper.
pub const WRAPPER_GUARD_ENV: &str = "EGREGORE_TOOL_WRAPPER";

/// Each wrapped tool: its program, the variable it reads its token from, and the credential egregore makes for it.
const TOOLS: [(&str, &str, &str); 2] = [("gh", "GH_TOKEN", "github"), ("glab", "GITLAB_TOKEN", "gitlab")];

/// Writes a wrapper into `servitor.tool_dir` for each tool found on `search_path`, and removes the wrapper of a tool
/// no longer found. A wrapper is rewritten only when it would change, by rename, so a running agent never reads half
/// of one.
pub(crate) fn install(servitor: &ServitorLaunch, search_path: Option<&OsStr>) -> Result<()> {
    fs::create_dir_all(&servitor.tool_dir)?;
    for (program, variable, credential) in TOOLS {
        let wrapper = servitor.tool_dir.join(program);
        match find_program(program, search_path, Some(&servitor.tool_dir)) {
            Some(real) => {
                let body = script(variable, &servitor.token_command(credential), &servitor.tool_dir, &real);
                write_if_changed(&wrapper, &body)?;
            }
            None => remove_if_present(&wrapper)?,
        }
    }
    Ok(())
}

fn script(variable: &str, token_command: &str, tool_dir: &Path, real: &Path) -> String {
    let dir = tool_dir.display().to_string();
    let trimmed = dir.trim_end_matches('/');
    let normalized_dir = if trimmed.is_empty() { dir.as_str() } else { trimmed };
    let quoted_dir = shell_quote(normalized_dir);
    let program = real.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let quoted_real = shell_quote(&real.display().to_string());
    format!(
        "{WRAPPER_HEADER} runs {program} with a token egregore makes for this one command.\n\
         [ -z \"${{{WRAPPER_GUARD_ENV}:-}}\" ] || exit 1\n\
         _egregore_dir={quoted_dir}\n\
         _egregore_path=\"\"\n\
         _egregore_rest=\"${{PATH:-}}:\"\n\
         while [ -n \"$_egregore_rest\" ]; do\n\
           _egregore_entry=${{_egregore_rest%%:*}}\n\
           _egregore_rest=${{_egregore_rest#*:}}\n\
           case \"$_egregore_entry\" in\n\
             \"\"|\"$_egregore_dir\"|\"$_egregore_dir/\") ;;\n\
             *) _egregore_path=\"${{_egregore_path:+${{_egregore_path}}:}}$_egregore_entry\" ;;\n\
           esac\n\
         done\n\
         {variable}=\"$(PATH=\"${{_egregore_path:-/dev/null}}\" {WRAPPER_GUARD_ENV}=1 {token_command})\" || exit 1\n\
         export {variable}\n\
         exec {quoted_real} \"$@\"\n",
    )
}

/// Checks whether `path` is a file starting with [`WRAPPER_HEADER`].
#[must_use]
pub fn is_wrapper(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0_u8; WRAPPER_HEADER.len()];
    file.read_exact(&mut header).is_ok() && header == WRAPPER_HEADER.as_bytes()
}

/// Checks whether `dir` contains any egregore tool wrapper.
#[must_use]
pub fn is_wrapper_dir(dir: &Path) -> bool {
    TOOLS.iter().any(|(program, _, _)| is_wrapper(&dir.join(program)))
}

/// Returns `search_path` with `own_dir` and any directory containing an egregore tool wrapper removed.
#[must_use]
pub fn strip_wrapper_dirs(search_path: Option<&OsStr>, own_dir: Option<&Path>) -> Option<OsString> {
    let paths = std::env::split_paths(search_path?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .filter(|dir| own_dir.is_none_or(|skip| dir != skip))
        .filter(|dir| !is_wrapper_dir(dir));
    std::env::join_paths(paths).ok()
}

/// Returns the first executable `program` on `search_path`, skipping `own_dir` and any egregore wrapper.
#[must_use]
pub fn find_program(program: &str, search_path: Option<&OsStr>, own_dir: Option<&Path>) -> Option<PathBuf> {
    std::env::split_paths(search_path?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .filter(|dir| own_dir.is_none_or(|skip| dir != skip))
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable_file(candidate) && !is_wrapper(candidate))
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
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

    use egregore_test_support::{output_when_free, write_executable};

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-tool-wrappers-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn executable(path: &Path, body: &str) {
        write_executable(path, &format!("#!/bin/sh\n{body}\n")).expect("write");
    }

    fn servitor(dir: &Path) -> ServitorLaunch {
        ServitorLaunch {
            egregore_bin: dir.join("egregore"),
            config_path: None,
            tool_dir: dir.join("wrappers"),
            gh_config_dir: dir.join("gh"),
            unset_env_vars: Vec::new(),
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
        let first = output_when_free(Command::new(servitor.tool_dir.join("gh")).args(["pr", "view"])).expect("runs");
        let second = output_when_free(Command::new(servitor.tool_dir.join("gh")).arg("api")).expect("runs");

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
        let output = output_when_free(Command::new(servitor.tool_dir.join("glab")).arg("mr")).expect("runs");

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
        let found = find_program("gh", Some(&path), Some(&servitor.tool_dir));

        // Assert
        assert_eq!(found, Some(real));
    }

    #[test]
    fn find_program_skips_an_egregore_wrapper_outside_own_dir() {
        // Setup
        let dir = scratch("foreign-wrapper");
        let other_dir = dir.join("other-wrappers");
        write_executable(&other_dir.join("gh"), &format!("{WRAPPER_HEADER} stale\nexit 1\n")).expect("write");
        let real = dir.join("real-bin/gh");
        executable(&real, "echo real");
        let path = std::env::join_paths([other_dir, dir.join("real-bin")]).expect("path");

        // Execute
        let found = find_program("gh", Some(&path), None);

        // Assert
        assert_eq!(found, Some(real));
    }

    #[test]
    fn is_wrapper_recognizes_installed_wrappers_and_rejects_other_executables() {
        // Setup
        let dir = scratch("is-wrapper");
        let real_bin = dir.join("real-bin");
        let real_gh = real_bin.join("gh");
        executable(&real_gh, "echo real");
        let servitor = servitor(&dir);
        install(&servitor, Some(real_bin.as_os_str())).expect("installs");

        // Execute
        let wrapper_detected = is_wrapper(&servitor.tool_dir.join("gh"));
        let real_detected = is_wrapper(&real_gh);
        let missing_detected = is_wrapper(&dir.join("missing"));

        // Assert
        assert!(wrapper_detected);
        assert!(!real_detected);
        assert!(!missing_detected);
    }

    #[test]
    fn strip_wrapper_dirs_removes_own_dir_and_directories_with_wrappers() {
        // Setup
        let dir = scratch("strip");
        let own_dir = dir.join("own");
        let other_wrappers = dir.join("other-wrappers");
        let real_bin = dir.join("real-bin");
        fs::create_dir_all(&own_dir).expect("own");
        fs::create_dir_all(&real_bin).expect("real");
        write_executable(&other_wrappers.join("gh"), &format!("{WRAPPER_HEADER} wrapper\nexit 1\n")).expect("write");
        let path = std::env::join_paths([&own_dir, &other_wrappers, &real_bin]).expect("path");

        // Execute
        let stripped = strip_wrapper_dirs(Some(&path), Some(&own_dir)).expect("joined");

        // Assert
        let remaining: Vec<PathBuf> = std::env::split_paths(&stripped).collect();
        assert_eq!(remaining, vec![real_bin]);
    }

    #[test]
    fn the_gh_wrapper_strips_itself_from_path_when_calling_egregore_token() {
        // Setup
        let dir = scratch("strip-path-call");
        let real_bin = dir.join("real-bin");
        executable(&real_bin.join("gh"), "printf 'real:%s:%s' \"${EGREGORE_TOOL_WRAPPER:-unset}\" \"$*\"");
        executable(
            &dir.join("egregore"),
            &format!(
                "printf '%s|%s' \"$PATH\" \"${{EGREGORE_TOOL_WRAPPER:-unset}}\" > '{0}/seen'\n\
                 gh auth token --hostname github.com >/dev/null 2>&1 || true\n\
                 echo ghs_fresh\n",
                dir.display()
            ),
        );
        let servitor = servitor(&dir);
        install(&servitor, Some(real_bin.as_os_str())).expect("installs");
        let path = std::env::join_paths([&servitor.tool_dir, &real_bin, Path::new("/usr/bin"), Path::new("/bin")])
            .expect("path");

        // Execute
        let output =
            output_when_free(Command::new(servitor.tool_dir.join("gh")).args(["pr", "view"]).env("PATH", path))
                .expect("runs");

        // Assert
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(String::from_utf8_lossy(&output.stdout), "real:unset:pr view");
        let seen = fs::read_to_string(dir.join("seen")).expect("seen");
        let (seen_path, seen_guard) = seen.split_once('|').expect("delimiter");
        assert_eq!(seen_guard, "1");
        assert!(!seen_path.split(':').any(|entry| entry == servitor.tool_dir.to_string_lossy()), "{seen_path}");
    }

    #[test]
    fn the_gh_wrapper_refuses_direct_reentry_from_egregore_token() {
        // Setup
        let dir = scratch("reentry");
        let real_bin = dir.join("real-bin");
        executable(&real_bin.join("gh"), "echo real-ran");
        executable(
            &dir.join("egregore"),
            &format!(
                "n=$(cat '{0}/n' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{0}/n'\n\
                 '{1}/gh' auth token --hostname github.com\n",
                dir.display(),
                servitor(&dir).tool_dir.display()
            ),
        );
        let servitor = servitor(&dir);
        install(&servitor, Some(real_bin.as_os_str())).expect("installs");

        // Execute
        let output = output_when_free(Command::new(servitor.tool_dir.join("gh")).arg("status")).expect("runs");

        // Assert
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(fs::read_to_string(dir.join("n")).expect("count").trim(), "1");
    }
}
