//! The limits of agent scopes, against the machine's own systemd user session. Each test uses a slice of its own, never
//! the daemon's, and says that it did not run where there is no session.

use std::fs;
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use egregore_config::share::{CpuShare, MemoryShare};
use egregore_swarm_runtime::agent_slice::{
    Agent, BASH_ENV, Limits, Shares, SliceScopes, install_bash_env, limit_archon_scopes, limit_unit, probe,
    scope_prefix,
};

use crate::support::TestResult;

/// Prints the cgroup v2 path of its shell. A machine that also mounts v1 controllers lists them too.
const OWN_CGROUP: &str = "sed -n 's/^0:://p' /proc/self/cgroup";

/// Allocates without end by doubling a string, which does not depend on the machine's coreutils.
const RUNAWAY: &str = "bash -c 'x=a; while :; do x+=$x; done'";

/// How long a test waits for something that the kernel or another process does.
const PATIENCE: Duration = Duration::from_secs(120);

/// Returns a command that takes `mib` MiB of anonymous memory in small steps, prints `held`, and keeps the memory.
fn hold_anonymous(mib: u32) -> String {
    format!(
        "bash -c 'for ((i = 0; i < {mib}; i++)); do printf -v \"held[i]\" \"%*s\" 1048576 \"\"; \
         ((i % 8)) || sleep 0.05; done; echo held; while :; do sleep 1; done'"
    )
}

