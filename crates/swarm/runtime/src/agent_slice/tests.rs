use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs, io, thread};

use proptest::prelude::*;

use egregore_config::share::{CpuShare, MemoryShare};
use egregore_test_support::{temp_socket_dir, write_executable};

use super::{
    AGENTS_SLICE, Agent, BASH_ENV, MemoryStall, ScopeLimits, Shares, SliceScopes, StoppedProcesses, bash_env_script,
    build_jobs, cores_in, cpu_quota, holds_archon, install_bash_env, jobs_within, limit_archon_scopes, memory_of,
    memory_properties, online_cores, probe, runs_inside, scope_prefix, stalled_in, stopped_in, write_bash_env,
};
use crate::sandbox::SandboxHost;
use crate::strata::meminfo::mem_total_mib;

/// The first of two archon scopes that the stand-in `systemctl` lists.
const FIRST_SCOPE: &str = "egregore-archon.smith.1.scope";
const SECOND_SCOPE: &str = "egregore-archon.smith.2.scope";

/// What the stand-ins for `systemctl` and `systemd-run` play.
#[derive(Default)]
struct Manager {
    /// The controllers of the user manager.
    controllers: &'static str,
    /// The unit whose `set-property` fails.
    refused: &'static str,
    /// The unit that `is-active` reports as running.
    running: &'static str,
}

/// What a process that asked a [`Manager`] printed, and what `systemctl` was called with.
struct Asked {
    stand_ins: PathBuf,
    printed: String,
    calls: Vec<String>,
}

/// Returns what the test `name` prints as a child of this one, with `envs` added to its environment.
fn child(name: &str, envs: &[(&str, &Path)]) -> io::Result<String> {
    let output =
        Command::new(env::current_exe()?).args([name, "--exact", "--nocapture"]).envs(envs.iter().copied()).output()?;
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() { Ok(printed) } else { Err(io::Error::other(printed)) }
}

/// Returns what a process whose `PATH` holds only the stand-ins of `manager` gets from it.
fn asked(label: &str, manager: &Manager) -> io::Result<Asked> {
    let dir = env::temp_dir().join(format!("egregore-manager-{label}-{}", std::process::id()));
    let calls = dir.join("calls");
    let systemctl = format!(
        "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$2\" in\n\
         show) case \"$5\" in idle.slice) echo ;; unknown.slice) echo 'No such unit' >&2; exit 1 ;; \
         *) echo /fake ;; esac ;;\n\
         list-units) printf '{FIRST_SCOPE} loaded active\\n{SECOND_SCOPE} loaded active\\n' ;;\n\
         set-property) if [ \"$4\" = '{}' ]; then echo 'Access denied' >&2; exit 1; fi ;;\n\
         is-active) [ \"$4\" = '{}' ] || exit 3 ;;\n\
         esac\n",
        calls.display(),
        manager.refused,
        manager.running
    );
    write_executable(&dir.join("systemctl"), &systemctl)?;
    write_executable(&dir.join("systemd-run"), &format!("#!/bin/sh\necho '{}'\n", manager.controllers))?;
    let printed = child(ASK, &[("EGREGORE_TEST_MANAGER", &dir), ("PATH", &dir)])?;
    let calls = fs::read_to_string(calls)?.lines().map(str::to_owned).collect();
    fs::remove_dir_all(&dir)?;
    Ok(Asked { stand_ins: dir, printed, calls })
}

const ASK: &str = "agent_slice::tests::ask_the_user_manager_on_the_path";

