//! `egregore` refuses to start or attach an archon whose files do not say what it may do.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use egregore_contracts::window::WINDOW_ENV;
use egregore_test_support::temp_socket_dir;

use crate::isolated;
use crate::support::window::open_window;
use crate::support::write_stand_in;

const FAKE_HC: &str = r#"case "$1 $5" in
  "ls egregore.archon=acme__app__open") echo '{"terminals":[{"address":"t7","cwd":"/","state":"live"}]}' ;;
  "ls "*) echo '{"terminals":[]}' ;;
  "get "*) echo '{"address":"t7","status":{"state":"done"}}' ;;
  *) echo "hc $*" ;;
esac"#;

/// A home with a machine config that lists the project `acme/app`.
struct ArchonHome(PathBuf);

impl ArchonHome {
    fn new() -> io::Result<Self> {
        let home = Self(temp_socket_dir("archon-files"));
        fs::create_dir_all(home.0.join(".run"))?;
        let app = home.0.join("app");
        home.write("app/.agents/egregore.toml", "default_branch = \"main\"\n")?;
        let config = format!("[archons.herald]\n[projects.\"acme/app\"]\npath = \"{}\"\n", app.display());
        home.write(".config/egregore/config.toml", &config)?;
        Ok(home)
    }

    fn write(&self, name: &str, text: &str) -> io::Result<()> {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap_or(Path::new("/")))?;
        fs::write(path, text)
    }

    /// Runs `egregore` outside Herdr, with an `hc` that knows one terminal, that of the archon `acme__app__open`.
    fn egregore(&self, args: &[&str]) -> io::Result<Output> {
        self.command(args)?.env_remove("HC_TERMINAL_ID").output()
    }

    fn command(&self, args: &[&str]) -> io::Result<Command> {
        let bin = self.0.join("bin");
        write_stand_in(&bin.join("hc"), FAKE_HC)?;
        let mut command = isolated::egregore(&self.0);
        command.args(args).env("PATH", format!("{}:/usr/bin:/bin", bin.display())).current_dir(&self.0);
        command.env(WINDOW_ENV, open_window(&self.0)?);
        Ok(command)
    }
}

impl Drop for ArchonHome {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

#[test]
fn a_daemon_does_not_start_with_a_duplicate_archon_or_an_unapproved_grant_and_names_the_files() -> io::Result<()> {
    let refused = [
        (".config/egregore/archons/herald.toml", "effort = \"low\"\n", ".config/egregore/config.toml"),
        ("app/.agents/archons/docs.toml", "swarm_grants = [\"observe\"]\n", "swarm_grants"),
    ];
    for (file, text, also_named) in refused {
        // Setup
        let home = ArchonHome::new()?;
        home.write(file, text)?;

        // Execute
        let started = home.egregore(&["daemon", "serve", "--once"])?;

        // Assert
        let said = String::from_utf8_lossy(&started.stderr);
        assert!(!started.status.success(), "{said}");
        assert!(said.contains(file) && said.contains(also_named), "{said}");
    }
    Ok(())
}

#[test]
fn attach_refuses_an_archon_that_no_config_defines_and_still_reaches_for_the_aeon() -> io::Result<()> {
    // Setup
    let home = ArchonHome::new()?;
    home.write("app/.agents/archons/docs.toml", "effort = \"low\"\n")?;

    // Execute
    let [undefined, of_project, aeon] = ["scribe", "acme__app__docs", "aeon"]
        .map(|archon| home.egregore(&["archon", "attach", archon]).map(|output| output.stderr));

    // Assert
    let said = |stderr: Vec<u8>| String::from_utf8_lossy(&stderr).into_owned();
    let refusal = said(undefined?);
    assert!(refusal.contains("no config defines an archon `scribe`"), "{refusal}");
    for stderr in [said(of_project?), said(aeon?)] {
        assert!(stderr.trim().ends_with("has no terminal, and no daemon started one."), "{stderr}");
    }
    Ok(())
}

#[test]
fn attach_shows_the_terminal_that_an_archon_has_open_without_a_daemon() -> io::Result<()> {
    // Setup
    let home = ArchonHome::new()?;
    home.write("app/.agents/archons/open.toml", "effort = \"low\"\n")?;

    // Execute
    let attached = home.egregore(&["archon", "attach", "acme__app__open"])?;

    // Assert
    assert!(attached.status.success(), "{}", String::from_utf8_lossy(&attached.stderr));
    assert_eq!(String::from_utf8_lossy(&attached.stdout), "hc attach t7\n");
    Ok(())
}

#[test]
fn attach_inside_herdr_focuses_the_terminal_once_the_window_lists_it() -> io::Result<()> {
    // Setup
    let home = ArchonHome::new()?;
    home.write("app/.agents/archons/open.toml", "effort = \"low\"\n")?;
    let window = r#"cd "$(dirname "$0")"
[ -e asked ] || { touch asked; echo '{"error":"no such pane"}'; exit 1; }
echo "$*" > focused"#;
    write_stand_in(&home.0.join("bin/egregore-ui"), window)?;

    // Execute
    let attached = home.command(&["archon", "attach", "acme__app__open"])?.env("HC_TERMINAL_ID", "t1").output()?;

    // Assert
    assert!(attached.status.success(), "{}", String::from_utf8_lossy(&attached.stderr));
    assert_eq!(fs::read_to_string(home.0.join("bin/focused"))?, "do pane.focus {\"terminal\":\"t7\"}\n");
    Ok(())
}

#[test]
fn a_broken_file_of_one_archon_does_not_stop_an_attach_to_another() -> io::Result<()> {
    // Setup
    let home = ArchonHome::new()?;
    home.write("app/.agents/archons/docs.toml", "effort = \"low\"\n")?;
    home.write("app/.agents/archons/broken.toml", "moddel = \"opus\"\n")?;

    // Execute
    let attached = ["acme__app__docs", "acme__app__broken"].map(|archon| home.egregore(&["archon", "attach", archon]));

    // Assert
    let [docs, broken] =
        attached.map(|output| output.map(|output| String::from_utf8_lossy(&output.stderr).into_owned()));
    let (docs, broken) = (docs?, broken?);
    assert!(docs.contains("broken.toml") && docs.trim().ends_with("no daemon started one."), "{docs}");
    assert!(broken.contains("broken.toml") && broken.contains("no config defines an archon"), "{broken}");
    Ok(())
}

#[test]
fn an_archon_whose_socket_path_is_too_long_for_the_machine_is_refused() -> io::Result<()> {
    // Setup
    let home = ArchonHome::new()?;
    home.write("app/.agents/archons/docs.toml", "effort = \"low\"\n")?;
    let runtime_dir = home.0.join("r".repeat(80));

    // Execute
    let shown = isolated::egregore(&home.0)
        .args(["config", "show", "project"])
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .current_dir(&home.0)
        .output()?;

    // Assert
    let said = String::from_utf8_lossy(&shown.stdout);
    assert!(said.contains("docs.toml") && said.contains("longer than 107 bytes"), "{said}");
    Ok(())
}

#[test]
fn diagnose_reports_the_archons_of_the_machine_and_of_its_projects() -> io::Result<()> {
    // Setup
    let home = ArchonHome::new()?;
    home.write("app/.agents/archons/docs.toml", "moddel = \"opus\"\n")?;

    // Execute
    let diagnosed = home.egregore(&["diagnose", "--repo-path", "app"])?;

    // Assert
    let said = String::from_utf8_lossy(&diagnosed.stdout);
    assert!(said.contains("archon:herald") && said.contains("archon:docs"), "{said}");
    Ok(())
}
