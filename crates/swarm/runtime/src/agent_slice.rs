//! The systemd slice that holds every agent the daemon starts: the CPU and memory limits of the slice and of an
//! archon's own scope, the command that starts an agent in a scope, and the file that makes the kernel stop an agent's
//! build before the agent.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::iter;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use egregore_config::share::{CpuShare, MemoryShare};
use egregore_config::{ArchonConfig, DaemonConfig};
use egregore_contracts::error::{Error, Result};
use egregore_contracts::files::write_if_changed;

use crate::sandbox::on_path;

/// The slice that every agent the daemon starts runs in.
pub const AGENTS_SLICE: &str = "egregore-agents.slice";

/// `MemoryHigh` as a part of `MemoryMax`, so that builds slow down before the kernel stops a process.
const MEMORY_HIGH_PART: f64 = 0.9;

/// The controllers that the systemd user manager needs for the limits to have an effect.
const CONTROLLERS: [&str; 2] = ["cpu", "memory"];

/// The `oom_score_adj` of an agent's commands. An agent and `bwrap` run at 200, so at the memory limit the kernel stops
/// a command, such as a build, before the agent that started it.
const COMMAND_OOM_SCORE: u16 = 500;

/// The variable that names the file Bash reads before it runs a command.
pub const BASH_ENV: &str = "BASH_ENV";

/// The parts of the machine that a slice or a scope is limited to. A part that is not set has no limit of its own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shares {
    pub cpu: Option<CpuShare>,
    pub memory: Option<MemoryShare>,
}

impl Shares {
    /// Returns the shares that all agents have together.
    #[must_use]
    pub const fn of_machine(config: &DaemonConfig) -> Self {
        Self { cpu: Some(config.cpu_share), memory: Some(config.memory_share) }
    }

    /// Returns the shares of one archon's own scope.
    #[must_use]
    pub const fn of_archon(config: &ArchonConfig) -> Self {
        Self { cpu: config.cpu_share, memory: config.memory_share }
    }

    /// Returns the systemd properties of the shares that are set.
    fn properties(self) -> Result<Vec<String>> {
        let cpu = self.cpu.map(|share| online_cores().map(|cores| cpu_quota(share, cores))).transpose()?;
        Ok(self.memory.into_iter().flat_map(memory_properties).chain(cpu).collect())
    }

    /// Returns the properties that lift, from a running unit, the limits of the shares that are not set.
    fn lifted(self) -> impl Iterator<Item = &'static str> {
        let memory: &[&str] = match self.memory {
            Some(_) => &[],
            None => &["MemoryMax=infinity", "MemoryHigh=infinity", "MemorySwapMax=infinity"],
        };
        memory.iter().copied().chain(self.cpu.is_none().then_some("CPUQuota="))
    }
}

/// systemd takes each percentage of the installed memory.
fn memory_properties(share: MemoryShare) -> [String; 3] {
    let percent = share.get() * 100.0;
    [
        format!("MemoryMax={percent:.2}%"),
        format!("MemoryHigh={:.2}%", percent * MEMORY_HIGH_PART),
        "MemorySwapMax=0".to_owned(),
    ]
}

/// systemd counts 100% of `CPUQuota` as one core.
fn cpu_quota(share: CpuShare, cores: u32) -> String {
    format!("CPUQuota={:.2}%", share.get() * f64::from(cores) * 100.0)
}

/// Counts every online core. `available_parallelism` would instead follow the calling process's own quota and
/// affinity.
fn online_cores() -> Result<u32> {
    let stat = std::fs::read_to_string("/proc/stat")?;
    let listed = stat
        .lines()
        .filter(|line| line.strip_prefix("cpu").is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit())));
    u32::try_from(listed.count())
        .ok()
        .filter(|cores| *cores > 0)
        .ok_or_else(|| Error::Config("/proc/stat lists no CPU cores".to_owned()))
}