/// Runs only as the child that [`asked`] starts, since a test cannot change its own environment.
#[test]
fn ask_the_user_manager_on_the_path() {
    if env::var_os("EGREGORE_TEST_MANAGER").is_none() {
        return;
    }
    let shares = Shares { cpu: Some(CpuShare::default()), memory: Some(MemoryShare::default()) };
    let mut host = SandboxHost {
        bwrap: None,
        systemd_run: None,
        slice_shares: Shares::default(),
        home: PathBuf::new(),
        runtime_dir: None,
        state_dir: PathBuf::new(),
        memory_dir: PathBuf::new(),
        broker_socket: PathBuf::new(),
        read_only: Vec::new(),
        writable: Vec::new(),
        locked: Vec::new(),
        masked: Vec::new(),
    };
    println!("probe: {:?}", probe(AGENTS_SLICE));
    let refusal = host.limit_agents(shares);
    println!("limit_agents: {refusal:?}");
    println!("starts agents through: {:?}", host.systemd_run);
    let archon = Shares { cpu: None, ..shares };
    println!("archons: {:?}", limit_archon_scopes("smith", archon).map_err(|err| err.to_string()));
    let running = SliceScopes::new("running.slice");
    let group = || running.cgroup().map_err(|err| err.to_string());
    println!("running slice: {:?} then {:?}", group(), group());
    let idle = SliceScopes::new("idle.slice");
    let stopped = |slice: &SliceScopes| slice.stopped_processes().map_err(|err| err.to_string());
    println!("idle slice: {:?} then {:?}", stopped(&idle), stopped(&idle));
    println!("memory of the idle slice: {:?}", idle.memory().map_err(|err| err.to_string()));
    println!("unknown slice: {:?}", stopped(&SliceScopes::new("unknown.slice")));
}

/// Returns what follows `label` on the line of `printed` that starts with it.
fn line<'a>(printed: &'a str, label: &str) -> &'a str {
    printed.lines().find_map(|line| line.split_once(label)).map_or("", |(_, rest)| rest)
}

/// Returns the number in a `Name=12.34%` property.
fn percent(property: &str) -> f64 {
    property.split(['=', '%']).nth(1).expect("a value").parse().expect("a percentage")
}

