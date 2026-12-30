use std::path::PathBuf;

use egregore_config::share::{CpuShare, MemoryShare};
use egregore_harness_core::HarnessKind;
use egregore_swarm_core::ArchonSpec;

use super::{ArchonLimits, agent_limits_context, memory_stop_message};
use crate::agent_slice::{ScopeLimits, Shares, online_cores};
use crate::sandbox::SandboxHost;

/// Returns a host that limits all agents together to every core and half the memory.
fn limited_host() -> SandboxHost {
    SandboxHost {
        bwrap: None,
        systemd_run: Some(PathBuf::from("/usr/bin/systemd-run")),
        slice_shares: Shares { cpu: Some(CpuShare::new(1.0).expect("a share")), memory: Some(MemoryShare::default()) },
        home: PathBuf::new(),
        runtime_dir: None,
        state_dir: PathBuf::new(),
        memory_dir: PathBuf::new(),
        broker_socket: PathBuf::new(),
        read_only: Vec::new(),
        writable: Vec::new(),
        locked: Vec::new(),
        masked: Vec::new(),
    }
}

fn unlimited_host() -> SandboxHost {
    SandboxHost { systemd_run: None, ..limited_host() }
}

/// Returns an archon with no limit on wakes by other agents.
fn uncapped_archon() -> ArchonSpec {
    ArchonSpec { agent_wakes_per_day: 0, ..ArchonSpec::builtin_aeon(0) }
}

/// Returns the limits of an archon that runs on `harness` with a context limit of 1234 tokens.
fn archon_on(harness: HarnessKind, shares: Shares, spec: &ArchonSpec) -> ArchonLimits<'_> {
    ArchonLimits { shares, spec, harness, context_limit: 1234, projects: &[], open_pull_requests: 3 }
}

#[cfg(target_os = "linux")]
#[test]
fn an_agent_is_told_the_cores_and_memory_that_it_shares_with_every_other_agent() {
    // Setup
    let host = limited_host();
    let limits = ScopeLimits::of(host.slice_shares).expect("limits");
    let cores = online_cores().expect("cores");

    // Execute
    let told = agent_limits_context(&host, None).expect("context").expect("limits to tell");

    // Assert
    assert!(
        told.starts_with(
            "The agents that Egregore starts on this machine, and the processes they run, share one limit"
        ),
        "{told}"
    );
    assert!(told.contains(&format!("{cores} of the machine's {cores} CPU cores")), "{told}");
    let memory = format!("{:.1}", limits.memory_gib);
    assert!(told.contains(&format!("{} GiB of memory", memory.trim_end_matches(".0"))), "{told}");
    assert!(!told.contains("{{") && !told.contains("archon"), "{told}");
}

#[cfg(target_os = "linux")]
#[test]
fn an_archon_with_shares_of_its_own_is_told_them_beside_the_shared_limit() {
    // Setup
    let spec = uncapped_archon();
    let shares = Shares { cpu: Some(CpuShare::new(0.5).expect("a share")), memory: None };
    let cores = f64::from(online_cores().expect("cores")) * 0.5;

    // Execute
    let told = agent_limits_context(&limited_host(), Some(archon_on(HarnessKind::Claude, shares, &spec)));

    // Assert
    let told = told.expect("context").expect("limits to tell");
    let cores = format!("{cores:.1}");
    let own =
        format!("- Your own scope, within the shared limit: at most {} CPU cores\n", cores.trim_end_matches(".0"));
    assert!(told.contains("share one limit"), "{told}");
    assert!(told.contains(&own), "{told}");
    assert!(!told.contains("{{"), "{told}");
}

#[test]
fn the_session_section_names_the_agent_wake_limit_and_none_of_the_removed_ones() {
    // Setup
    let spec = uncapped_archon();
    let capped = ArchonSpec { agent_wakes_per_day: 20, ..spec.clone() };
    let own = Shares { cpu: Some(CpuShare::default()), memory: None };
    let limits_of = |spec: &ArchonSpec| {
        let archon = archon_on(HarnessKind::Claude, own, spec);
        agent_limits_context(&unlimited_host(), Some(archon)).expect("context").expect("limits to tell")
    };

    // Execute
    let [uncapped, capped] = [&spec, &capped].map(limits_of);

    // Assert
    assert_eq!(
        uncapped,
        "Your limits as an archon:\n\n- Wakes by other agents: no limit (in the system time zone). At the limit, \
         their messages wait until the next day. The operator, events, and the schedule still wake you.\n\
         - Context: a fresh session starts once this one reaches 1234 tokens, or 80% of the model's context window \
         if that is lower"
    );
    assert!(capped.contains("- Wakes by other agents: 20 per day (in the system time zone)."), "{capped}");
    for removed in ["Writes each hour", "Time for one turn", "Spend for one turn"] {
        assert!(!capped.contains(removed), "unexpected `{removed}` in:\n{capped}");
    }
}

#[test]
fn an_archon_that_may_change_projects_is_told_which_and_how_many_pull_requests_it_may_have() {
    // Setup
    let spec = uncapped_archon();
    let projects = ["acme/app".to_owned(), "acme/lib".to_owned()];
    let archon = archon_on(HarnessKind::Claude, Shares::default(), &spec);
    let implementing = ArchonLimits { projects: &projects, open_pull_requests: 2, ..archon };

    // Execute
    let [told, untold] = [implementing, archon]
        .map(|archon| agent_limits_context(&unlimited_host(), Some(archon)).expect("context").expect("limits"));

    // Assert
    for said in ["`acme/app`, `acme/lib`", "egregore worktree create", "egregore verify", "have 2 pull requests open"] {
        assert!(told.contains(said), "missing `{said}` in:\n{told}");
    }
    assert!(!told.contains("{{") && !untold.contains("worktree"), "{told}\n{untold}");
}

#[test]
fn an_archon_is_told_of_a_handoff_below_its_limit_only_on_a_harness_that_reports_a_window() {
    // Setup: the harness of the archon, and how its context line ends.
    let smaller = "1234 tokens, or 80% of the model's context window if that is lower";
    let cases = [(HarnessKind::Claude, smaller), (HarnessKind::Pi, smaller), (HarnessKind::Antigravity, "1234 tokens")];
    let spec = uncapped_archon();

    for (harness, ending) in cases {
        // Execute
        let archon = archon_on(harness, Shares::default(), &spec);
        let told = agent_limits_context(&unlimited_host(), Some(archon)).expect("context").expect("limits to tell");

        // Assert
        assert!(told.ends_with(ending), "{harness:?}: {told}");
    }
}

#[test]
fn an_agent_that_is_not_an_archon_has_no_limits_on_a_host_that_cannot_limit_it() {
    // Execute
    let told = agent_limits_context(&unlimited_host(), None).expect("context");

    // Assert
    assert_eq!(told, None);
}

#[test]
fn the_message_after_a_stop_names_memory_as_the_reason_and_says_that_the_code_may_be_correct() {
    // Execute
    let messages = [1, 3].map(memory_stop_message);

    // Assert
    for (message, count) in messages.iter().zip([1, 3]) {
        assert!(message.starts_with(&format!("The system stopped {count} of the processes")), "{message}");
        assert!(message.contains("because memory ran out"), "{message}");
        assert!(message.contains("may be correct"), "{message}");
        assert!(!message.contains("{{") && !message.ends_with('\n'), "{message}");
    }
}