/// The agent that a scope holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent<'a> {
    /// A servitor or the aeon, by the name of its terminal.
    Terminal(&'a str),
    /// An archon, by its configured name.
    Archon(&'a str),
}

impl Agent<'_> {
    /// Returns a unit name for a new scope. A scope that has not ended blocks its name, so `started` tells two scopes
    /// of one agent apart.
    fn unit(self, started: u128) -> String {
        match self {
            Self::Terminal(name) => {
                let safe = name.replace(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'), "-");
                format!("egregore-agent.{safe}.{started:x}.scope")
            }
            // An archon name holds no `.`, so `archon_scopes` matches one archon only.
            Self::Archon(name) => format!("egregore-archon.{name}.{started:x}.scope"),
        }
    }

    /// systemd would otherwise describe a scope with its whole command line, which holds the prompt.
    fn description(self) -> String {
        match self {
            Self::Terminal(name) => format!("egregore agent {name}"),
            Self::Archon(name) => format!("egregore archon {name}"),
        }
    }
}

/// Returns the command, up to `--`, with which `systemd_run` starts `agent` in a scope of its own in `slice`, limited
/// to `shares` of the machine within the limits of the slice.
///
/// # Errors
///
/// Returns an error if the system clock is set before 1970, or if a CPU share is set and the cores cannot be counted.
pub fn scope_prefix(systemd_run: &Path, slice: &str, agent: Agent<'_>, shares: Shares) -> Result<Vec<String>> {
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| Error::Config(format!("the system clock is set before 1970: {err}")))?;
    let mut command = vec![systemd_run.display().to_string()];
    command.extend(["--user", "--scope", "--quiet", "--collect", "--slice", slice].map(str::to_owned));
    command.extend(["--unit".to_owned(), agent.unit(started.as_nanos())]);
    command.extend(["--description".to_owned(), agent.description()]);
    // systemd may expand `${NAME}` in a scope's command, which would change prompts and `sh -c` scripts.
    command.push("--expand-environment=no".to_owned());
    // Keep the scope running when the kernel stops one of its processes.
    let properties = iter::once("OOMPolicy=continue".to_owned()).chain(shares.properties()?);
    command.extend(properties.flat_map(|property| ["--property".to_owned(), property]));
    command.push("--".to_owned());
    Ok(command)
}

/// Whether this machine can limit the CPU and memory of agents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Limits {
    /// Agents start in scopes through this `systemd-run`.
    Available(PathBuf),
    /// Linux whose systemd user session cannot limit agents, and why.
    Unavailable(String),
    /// macOS, where agents have no limit.
    Unsupported,
}

/// Returns whether agents can be limited in `slice`, by starting a trial scope there. It sets no limit.
#[must_use]
pub fn probe(slice: &str) -> Limits {
    if cfg!(target_os = "macos") {
        return Limits::Unsupported;
    }
    match trial_scope(slice) {
        Ok(systemd_run) => Limits::Available(systemd_run),
        Err(Error::Config(reason)) => Limits::Unavailable(reason),
        Err(err) => Limits::Unavailable(err.to_string()),
    }
}

/// Returns `systemd-run` once it has started a scope in `slice`, in a user manager that has the [`CONTROLLERS`].
fn trial_scope(slice: &str) -> Result<PathBuf> {
    let found = |program| on_path(program).ok_or_else(|| Error::Config(format!("`{program}` is not on PATH")));
    let systemd_run = found("systemd-run")?;
    found("systemctl")?;
    let manager = systemctl(&["show", "--property=ControlGroup", "--value"])?;
    let controllers = format!("/sys/fs/cgroup{}/cgroup.controllers", manager.trim());
    let prefix = scope_prefix(&systemd_run, slice, Agent::Terminal("probe"), Shares::default())?;
    let listed = output_of(Command::new(&systemd_run).args(prefix.iter().skip(1)).args(["cat", &controllers]))?;
    match CONTROLLERS.iter().find(|needed| !listed.split_whitespace().any(|name| name == **needed)) {
        Some(missing) => Err(Error::Config(format!("the systemd user manager has no `{missing}` controller"))),
        None => Ok(systemd_run),
    }
}

/// Limits each running scope of archon `name` to `shares`, lifting the limit of a share that is not set.
///
/// # Errors
///
/// Returns [`Error::Config`] if `systemctl` fails for a scope that is still running.
pub fn limit_archon_scopes(name: &str, shares: Shares) -> Result<()> {
    let pattern = format!("egregore-archon.{name}.*.scope");
    let listed = systemctl(&["list-units", "--plain", "--no-legend", &pattern])?;
    for unit in listed.lines().filter_map(|line| line.split_whitespace().next()) {
        // A scope that ended after the listing has nothing left to limit.
        if let Err(err) = limit_unit(unit, shares)
            && systemctl(&["is-active", "--quiet", unit]).is_ok()
        {
            return Err(err);
        }
    }
    Ok(())
}