#[test]
fn the_command_shell_still_reads_the_file_that_bash_env_named_for_the_daemon() {
    // Setup
    let dir = std::env::temp_dir().join(format!("egregore-inherited-env-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("scratch");
    let operators = dir.join("a \"quoted\" env.sh");
    fs::write(&operators, "export FROM_OPERATOR=kept\n").expect("operator's file");
    let written = dir.join("bash_env.sh");
    fs::write(&written, bash_env_script(operators.to_str())).expect("script");

    // Execute
    let ran =
        Command::new("bash").args(["-c", "echo \"$FROM_OPERATOR $?\""]).env(BASH_ENV, &written).output().expect("bash");

    // Assert
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "kept 0\n");
    fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn a_running_scope_loses_every_memory_limit_that_a_removed_share_had_set() {
    // Setup
    let name = |property: &str| property.split('=').next().unwrap_or(property).to_owned();
    let set = memory_properties(MemoryShare::default()).map(|property| name(&property));

    // Execute
    let lifted: Vec<String> = Shares::default().lifted().map(name).collect();

    // Assert
    assert!(set.iter().all(|limit| lifted.contains(limit)), "set {set:?}, lifted {lifted:?}");
}

#[test]
fn a_process_with_another_bash_env_leaves_the_script_of_the_first_as_it_was() {
    // Setup
    let state = std::env::temp_dir().join(format!("egregore-two-envs-{}", std::process::id()));
    let operators = state.join("operators.sh");
    let daemons = write_bash_env(&state, Some(operators.as_os_str())).expect("daemon's script");
    let written = fs::read_to_string(&daemons).expect("script");

    // Execute
    let attached = write_bash_env(&state, None).expect("attach's script");
    let restarted = write_bash_env(&state, Some(daemons.as_os_str())).expect("script of a nested daemon");

    // Assert
    assert!(attached != daemons && restarted != daemons && restarted != attached);
    assert_eq!(fs::read_to_string(&daemons).expect("script"), written);
    fs::remove_dir_all(state).expect("cleanup");
}

#[cfg(target_os = "linux")]
#[test]
fn a_manager_with_both_controllers_limits_the_slice_and_each_running_archon_scope() {
    // Setup
    let manager = Manager { controllers: "cpu memory pids", ..Manager::default() };

    // Execute
    let asked = asked("limits", &manager).expect("asked");

    // Assert
    let systemd_run = asked.stand_ins.join("systemd-run");
    assert_eq!(line(&asked.printed, "probe: "), format!("Available({systemd_run:?})"));
    assert_eq!(line(&asked.printed, "limit_agents: "), "None");
    assert_eq!(line(&asked.printed, "starts agents through: "), format!("Some({systemd_run:?})"));
    assert_eq!(line(&asked.printed, "archons: "), "Ok(())");
    let set: Vec<&str> = asked.calls.iter().filter_map(|call| call.strip_prefix("--user set-property ")).collect();
    let memory = "MemoryMax=50.00% MemoryHigh=100% MemorySwapMax=0";
    assert!(set[0].starts_with(&format!("--runtime {AGENTS_SLICE} {memory} CPUQuota=")), "{set:?}");
    assert_eq!(set[1..], [FIRST_SCOPE, SECOND_SCOPE].map(|scope| format!("--runtime {scope} {memory} CPUQuota=")));
    let listed = "--user list-units --plain --no-legend egregore-archon.smith.*.scope";
    assert!(asked.calls.iter().any(|call| call == listed), "{:?}", asked.calls);
}

#[cfg(target_os = "linux")]
#[test]
fn a_manager_without_the_cpu_controller_cannot_limit_agents() {
    // Setup
    let manager = Manager { controllers: "memory pids", ..Manager::default() };

    // Execute
    let asked = asked("controllers", &manager).expect("asked");

    // Assert
    let reason = "the systemd user manager has no `cpu` controller";
    assert_eq!(line(&asked.printed, "probe: "), format!("Unavailable({reason:?})"));
    assert_eq!(line(&asked.printed, "limit_agents: "), format!("Some({reason:?})"));
    assert_eq!(line(&asked.printed, "starts agents through: "), "None");
    let slice = format!("--user set-property --runtime {AGENTS_SLICE}");
    assert!(!asked.calls.iter().any(|call| call.starts_with(&slice)), "{:?}", asked.calls);
}

#[cfg(target_os = "linux")]
#[test]
fn a_slice_that_systemctl_refuses_to_limit_is_reported_with_what_it_said() {
    // Setup
    let manager = Manager { controllers: "cpu memory", refused: AGENTS_SLICE, ..Manager::default() };

    // Execute
    let asked = asked("refused", &manager).expect("asked");

    // Assert
    assert!(line(&asked.printed, "limit_agents: ").contains("Access denied"), "{}", asked.printed);
    assert_eq!(line(&asked.printed, "starts agents through: "), "None");
}

#[cfg(target_os = "linux")]
#[test]
fn a_refused_limit_is_an_error_only_for_a_scope_that_still_runs() {
    // Setup
    let ended = Manager { controllers: "cpu memory", refused: SECOND_SCOPE, ..Manager::default() };
    let running = Manager { running: SECOND_SCOPE, ..ended };

    // Execute
    let after_end = asked("ended", &ended).expect("asked");
    let still_running = asked("running", &running).expect("asked");

    // Assert
    assert_eq!(line(&after_end.printed, "archons: "), "Ok(())");
    assert!(line(&still_running.printed, "archons: ").contains("Access denied"), "{}", still_running.printed);
}

const INSTALL: &str = "agent_slice::tests::install_the_script_of_this_environment";

/// Runs only as a child, since a test cannot change its own environment.
#[test]
fn install_the_script_of_this_environment() {
    let Some(state) = env::var_os("EGREGORE_TEST_STATE") else { return };
    println!("installed: {}", install_bash_env(Path::new(&state)).expect("script").display());
}

#[test]
fn the_installed_script_reads_what_bash_env_named_and_an_empty_value_names_nothing() {
    // Setup
    let state = env::temp_dir().join(format!("egregore-installed-env-{}", std::process::id()));
    let operators = state.join("operators.sh");
    let install = |named: &Path| {
        let printed = child(INSTALL, &[("EGREGORE_TEST_STATE", &state), (BASH_ENV, named)]).expect("child");
        PathBuf::from(line(&printed, "installed: "))
    };

    // Execute
    let reading = install(&operators);
    let alone = install(Path::new(""));

    // Assert
    let script = fs::read_to_string(&reading).expect("script");
    assert!(script.contains(&format!(". \"{}\"", operators.display())), "{script}");
    assert_eq!(alone, state.join("environments/bash_env.sh"));
    assert!(!fs::read_to_string(&alone).expect("script").contains(". \""));
    fs::remove_dir_all(state).expect("cleanup");
}

/// Returns the values of each `--property` of a scope command.
fn properties(command: &[String]) -> Vec<&str> {
    command.windows(2).filter(|pair| pair[0] == "--property").map(|pair| pair[1].as_str()).collect()
}

/// Returns the value that follows `flag` in a scope command.
fn value_of<'a>(command: &'a [String], flag: &str) -> &'a str {
    command.windows(2).find(|pair| pair[0] == flag).map_or("", |pair| pair[1].as_str())
}

