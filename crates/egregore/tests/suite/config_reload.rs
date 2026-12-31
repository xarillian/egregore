//! A running `egregore daemon run` applies edits to its machine config between passes, through everything the daemon
//! built from the config at startup.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use crate::isolated;
use crate::processes::{Daemon, PATIENCE, serving_strata, wait_until};
#[cfg(target_os = "linux")]
use crate::support::user_session_stand_ins;
use egregore_contracts::files::write_if_changed;
use egregore_factory_rules::secrets::Credential;
use egregore_swarm_runtime::secrets::broker;
use egregore_test_support::write_executable;

fn write_gitlab_project(path: &Path, classifier: &str) -> io::Result<()> {
    fs::create_dir_all(path.join(".agents"))?;
    fs::write(
        path.join(".agents/egregore.toml"),
        format!(
            "default_branch = \"main\"\n\n[forge]\nkind = \"gitlab\"\nhost = \"http://127.0.0.1:9\"\n\n\
         [tracker]\nkind = \"gitlab\"\nmaintainer = \"austin\"\n\n[pickup]\nunfiltered = true\n\n[classifier]\nbackend = \"{classifier}\"\n"
        ),
    )
}

#[test]
fn a_running_daemon_applies_an_edited_config_and_refuses_a_broken_one_once() -> io::Result<()> {
    // Setup
    let mut daemon = Daemon::new("reload")?;
    let billing = daemon.home.join("billing");
    write_gitlab_project(&billing, "harness")?;
    daemon.start("")?;

    // Execute
    daemon.write(&format!("[projects.\"acme/billing\"]\npath = \"{}\"\n", billing.display()))?;
    daemon.wait_for_lines("Reloaded the machine config from ", 1)?;
    daemon.wait_for_lines("[billing]", 1)?;
    daemon.write("[projects\n")?;
    daemon.wait_for_lines("Kept the last valid machine config, because ", 1)?;
    daemon.wait_for_listings(daemon.listings() + 3)?;

    // Assert
    assert_eq!(daemon.lines("Reloaded the machine config from "), 1);
    assert_eq!(daemon.lines("Kept the last valid machine config, because "), 1);
    assert!(daemon.terminate()?, "SIGTERM ends the daemon cleanly");
    Ok(())
}

#[test]
fn an_edited_config_that_adds_a_project_warns_about_its_missing_optional_secret() -> io::Result<()> {
    // Setup
    let mut daemon = Daemon::new("reload")?;
    let billing = daemon.home.join("billing");
    write_gitlab_project(&billing, "jev")?;
    daemon.start("")?;

    // Execute
    daemon.write(&format!("[projects.\"acme/billing\"]\npath = \"{}\"\n", billing.display()))?;

    // Assert
    let warning = "acme/billing triages with Jev, but its triage will fail: TYPESAFE_API_KEY is not set";
    daemon.wait_for_lines(warning, 1)
}

#[test]
fn an_edited_manifest_that_turns_on_jev_warns_that_the_daemon_did_not_read_its_key() -> io::Result<()> {
    // Setup
    let mut daemon = Daemon::new("reload")?;
    let secrets = daemon.home.join(".config/egregore/secrets.env");
    write_if_changed(&secrets, "TYPESAFE_API_KEY=bw://typesafe\n", Some(fs::Permissions::from_mode(0o600)))?;
    let billing = daemon.home.join("billing");
    write_gitlab_project(&billing, "harness")?;
    daemon.start(&format!("[projects.\"acme/billing\"]\npath = \"{}\"\n", billing.display()))?;

    // Execute
    write_gitlab_project(&billing, "jev")?;
    daemon.wait_for_lines("Reloaded the manifest of acme/billing", 1)?;

    // Assert
    let warning = "acme/billing triages with Jev, but its triage will fail: TYPESAFE_API_KEY is kept in Bitwarden, and \
                   egregore has not read it. Unlock Bitwarden in Config, under Keys, or restart egregore.";
    assert_eq!(daemon.lines(warning), 1);
    Ok(())
}

#[test]
fn the_credential_socket_answers_for_an_edited_identity() -> io::Result<()> {
    // Setup
    let mut daemon = Daemon::new("reload")?;
    let socket = daemon.home.join(".run/egregore/broker/broker.sock");
    daemon.start("identity = \"operator\"\n")?;
    let as_operator = broker::request(&socket, Credential::Linear);

    // Execute
    daemon.write("identity = \"servitor\"\n")?;
    daemon.wait_for_lines("Reloaded the machine config from ", 1)?;
    let as_servitor = broker::request(&socket, Credential::Linear);

    // Assert
    assert!(matches!(as_operator, Ok(Some(ref key)) if key == "lin_operator"), "{as_operator:?}");
    assert!(as_servitor.is_err_and(|err| err.to_string().contains("LINEAR_CLIENT_ID")));
    Ok(())
}

/// Covers one round in which the daemon matches its agent sockets to the config, which it does every 30 seconds.
const SOCKET_ROUND: Duration = Duration::from_secs(45);

/// Returns whether the daemon lists `archon`, and whether it serves its swarm socket.
fn presence(daemon: &Daemon, archon: &str) -> io::Result<(bool, bool)> {
    let socket = daemon.home.join(".run/egregore/agents").join(archon).join("swarm.sock");
    let status = isolated::egregore(&daemon.home)
        .args(["archon", "status", archon, "--ledger"])
        .arg(daemon.database())
        .output()?;
    Ok((status.status.success(), socket.exists()))
}