/// Returns whether `done` returned true before [`PATIENCE`] ran out.
fn wait_until(done: impl Fn() -> TestResult<bool>) -> TestResult<bool> {
    let deadline = Instant::now() + PATIENCE;
    while !done()? {
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(true)
}

/// Returns the first line that `child` prints.
fn first_line(child: &mut Child) -> TestResult<String> {
    let mut line = String::new();
    BufReader::new(child.stdout.take().ok_or("no stdout")?).read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

/// A slice for one test. Dropping it stops everything in it and removes its limits.
struct Slice {
    name: String,
    systemd_run: PathBuf,
}

impl Slice {
    /// Returns a slice limited to `memory`, or `None` where this machine cannot limit agents, saying why.
    fn limited_to(label: &str, memory: &str) -> TestResult<Option<Self>> {
        let name = format!("egregore-test-{}-{label}.slice", std::process::id());
        let systemd_run = match probe(&name) {
            Limits::Available(systemd_run) => systemd_run,
            other @ (Limits::Unavailable(_) | Limits::Unsupported) => {
                writeln!(io::stderr(), "the {label} test did not run: {other:?}")?;
                return Ok(None);
            }
        };
        let slice = Self { name, systemd_run };
        // Set what the daemon sets, and lower only the limit itself, so that a throttle below it would show here too.
        limit_unit(&slice.name, Shares { cpu: None, memory: Some(MemoryShare::default()) })?;
        systemctl(&["set-property", "--runtime", &slice.name, &format!("MemoryMax={memory}")])?;
        Ok(Some(slice))
    }

    /// Returns a command that runs `script` in a new scope for `agent`, under the scope properties in `limits`.
    fn run(&self, agent: Agent<'_>, limits: &[&str], script: &str) -> TestResult<Command> {
        let mut prefix = scope_prefix(&self.systemd_run, &self.name, agent, Shares::default())?;
        let end = prefix.pop().ok_or("a prefix ends with `--`")?;
        prefix.extend(limits.iter().flat_map(|limit| ["--property".to_owned(), (*limit).to_owned()]));
        prefix.push(end);
        let mut command = Command::new(&self.systemd_run);
        command.args(prefix.iter().skip(1)).args(["sh", "-c", script]);
        Ok(command)
    }
}

impl Drop for Slice {
    fn drop(&mut self) {
        for verb in ["stop", "revert"] {
            if let Err(err) = systemctl(&[verb, &self.name]) {
                drop(writeln!(io::stderr(), "the test left {} behind: {err}", self.name));
            }
        }
    }
}

fn systemctl(args: &[&str]) -> io::Result<()> {
    let status = Command::new("systemctl").arg("--user").args(args).status()?;
    status.success().then_some(()).ok_or_else(|| io::Error::other(format!("systemctl {args:?} failed: {status}")))
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[cfg(target_os = "linux")]
#[test]
fn a_command_runs_at_a_higher_oom_score_than_the_agent_that_starts_it() -> TestResult {
    // Setup
    let state = std::env::temp_dir().join(format!("egregore-bash-env-{}", std::process::id()));
    let own: i32 = fs::read_to_string("/proc/self/oom_score_adj")?.trim().parse()?;

    // Execute
    let bash_env = install_bash_env(&state)?;
    let ran = Command::new("bash").args(["-c", "cat /proc/self/oom_score_adj"]).env(BASH_ENV, &bash_env).output()?;

    // Assert
    assert_eq!(stdout(&ran), format!("{}\n", own.max(500)));
    assert!(ran.stderr.is_empty(), "{}", String::from_utf8_lossy(&ran.stderr));
    fs::remove_dir_all(state)?;
    Ok(())
}

#[test]
fn a_command_that_allocates_without_end_is_stopped_at_the_limit_and_its_agent_keeps_running() -> TestResult {
    // Setup
    let Some(slice) = Slice::limited_to("runaway", "128M")? else { return Ok(()) };
    let state = std::env::temp_dir().join(format!("egregore-runaway-{}", std::process::id()));
    let bash_env = install_bash_env(&state)?;

    // Execute
    let script = format!("{RUNAWAY}; echo \"the agent saw $?\"");
    let agent = slice.run(Agent::Terminal("runaway"), &[], &script)?.env(BASH_ENV, bash_env).output()?;

    // Assert
    assert_eq!(stdout(&agent), "the agent saw 137\n");
    assert!(agent.status.success(), "{}", agent.status);
    fs::remove_dir_all(state)?;
    Ok(())
}

#[test]
fn a_command_stopped_at_the_limit_of_the_slice_is_counted_in_its_own_scope_and_in_no_other() -> TestResult {
    // Setup: both scopes stay up until the counts are read.
    let Some(slice) = Slice::limited_to("counted", "128M")? else { return Ok(()) };
    let state = std::env::temp_dir().join(format!("egregore-counted-{}", std::process::id()));
    let bash_env = install_bash_env(&state)?;
    let started = |name: &str, script: &str| -> TestResult<Child> {
        let mut command = slice.run(Agent::Terminal(name), &[], script)?;
        let mut child = command.env(BASH_ENV, &bash_env).stdout(Stdio::piped()).spawn()?;
        BufReader::new(child.stdout.take().ok_or("no stdout")?).read_line(&mut String::new())?;
        Ok(child)
    };
    let quiet = started("quiet", "echo up; exec sleep 600")?;

    // Execute
    let runaway = started("runaway", &format!("{RUNAWAY}; echo stopped; exec sleep 600"))?;
    let stopped = SliceScopes::new(&slice.name).stopped_processes();
    for mut child in [quiet, runaway] {
        child.kill()?;
        child.wait()?;
    }

    // Assert
    let stopped = stopped?;
    let prefix = Agent::Terminal("runaway").unit_prefix();
    assert!(matches!(stopped.as_slice(), [scope] if scope.unit.starts_with(&prefix) && scope.count > 0), "{stopped:?}");
    fs::remove_dir_all(state)?;
    Ok(())
}

#[test]
fn agents_that_fill_the_limit_with_anonymous_memory_lose_one_process_and_the_others_keep_working() -> TestResult {
    // Setup
    let Some(slice) = Slice::limited_to("filled", "256M")? else { return Ok(()) };
    let state = std::env::temp_dir().join(format!("egregore-filled-{}", std::process::id()));
    let bash_env = install_bash_env(&state)?;
    let counter = state.join("counter");
    let script = format!(
        "{OWN_CGROUP}; n=0; while :; do n=$((n + 1)); echo $n > '{0}.new'; mv '{0}.new' '{0}'; sleep 0.1; done",
        counter.display()
    );
    let mut bystander = slice.run(Agent::Terminal("bystander"), &[], &script)?.stdout(Stdio::piped()).spawn()?;
    let scope = Path::new("/sys/fs/cgroup").join(first_line(&mut bystander)?.trim_start_matches('/'));
    let cgroup = scope.parent().ok_or("the scope is in no slice")?;
    let scopes = SliceScopes::new(&slice.name);

    // Execute: together the three commands need 360 MiB. Each scope's own shell outlives its command.
    let fill = format!("{}; exec sleep 600", hold_anonymous(120));
    let mut agents = vec![bystander];
    for name in ["first", "second", "third"] {
        let mut agent = slice.run(Agent::Terminal(name), &[], &fill)?;
        agents.push(agent.env(BASH_ENV, &bash_env).stdout(Stdio::null()).spawn()?);
    }
    let was_stopped = wait_until(|| Ok(!scopes.stopped_processes()?.is_empty()))?;
    let count = || -> TestResult<u64> { Ok(fs::read_to_string(&counter)?.trim().parse()?) };
    let at_stop = count()?;
    let still_counts = wait_until(|| Ok(count()? > at_stop + 5))?;
    let stopped = scopes.stopped_processes()?;
    let (high, events) =
        (fs::read_to_string(cgroup.join("memory.high"))?, fs::read_to_string(cgroup.join("memory.events"))?);
    let mut ended = Vec::new();
    for agent in &mut agents {
        ended.extend(agent.try_wait()?);
        agent.kill()?;
        agent.wait()?;
    }

    // Assert
    assert!(was_stopped, "the kernel stopped no process: {events}");
    assert!(still_counts, "the bystander stalled at {at_stop}");
    let bystander = Agent::Terminal("bystander").unit_prefix();
    assert!(stopped.iter().all(|scope| !scope.unit.starts_with(&bystander)), "{stopped:?}");
    assert!(ended.is_empty(), "a scope's own shell ended: {ended:?}");
    assert_eq!(high.trim(), "max");
    assert!(events.lines().any(|line| line == "high 0"), "{events}");
    fs::remove_dir_all(state)?;
    Ok(())
}

#[test]
fn a_slice_nearly_full_of_anonymous_memory_reads_as_at_its_limit_and_one_full_of_page_cache_does_not() -> TestResult {
    // Setup
    let Some(anonymous) = Slice::limited_to("anonymous", "256M")? else { return Ok(()) };
    let Some(cached) = Slice::limited_to("cached", "256M")? else { return Ok(()) };
    // Keep the file out of `/tmp`, which can be a tmpfs, whose files the kernel cannot reclaim.
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("page-cache-{}", std::process::id()));
    fs::File::create(&file)?.set_len(512 << 20)?;
    let read = format!("cat '{}' > /dev/null; {OWN_CGROUP}; exec sleep 600", file.display());

    // Execute
    let mut holder =
        anonymous.run(Agent::Terminal("holder"), &[], &hold_anonymous(236))?.stdout(Stdio::piped()).spawn()?;
    let mut reader = cached.run(Agent::Terminal("reader"), &[], &read)?.stdout(Stdio::piped()).spawn()?;
    let held = first_line(&mut holder)?;
    let full = SliceScopes::new(&anonymous.name).memory();
    let scope = Path::new("/sys/fs/cgroup").join(first_line(&mut reader)?.trim_start_matches('/'));
    let in_use = fs::read_to_string(scope.with_file_name("memory.current"));
    let reclaimable = SliceScopes::new(&cached.name).memory();
    for child in [&mut holder, &mut reader] {
        child.kill()?;
        child.wait()?;
    }
    fs::remove_file(file)?;

    // Assert
    assert_eq!(held, "held");
    let full = full?.ok_or("the slice does not run")?;
    assert!(full.is_at_limit(None), "{full:?}");
    let (in_use, reclaimable) = (in_use?.trim().parse::<u64>()?, reclaimable?.ok_or("the slice does not run")?);
    assert!(in_use >= 230 << 20, "the page cache left {in_use} bytes in use");
    assert!(!reclaimable.is_at_limit(None), "{reclaimable:?}");
    Ok(())
}

#[test]
fn a_scope_with_a_lower_limit_than_its_slice_is_stopped_at_its_own_limit() -> TestResult {
    // Setup
    let Some(slice) = Slice::limited_to("lower", "256M")? else { return Ok(()) };

    // Execute: count how often the scope's limit and then the slice's own limit were reached.
    let script = format!(
        "{RUNAWAY}; cg=/sys/fs/cgroup$({OWN_CGROUP}); \
         grep -h '^max ' \"$cg/memory.events.local\" \"${{cg%/*}}/memory.events.local\""
    );
    let agent = slice.run(Agent::Archon("lower"), &["MemoryMax=64M", "MemorySwapMax=0"], &script)?.output()?;

    // Assert
    let reached: Vec<u64> = stdout(&agent)
        .lines()
        .filter_map(|line| line.strip_prefix("max "))
        .map(str::parse)
        .collect::<Result<_, _>>()?;
    assert!(matches!(reached.as_slice(), [scope, 0] if *scope > 0), "{reached:?}");
    Ok(())
}

#[test]
fn a_changed_share_applies_to_the_running_scope_of_an_archon() -> TestResult {
    // Setup
    let Some(slice) = Slice::limited_to("changed", "256M")? else { return Ok(()) };
    let archon = format!("changed{}", std::process::id());
    let script = format!("{OWN_CGROUP}; exec sleep 60");
    let mut running = slice.run(Agent::Archon(&archon), &[], &script)?.stdout(Stdio::piped()).spawn()?;
    let mut cgroup = String::new();
    BufReader::new(running.stdout.take().ok_or("no stdout")?).read_line(&mut cgroup)?;
    let cgroup = Path::new("/sys/fs/cgroup").join(cgroup.trim().trim_start_matches('/'));
    let limits = || -> io::Result<[String; 3]> {
        let read = |file: &str| fs::read_to_string(cgroup.join(file)).map(|text| text.trim().to_owned());
        // systemd turns the cpu controller off while no unit in the slice sets a CPU property, which removes `cpu.max`.
        let cpu = match read("cpu.max") {
            Err(err) if err.kind() == io::ErrorKind::NotFound => "max 100000".to_owned(),
            cpu => cpu?,
        };
        Ok([read("memory.max")?, read("memory.swap.max")?, cpu])
    };

    let is_limited =
        |[memory, swap, cpu]: &[String; 3]| memory.parse::<u64>().is_ok() && swap == "0" && !cpu.starts_with("max ");
    let is_lifted = |[memory, swap, cpu]: &[String; 3]| memory == "max" && swap == "max" && cpu.starts_with("max ");

    // Execute
    let shares = Shares { cpu: Some(CpuShare::new(0.05)?), memory: Some(MemoryShare::new(0.1)?) };
    limit_archon_scopes(&archon, shares)?;
    let limited = once_applied(limits, is_limited);
    limit_archon_scopes(&archon, Shares::default())?;
    let lifted = once_applied(limits, is_lifted);
    running.kill()?;
    running.wait()?;

    // Assert
    let (limited, lifted) = (limited?, lifted?);
    assert!(is_limited(&limited), "{limited:?}");
    assert!(is_lifted(&lifted), "{lifted:?}");
    Ok(())
}

/// Returns the first reading of a cgroup that `applied` accepts, or the last one after ten seconds. systemd may write
/// a limit to the cgroup after `systemctl` has returned.
fn once_applied(
    read: impl Fn() -> io::Result<[String; 3]>,
    applied: impl Fn(&[String; 3]) -> bool,
) -> io::Result<[String; 3]> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let limits = read()?;
        if applied(&limits) || Instant::now() >= deadline {
            return Ok(limits);
        }
        thread::sleep(Duration::from_millis(50));
    }
}