#[cfg(target_os = "linux")]
#[test]
fn a_scope_command_names_the_scope_after_its_agent_and_puts_the_set_shares_on_it() {
    // Setup
    let systemd_run = Path::new("/usr/bin/systemd-run");
    let shares = Shares { cpu: Some(CpuShare::new(1.0).expect("a share")), memory: Some(MemoryShare::default()) };

    // Execute
    let terminal = scope_prefix(systemd_run, AGENTS_SLICE, Agent::Terminal("a-b_c.d/e"), shares).expect("command");
    let archon = scope_prefix(systemd_run, AGENTS_SLICE, Agent::Archon("smith"), Shares::default()).expect("command");

    // Assert
    assert_eq!(
        terminal[..7],
        ["/usr/bin/systemd-run", "--user", "--scope", "--quiet", "--collect", "--slice", AGENTS_SLICE]
    );
    assert!(terminal.iter().any(|arg| arg == "--expand-environment=no"), "{terminal:?}");
    assert_eq!(terminal.last().map(String::as_str), Some("--"));
    let unit = value_of(&terminal, "--unit");
    assert!(unit.starts_with("egregore-agent.a-b_c-d-e.") && unit.ends_with(".scope"), "{unit}");
    assert_eq!(value_of(&terminal, "--description"), "egregore agent a-b_c.d/e");
    let [policy, max, high, swap, cpu] = properties(&terminal)[..] else { panic!("{terminal:?}") };
    assert_eq!(
        [policy, max, high, swap],
        ["OOMPolicy=continue", "MemoryMax=50.00%", "MemoryHigh=100%", "MemorySwapMax=0"]
    );
    let usable = thread::available_parallelism().map(NonZero::get).expect("cores");
    assert!(percent(cpu) >= f64::from(u32::try_from(usable).expect("cores")) * 100.0, "{cpu}");
    assert!(value_of(&archon, "--unit").starts_with("egregore-archon.smith."), "{archon:?}");
    assert_eq!(value_of(&archon, "--description"), "egregore archon smith");
    assert_eq!(properties(&archon), ["OOMPolicy=continue"]);
}

#[test]
fn every_numbered_cpu_line_of_proc_stat_is_one_core() {
    // Setup
    let two = "cpu  9 9\ncpu0 4 4\ncpu1 5 5\nintr 1\nctxt 2\n";

    // Execute
    let counted = cores_in(two);
    let none = cores_in("cpu  9 9\nintr 1\n");

    // Assert
    assert_eq!(counted.expect("cores"), 2);
    assert!(none.is_err());
}

/// Writes `events` as the `memory.events` of the control group `dir`.
fn write_events(dir: &Path, events: &str) {
    fs::create_dir_all(dir).expect("control group");
    fs::write(dir.join("memory.events"), events).expect("memory.events");
}

#[test]
fn each_scope_of_a_slice_with_a_stopped_process_is_counted() {
    // Setup
    let slice = temp_socket_dir("slice-events");
    write_events(&slice.join("stopped.scope"), "max 4\noom 2\noom_kill 2\noom_group_kill 0\n");
    write_events(&slice.join("untouched.scope"), "oom_kill 0\n");
    write_events(&slice.join("nested.slice"), "oom_kill 7\n");
    fs::create_dir_all(slice.join("ended.scope")).expect("a scope that ended");

    // Execute
    let stopped = stopped_in(&slice).expect("read");
    let gone = stopped_in(&slice.join("no-such.slice")).expect("read");

    // Assert
    assert_eq!(stopped, [StoppedProcesses { unit: "stopped.scope".to_owned(), count: 2 }]);
    assert_eq!(gone, []);
    fs::remove_dir_all(slice).expect("cleanup");
}