#[test]
fn a_running_daemon_serves_and_retires_archons_as_their_files_come_and_go() -> io::Result<()> {
    // Setup
    let mut daemon = Daemon::new("reload")?;
    let billing = daemon.home.join("billing");
    write_gitlab_project(&billing, "harness")?;
    let folders = [daemon.home.join("archons"), billing.join(".agents/archons")];
    for folder in &folders {
        fs::create_dir_all(folder)?;
        fs::write(folder.join("docs.toml"), "effort = \"low\"\n")?;
    }
    daemon.start(&format!("[projects.\"acme/billing\"]\npath = \"{}\"\n", billing.display()))?;
    let all_are = |archons: [&str; 2], expected: (bool, bool)| {
        archons.iter().all(|archon| presence(&daemon, archon).is_ok_and(|found| found == expected))
    };
    let (first, second) = (["docs", "acme__billing__docs"], ["scribe", "acme__billing__scribe"]);

    // Execute
    let started = wait_until(PATIENCE, || all_are(first, (true, true)));
    for folder in &folders {
        fs::rename(folder.join("docs.toml"), folder.join("scribe.toml"))?;
    }
    let swapped = wait_until(SOCKET_ROUND, || all_are(first, (false, false)) && all_are(second, (true, true)));

    // Assert
    assert!(started, "the daemon serves the archons of the files it started with");
    assert!(swapped, "the daemon serves the archons of the new files and retires the others");
    assert!(daemon.terminate()?, "the daemon that swapped them is the one that started");
    Ok(())
}

/// Returns how much `CPUQuota` a `share` of this machine's cores is.
#[cfg(target_os = "linux")]
fn cpu_quota(share: f64) -> io::Result<String> {
    let stat = fs::read_to_string("/proc/stat")?;
    let cores = stat.lines().filter(|line| line.starts_with("cpu") && !line.starts_with("cpu ")).count();
    let cores = u32::try_from(cores).map_err(io::Error::other)?;
    Ok(format!("CPUQuota={:.2}%", share * f64::from(cores) * 100.0))
}

#[cfg(target_os = "linux")]
#[test]
fn a_daemon_puts_its_limits_at_startup_and_after_an_edit_on_the_slice_and_on_the_running_scope_of_an_archon()
-> io::Result<()> {
    // Setup
    let mut daemon = Daemon::new("reload")?;
    let calls = daemon.home.join("systemctl.calls");
    let script = format!(
        "echo \"$*\" >> '{}'\n[ \"$2\" = list-units ] && echo egregore-archon.smith.1.scope loaded active running smith",
        calls.display()
    );
    user_session_stand_ins(&daemon.home.join("bin"), &script)?;
    let limits_set = || -> io::Result<Vec<String>> {
        let calls = fs::read_to_string(&calls)?;
        Ok(calls.lines().filter(|call| call.contains("set-property")).map(str::to_owned).collect())
    };
    daemon.start("[archons.smith]\ncpu_share = 0.5\n")?;
    // The daemon may list terminals before it has set the limits.
    if !wait_until(PATIENCE, || limits_set().is_ok_and(|set| set.len() >= 2)) {
        return Err(io::Error::other("the daemon set no limit at startup"));
    }
    let at_start = limits_set()?;

    // Execute
    daemon.write("memory_share = 0.25\n[archons.smith]\nmemory_share = 0.2\n")?;
    daemon.wait_for_lines("Reloaded the machine config from ", 1)?;
    let after_edit = limits_set()?;

    // Assert
    let slice = "--user set-property --runtime egregore-agents.slice";
    let scope = "--user set-property --runtime egregore-archon.smith.1.scope";
    let swap = "MemorySwapMax=0";
    assert_eq!(
        at_start,
        [
            format!("{slice} MemoryMax=50.00% MemoryHigh=100% {swap} {}", cpu_quota(0.75)?),
            format!("{scope} {} MemoryMax=100% MemoryHigh=100% MemorySwapMax=infinity", cpu_quota(0.5)?),
        ]
    );
    assert_eq!(
        after_edit[2..],
        [
            format!("{slice} MemoryMax=25.00% MemoryHigh=100% {swap} {}", cpu_quota(0.75)?),
            // The archon no longer sets `cpu_share`, so its scope's quota is lifted.
            format!("{scope} MemoryMax=20.00% MemoryHigh=100% {swap} CPUQuota="),
        ]
    );
    assert!(daemon.terminate()?, "the daemon that applied the limits is the one that started");
    Ok(())
}

#[test]
fn a_strata_server_whose_entry_left_the_config_is_stopped_as_the_daemon_stops() -> io::Result<()> {
    // Setup
    let mut daemon = Daemon::new("reload")?;
    let strata = serving_strata()?;
    let stopped = daemon.home.join("stop.calls");
    let stop = daemon.home.join("bin/stop.sh");
    write_executable(&stop, &format!("#!/bin/sh\necho stop >> '{}'\n", stopped.display()))?;
    let marker = daemon.home.join(".local/state/egregore/strata/local%2Fqwen.started");
    fs::create_dir_all(marker.parent().ok_or_else(|| io::Error::other("no parent"))?)?;
    fs::write(&marker, "")?;
    daemon.start(&format!(
        "[strata.\"local/qwen\"]\nserve = [\"true\"]\nstop = [\"{}\"]\nbase_url = \"{}\"\n",
        stop.display(),
        strata.base_url()
    ))?;

    // Execute
    daemon.write("")?;
    daemon.wait_for_lines("Reloaded the machine config from ", 1)?;
    let ran_before_exit = stopped.exists();
    let exited = daemon.terminate()?;

    // Assert
    assert!(!ran_before_exit, "a server used moments ago keeps running");
    assert!(exited, "SIGTERM ends the daemon cleanly");
    assert_eq!(fs::read_to_string(&stopped)?, "stop\n");
    assert!(!marker.exists());
    Ok(())
}