/// Limits everything in the slice or scope `unit` together to `shares` until the next reboot, lifting the limit of a
/// share that is not set. A slice need not run yet.
///
/// # Errors
///
/// Returns [`Error::Config`] if `systemctl` fails.
pub fn limit_unit(unit: &str, shares: Shares) -> Result<()> {
    let mut properties = shares.properties()?;
    properties.extend(shares.lifted().map(str::to_owned));
    let mut args = vec!["set-property", "--runtime", unit];
    args.extend(properties.iter().map(String::as_str));
    systemctl(&args).map(drop)
}

fn systemctl(args: &[&str]) -> Result<String> {
    output_of(Command::new("systemctl").arg("--user").args(args))
}

/// Runs `command` and returns its standard output, or an error that holds its standard error.
fn output_of(command: &mut Command) -> Result<String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command.output().map_err(|err| Error::Config(format!("cannot run `{program}`: {err}")))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(Error::Config(format!("`{program}` failed with {}: {}", output.status, said.trim())))
}

/// Returns whether this process runs in `slice`.
#[must_use]
pub fn runs_inside(slice: &str) -> bool {
    fs::read_to_string("/proc/self/cgroup").is_ok_and(|cgroups| cgroups.contains(&format!("/{slice}/")))
}

/// Writes the file that [`BASH_ENV`] names in an agent's environment and returns its path. Bash reads it before each
/// command the agent runs, which raises the command's `oom_score_adj`. The file sits below `state_dir`'s
/// `environments`, which every sandbox mounts, and it reads the file that `BASH_ENV` named in this process, if any.
/// Processes that inherited different values write different files, so none rewrites what another's agents read.
///
/// # Errors
///
/// Returns [`Error::Io`] if the file cannot be written.
pub fn install_bash_env(state_dir: &Path) -> Result<PathBuf> {
    write_bash_env(state_dir, env::var_os(BASH_ENV).filter(|named| !named.is_empty()).as_deref())
}

fn write_bash_env(state_dir: &Path, inherited: Option<&OsStr>) -> Result<PathBuf> {
    // A process that inherited a script of its own, such as a daemon restarted from an agent's terminal, gets a new
    // name, so no script reads itself.
    let name = inherited.map_or_else(
        || "bash_env.sh".to_owned(),
        |named| {
            let mut hasher = DefaultHasher::new();
            named.hash(&mut hasher);
            format!("bash_env.{:016x}.sh", hasher.finish())
        },
    );
    let path = state_dir.join("environments").join(name);
    let inherited = inherited.map(OsStr::to_string_lossy);
    write_if_changed(&path, &bash_env_script(inherited.as_deref()), None)?;
    Ok(path)
}

/// Returns a script that prints nothing and never lowers the score it starts with.
fn bash_env_script(inherited: Option<&str>) -> String {
    let mut script = format!(
        "# Written by egregore. Bash reads this before it runs an agent's command.\n\
         if [ -w /proc/self/oom_score_adj ] && read -r egregore_score < /proc/self/oom_score_adj \\\n    \
         && [ \"$egregore_score\" -lt {COMMAND_OOM_SCORE} ]; then\n    \
         echo {COMMAND_OOM_SCORE} 2>/dev/null > /proc/self/oom_score_adj\n\
         fi\n\
         unset egregore_score\n"
    );
    if let Some(named) = inherited {
        // Bash expands the value of `BASH_ENV`, so leave `$` unescaped.
        let quoted = named.replace('\\', "\\\\").replace('"', "\\\"");
        script.push_str(&format!("if [ -r \"{quoted}\" ]; then . \"{quoted}\"; fi\n"));
    }
    script
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use proptest::prelude::*;

    use egregore_config::share::{CpuShare, MemoryShare};

    use super::{BASH_ENV, Shares, bash_env_script, cpu_quota, memory_properties, write_bash_env};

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
        let ran = Command::new("bash")
            .args(["-c", "echo \"$FROM_OPERATOR $?\""])
            .env(BASH_ENV, &written)
            .output()
            .expect("bash");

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

    proptest! {
        #[test]
        fn memory_high_is_nine_tenths_of_memory_max_with_no_swap(share in MemoryShare::LEAST..=1.0) {
            // Execute
            let [max, high, swap] = memory_properties(MemoryShare::new(share).expect("in range"));

            // Assert
            prop_assert!((percent(&max) - share * 100.0).abs() <= 0.005, "{}", max);
            prop_assert!((percent(&high) - percent(&max) * 0.9).abs() <= 0.01, "{} {}", high, max);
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
}