#[test]
fn a_memory_events_file_without_an_oom_kill_count_is_an_error() {
    // Setup
    let slice = temp_socket_dir("bad-events");
    write_events(&slice.join("bad.scope"), "oom_group_kill 1\n");

    // Execute
    let stopped = stopped_in(&slice);

    // Assert
    assert!(stopped.is_err(), "{stopped:?}");
    fs::remove_dir_all(slice).expect("cleanup");
}

/// Writes `pressure` as the `memory.pressure` of the control group `dir`.
fn write_pressure(dir: &Path, pressure: &str) {
    fs::create_dir_all(dir).expect("control group");
    fs::write(dir.join("memory.pressure"), pressure).expect("memory.pressure");
}

#[test]
fn the_stall_of_a_scope_is_the_total_of_its_full_line_and_a_scope_without_pressure_has_none() {
    // Setup
    let slice = temp_socket_dir("slice-pressure");
    let some = "some avg10=1.00 avg60=0.50 avg300=0.10 total=900\n";
    write_pressure(&slice.join("held.scope"), &format!("{some}full avg10=0.40 avg60=0.10 avg300=0.00 total=700\n"));
    write_pressure(&slice.join("nested.slice"), &format!("{some}full avg10=0.00 avg60=0.00 avg300=0.00 total=5\n"));
    fs::create_dir_all(slice.join("ended.scope")).expect("a scope that ended");
    let without_full = temp_socket_dir("bad-pressure");
    write_pressure(&without_full.join("bad.scope"), some);

    // Execute
    let stalled = stalled_in(&slice).expect("read");
    let gone = stalled_in(&slice.join("no-such.slice")).expect("read");
    let unreadable = stalled_in(&without_full);

    // Assert
    assert_eq!(stalled, [MemoryStall { unit: "held.scope".to_owned(), total_micros: 700 }]);
    assert_eq!(gone, []);
    assert!(unreadable.is_err(), "{unreadable:?}");
    fs::remove_dir_all(slice).expect("cleanup");
    fs::remove_dir_all(without_full).expect("cleanup");
}

/// Writes the memory files of the control group `dir`, with 30 bytes of `current` reclaimable.
fn write_memory(dir: &Path, current: u64, max: &str, oom: u64) {
    fs::create_dir_all(dir).expect("control group");
    let stat = "anon 7\ninactive_file 10\nactive_file 15\nslab_reclaimable 5\nslab_unreclaimable 9\n";
    let events = format!("low 0\nhigh 0\nmax 4\noom {oom}\noom_kill 0\n");
    let files = [
        ("memory.current", format!("{current}\n")),
        ("memory.max", format!("{max}\n")),
        ("memory.stat", stat.to_owned()),
        ("memory.events.local", events),
    ];
    for (file, text) in files {
        fs::write(dir.join(file), text).expect(file);
    }
}

#[test]
fn a_slice_is_at_its_limit_from_nine_tenths_of_memory_that_the_kernel_cannot_reclaim() {
    // Setup
    let slice = temp_socket_dir("slice-memory");
    let read = |current, max: &str| {
        write_memory(&slice, current, max, 0);
        memory_of(&slice).expect("read").expect("runs")
    };

    // Execute
    let readings = [read(929, "1000"), read(930, "1000"), read(9_999, "max"), read(20, "1000")];
    let at_limit = readings.map(|reading| reading.is_at_limit(None));

    // Assert
    assert_eq!(readings.map(|reading| reading.unreclaimable), [899, 900, 9_969, 0]);
    assert_eq!(readings.map(|reading| reading.limit), [Some(1_000), Some(1_000), None, Some(1_000)]);
    assert_eq!(at_limit, [false, true, false, false]);
    fs::remove_dir_all(slice).expect("cleanup");
}

#[test]
fn a_failed_allocation_since_the_last_reading_counts_as_the_limit_and_a_restarted_count_does_not() {
    // Setup
    let slice = temp_socket_dir("slice-oom");
    let read = |oom| {
        write_memory(&slice, 100, "1000", oom);
        memory_of(&slice).expect("read").expect("runs")
    };
    let (two, three) = (read(2), read(3));

    // Execute
    let at_limit = [(three, Some(two)), (three, Some(three)), (two, Some(three)), (three, None)]
        .map(|(reading, previous)| reading.is_at_limit(previous.as_ref()));

    // Assert
    assert_eq!(at_limit, [true, false, false, false]);
    fs::remove_dir_all(slice).expect("cleanup");
}

#[test]
fn a_slice_that_ended_has_no_memory_and_an_unreadable_value_is_an_error() {
    // Setup
    let slice = temp_socket_dir("slice-unreadable");
    let gone = memory_of(&slice.join("no-such.slice"));
    let broken = [
        ("memory.current", "many\n"),
        ("memory.max", "\n"),
        ("memory.stat", "inactive_file 10\nslab_reclaimable 5\n"),
        ("memory.events.local", "oom_kill 1\n"),
    ];

    // Execute
    let refused = broken.map(|(file, text)| {
        write_memory(&slice, 100, "1000", 0);
        fs::write(slice.join(file), text).expect(file);
        memory_of(&slice).map_err(|err| err.to_string())
    });

    // Assert
    assert_eq!(gone.expect("read"), None);
    for ((file, _), refusal) in broken.iter().zip(&refused) {
        assert!(refusal.as_ref().is_err_and(|err| err.contains(file)), "{file}: {refusal:?}");
    }
    fs::remove_dir_all(slice).expect("cleanup");
}

#[cfg(target_os = "linux")]
#[test]
fn a_slice_is_looked_up_only_until_it_first_runs() {
    // Execute
    let asked = asked("scopes", &Manager::default()).expect("asked");

    // Assert
    let lookups = |slice: &str| {
        let call = format!("--user show --property=ControlGroup --value {slice}");
        asked.calls.iter().filter(|made| **made == call).count()
    };
    let found = "Ok(Some(\"/sys/fs/cgroup/fake\"))";
    assert_eq!(line(&asked.printed, "running slice: "), format!("{found} then {found}"));
    assert_eq!(line(&asked.printed, "idle slice: "), "Ok([]) then Ok([])");
    assert!(line(&asked.printed, "unknown slice: ").contains("No such unit"), "{}", asked.printed);
    assert_eq!(line(&asked.printed, "memory of the idle slice: "), "Ok(None)");
    assert_eq!((lookups("running.slice"), lookups("idle.slice")), (1, 3));
}

#[test]
fn a_control_group_that_cannot_be_read_for_another_reason_than_its_end_is_an_error() {
    // Setup
    let slice = temp_socket_dir("unreadable-events");
    fs::create_dir_all(slice.join("odd.scope/memory.events")).expect("a directory in place of the file");
    fs::write(slice.join("file.slice"), "").expect("a file in place of the control group");

    // Execute
    let events = stopped_in(&slice);
    let group = stopped_in(&slice.join("file.slice"));

    // Assert
    assert!(events.is_err(), "{events:?}");
    assert!(group.is_err(), "{group:?}");
    fs::remove_dir_all(slice).expect("cleanup");
}

#[cfg(target_os = "linux")]
#[test]
fn shares_come_to_that_part_of_the_cores_and_installed_memory_of_this_machine() {
    // Setup
    let half = Shares {
        cpu: Some(CpuShare::new(0.5).expect("a share")),
        memory: Some(MemoryShare::new(0.5).expect("a share")),
    };
    let cores = f64::from(online_cores().expect("cores"));
    let installed_mib = f64::from(u32::try_from(mem_total_mib().expect("MemTotal")).expect("in range"));

    // Execute
    let limits = ScopeLimits::of(half).expect("limits");

    // Assert
    assert_eq!(limits, ScopeLimits { cores: cores / 2.0, memory_gib: installed_mib / 2048.0 });
}

#[cfg(target_os = "linux")]
#[test]
fn a_full_share_of_this_machine_is_a_build_job_for_each_core() {
    // Execute
    let jobs = build_jobs(CpuShare::new(1.0).expect("a share"));

    // Assert
    assert_eq!(jobs.expect("jobs"), online_cores().expect("cores"));
}

#[test]
fn a_share_of_0_29_of_100_cores_is_29_jobs() {
    // Execute
    let jobs = jobs_within(CpuShare::new(0.29).expect("a share"), 100);

    // Assert
    assert_eq!(jobs, 29);
}

#[cfg(target_os = "linux")]
#[test]
fn a_process_runs_inside_the_slices_of_its_cgroup_and_no_other() {
    // Setup: a container may show no slice at all.
    let cgroups = fs::read_to_string("/proc/self/cgroup").expect("own cgroups");
    let own = cgroups.split(['/', '\n']).find(|part| part.ends_with(".slice"));

    // Execute
    let other = runs_inside("egregore-no-such.slice");

    // Assert
    assert!(!other);
    assert!(own.is_none_or(runs_inside), "{cgroups}");
}

fn cpu_shares() -> impl Strategy<Value = Option<CpuShare>> {
    proptest::option::of((CpuShare::LEAST..=1.0).prop_map(|share| CpuShare::new(share).expect("in range")))
}

fn memory_shares() -> impl Strategy<Value = Option<MemoryShare>> {
    proptest::option::of((MemoryShare::LEAST..=1.0).prop_map(|share| MemoryShare::new(share).expect("in range")))
}

fn shares() -> impl Strategy<Value = Shares> {
    (cpu_shares(), memory_shares()).prop_map(|(cpu, memory)| Shares { cpu, memory })
}

/// A name that goes into a unit name unchanged.
const UNIT_SAFE_NAME: &str = "[a-z0-9_-]{1,12}";

proptest! {
    #[test]
    fn build_jobs_are_at_least_one_and_stay_within_the_quota(share in CpuShare::LEAST..=1.0, cores in 1_u32..1024) {
        // Setup
        let share = CpuShare::new(share).expect("in range");

        // Execute
        let jobs = jobs_within(share, cores);

        // Assert
        let quota = percent(&cpu_quota(share, cores));
        prop_assert!((1..=cores).contains(&jobs), "{}", jobs);
        prop_assert!(jobs == 1 || f64::from(jobs) * 100.0 <= quota, "{} jobs, {}%", jobs, quota);
        prop_assert!(jobs == cores || f64::from(jobs + 1) * 100.0 > quota, "{} jobs, {}%", jobs, quota);
    }

    #[test]
    fn a_share_within_a_slice_is_never_above_either(own in shares(), slice in shares()) {
        // Execute
        let within = own.within(slice);

        // Assert
        let cpu = [own.cpu, slice.cpu].into_iter().flatten().map(CpuShare::get).reduce(f64::min);
        let memory = [own.memory, slice.memory].into_iter().flatten().map(MemoryShare::get).reduce(f64::min);
        prop_assert_eq!(within.cpu.map(CpuShare::get), cpu);
        prop_assert_eq!(within.memory.map(MemoryShare::get), memory);
    }

    #[test]
    fn a_unit_starts_with_the_prefix_of_its_own_agent_and_of_no_other(
        name in UNIT_SAFE_NAME,
        other in UNIT_SAFE_NAME,
        started in any::<u128>(),
    ) {
        // Setup
        let unit = Agent::Terminal(&name).unit(started);

        // Execute
        let holds = |agent: Agent<'_>| unit.starts_with(&agent.unit_prefix());

        // Assert
        prop_assert!(holds(Agent::Terminal(&name)));
        prop_assert!(name == other || !holds(Agent::Terminal(&other)), "{}", unit);
        prop_assert!(!holds(Agent::Archon(&other)), "{}", unit);
        prop_assert!(!holds_archon(&unit) && holds_archon(&Agent::Archon(&name).unit(started)), "{}", unit);
    }

    #[test]
    fn every_memory_share_limits_the_memory_with_no_throttle_and_no_swap(share in MemoryShare::LEAST..=1.0) {
        // Execute
        let [max, high, swap] = memory_properties(MemoryShare::new(share).expect("in range"));

        // Assert
        prop_assert!((percent(&max) - share * 100.0).abs() <= 0.005, "{}", max);
        prop_assert_eq!(high, "MemoryHigh=100%");
        prop_assert_eq!(swap, "MemorySwapMax=0");
    }

    #[test]
    fn a_cpu_quota_never_exceeds_all_cores(share in CpuShare::LEAST..=1.0, cores in 1_u32..1024) {
        // Execute
        let quota = cpu_quota(CpuShare::new(share).expect("in range"), cores);

        // Assert
        prop_assert!(percent(&quota) <= f64::from(cores) * 100.0, "{}", quota);
        prop_assert!(percent(&quota) > 0.0, "{}", quota);
    }
}
