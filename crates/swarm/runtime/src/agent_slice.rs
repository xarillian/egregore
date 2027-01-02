//! The systemd slice that holds every agent the daemon starts: the CPU and memory limits of the slice and of an
//! archon's own scope, the command that starts an agent in a scope, the file that makes the kernel stop an agent's
//! build before the agent, the processes of each scope that the kernel stopped at a memory limit, how long the kernel
//! held each scope back for lack of memory, and how close the slice is to its own memory limit.

use std::cell::OnceCell;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::iter;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use egregore_config::share::{CpuShare, MemoryShare};
use egregore_config::{ArchonConfig, DaemonConfig};
use egregore_contracts::TerminalInfo;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::files::write_if_changed;

use crate::sandbox::on_path;
use crate::strata::meminfo::mem_total_mib;

/// The slice that every agent the daemon starts runs in.
pub const AGENTS_SLICE: &str = "egregore-agents.slice";

/// Lifts `MemoryHigh`. Above it, the kernel throttles the agents and stops no process, so memory that it cannot reclaim
/// would stall them without end.
///
/// `systemctl set-property` writes a percentage and an absolute value, `infinity` included, to two files, and the
/// percentage wins at the next `daemon-reload`. Earlier daemons set a percentage, so only another one replaces it. The
/// same holds for `MemoryMax`.
const NO_THROTTLE: &str = "MemoryHigh=100%";

/// The controllers that the systemd user manager needs for the limits to have an effect.
const CONTROLLERS: [&str; 2] = ["cpu", "memory"];

/// The `oom_score_adj` of an agent's commands. An agent and `bwrap` run at 200, so at the memory limit the kernel stops
/// a command, such as a build, before the agent that started it.
const COMMAND_OOM_SCORE: u16 = 500;

/// The variable that names the file Bash reads before it runs a command.
pub const BASH_ENV: &str = "BASH_ENV";

/// The variable that sets how many jobs one cargo command runs at once, unless the command names `--jobs`.
pub const CARGO_BUILD_JOBS: &str = "CARGO_BUILD_JOBS";

const MIB_PER_GIB: f64 = 1024.0;

/// Where Linux mounts the control groups.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

const MEMORY_CURRENT: &str = "memory.current";
const MEMORY_MAX: &str = "memory.max";
const MEMORY_STAT: &str = "memory.stat";
const MEMORY_EVENTS: &str = "memory.events";
/// Counts only what happened at the control group's own limit, and not at the limit of a scope inside it.
const MEMORY_EVENTS_LOCAL: &str = "memory.events.local";
const MEMORY_PRESSURE: &str = "memory.pressure";

/// What the unit name of every archon's scope starts with.
const ARCHON_UNIT: &str = "egregore-archon.";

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

    /// Returns the tighter share of each part. A part that is not set takes that of `slice`, because a scope never
    /// gets more than its slice.
    #[must_use]
    pub fn within(self, slice: Self) -> Self {
        Self { cpu: tighter(self.cpu, slice.cpu), memory: tighter(self.memory, slice.memory) }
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
            None => &["MemoryMax=100%", NO_THROTTLE, "MemorySwapMax=infinity"],
        };
        memory.iter().copied().chain(self.cpu.is_none().then_some("CPUQuota="))
    }
}

fn tighter<T: Copy + Into<f64>>(own: Option<T>, slice: Option<T>) -> Option<T> {
    match (own, slice) {
        (Some(own), Some(slice)) => Some(if own.into() <= slice.into() { own } else { slice }),
        (own, slice) => own.or(slice),
    }
}

/// The CPU cores and memory that shares of this machine come to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ScopeLimits {
    pub(crate) cores: f64,
    pub(crate) memory_gib: f64,
}

impl ScopeLimits {
    /// Returns what `shares` come to on this machine.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if a share is not set, or if the cores or the installed memory cannot be read.
    pub(crate) fn of(shares: Shares) -> Result<Self> {
        let unset = |key: &str| Error::Config(format!("no {key} is set for the agents"));
        let cpu = shares.cpu.ok_or_else(|| unset("cpu_share"))?;
        let memory = shares.memory.ok_or_else(|| unset("memory_share"))?;
        let installed = u32::try_from(mem_total_mib()?)
            .map_err(|err| Error::Config(format!("the installed memory is out of range: {err}")))?;
        Ok(Self {
            cores: cpu.get() * f64::from(online_cores()?),
            memory_gib: memory.get() * f64::from(installed) / MIB_PER_GIB,
        })
    }
}

/// systemd takes the percentage of the installed memory.
fn memory_properties(share: MemoryShare) -> [String; 3] {
    let percent = share.get() * 100.0;
    [format!("MemoryMax={percent:.2}%"), NO_THROTTLE.to_owned(), "MemorySwapMax=0".to_owned()]
}

/// systemd counts 100% of `CPUQuota` as one core.
fn cpu_quota(share: CpuShare, cores: u32) -> String {
    format!("CPUQuota={:.2}%", quota_percent(share, cores))
}

fn quota_percent(share: CpuShare, cores: u32) -> f64 {
    share.get() * f64::from(cores) * 100.0
}

/// Returns how many whole cores `share` of `cores` holds, and at least 1.
fn jobs_within(share: CpuShare, cores: u32) -> u32 {
    // Compare in hundredths of a percent, as `cpu_quota` writes them, so that 0.29 of 100 cores is 29 and not 28.
    let quota = (quota_percent(share, cores) * 100.0).round();
    (1..=cores).rev().find(|jobs| f64::from(*jobs) * 10_000.0 <= quota).unwrap_or(1)
}

/// Returns the number of build jobs for an agent that may use `share` of this machine's cores.
///
/// # Errors
///
/// Returns an error if the cores cannot be counted.
pub fn build_jobs(share: CpuShare) -> Result<u32> {
    Ok(jobs_within(share, online_cores()?))
}

/// Counts every online core. `available_parallelism` would instead follow the calling process's own quota and
/// affinity.
pub(crate) fn online_cores() -> Result<u32> {
    cores_in(&fs::read_to_string("/proc/stat")?)
}

/// Counts the `cpu<N>` lines of `/proc/stat`.
fn cores_in(stat: &str) -> Result<u32> {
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
    /// Returns what the unit name of each of this agent's scopes starts with.
    #[must_use]
    pub fn unit_prefix(self) -> String {
        match self {
            Self::Terminal(name) => {
                let safe = name.replace(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'), "-");
                format!("egregore-agent.{safe}.")
            }
            // An archon name holds no `.`, so `archon_scopes` matches one archon only.
            Self::Archon(name) => format!("{ARCHON_UNIT}{name}."),
        }
    }

    /// Returns whether the scope `unit` is one of this agent's.
    #[must_use]
    pub fn holds(self, unit: &str) -> bool {
        unit.starts_with(&self.unit_prefix())
    }

    /// Returns a unit name for a new scope. A scope that has not ended blocks its name, so `started` tells two scopes
    /// of one agent apart.
    fn unit(self, started: u128) -> String {
        format!("{}{started:x}.scope", self.unit_prefix())
    }

    /// systemd would otherwise describe a scope with its whole command line, which holds the prompt.
    fn description(self) -> String {
        match self {
            Self::Terminal(name) => format!("egregore agent {name}"),
            Self::Archon(name) => format!("egregore archon {name}"),
        }
    }
}

/// Returns the terminal whose agent runs in the scope `unit`, with its name.
#[must_use]
pub fn terminal_in<'a>(unit: &str, terminals: &'a [TerminalInfo]) -> Option<(&'a str, &'a TerminalInfo)> {
    let mut named = terminals.iter().filter_map(|terminal| Some((terminal.name.as_deref()?, terminal)));
    named.find(|(name, _)| Agent::Terminal(name).holds(unit))
}

/// Returns whether the scope `unit` holds an archon.
#[must_use]
pub fn holds_archon(unit: &str) -> bool {
    unit.starts_with(ARCHON_UNIT)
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
    let pattern = format!("{}*.scope", Agent::Archon(name).unit_prefix());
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

/// A scope of a slice and how many of its processes the kernel stopped because memory ran out, whether the scope, the
/// slice, or the machine ran out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoppedProcesses {
    pub unit: String,
    pub count: u64,
}

/// A scope of a slice and how long the kernel has held it back for lack of memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryStall {
    pub unit: String,
    /// Microseconds, since the scope started, in which every process of the scope that had work waited for memory.
    pub total_micros: u64,
}

/// One reading of a slice's memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SliceMemory {
    /// Bytes in use that the kernel cannot reclaim without swap.
    pub unreclaimable: u64,
    /// `MemoryMax` in bytes, or `None` for a slice without a limit.
    pub limit: Option<u64>,
    /// How often an allocation failed at the slice's own limit. The count restarts with the slice.
    pub oom: u64,
}

impl SliceMemory {
    /// The memory of a slice that does not run. A slice that starts after this reading counts `oom` from zero.
    pub const NOT_RUNNING: Self = Self { unreclaimable: 0, limit: None, oom: 0 };

    /// Returns whether the slice is at its memory limit: at least 90% of the limit is memory that the kernel cannot
    /// reclaim, or an allocation failed at the limit since the `previous` reading. A slice without a limit never is.
    #[must_use]
    pub fn is_at_limit(&self, previous: Option<&Self>) -> bool {
        // A stopped process frees its memory at once, so a reading between two peaks can be low.
        let failed_since = previous.is_some_and(|previous| self.oom > previous.oom);
        self.limit.is_some_and(|limit| failed_since || self.unreclaimable >= limit - limit / 10)
    }
}

/// The scopes of one slice. The control group of a slice keeps its path, so it is looked up only until the slice first
/// runs.
#[derive(Debug)]
pub struct SliceScopes {
    slice: String,
    cgroup: OnceCell<PathBuf>,
}

impl SliceScopes {
    #[must_use]
    pub fn new(slice: &str) -> Self {
        Self { slice: slice.to_owned(), cgroup: OnceCell::new() }
    }

    /// Returns each running scope of the slice that has had a process stopped. A slice that does not run has none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `systemctl` fails or a `memory.events` file has no readable `oom_kill` line, and
    /// [`Error::Io`] if the slice's control group cannot be read.
    pub fn stopped_processes(&self) -> Result<Vec<StoppedProcesses>> {
        self.cgroup()?.map_or_else(|| Ok(Vec::new()), stopped_in)
    }

    /// Returns how long each running scope of the slice was held back for lack of memory. A slice that does not run has
    /// none, and neither has a kernel that does not measure memory pressure.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `systemctl` fails or a `memory.pressure` file has no readable `full` total, and
    /// [`Error::Io`] if the slice's control group cannot be read.
    pub fn memory_stalls(&self) -> Result<Vec<MemoryStall>> {
        self.cgroup()?.map_or_else(|| Ok(Vec::new()), stalled_in)
    }

    /// Returns the memory of the slice now, or `None` when it does not run.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `systemctl` fails or a memory file of the slice lacks a readable value, and
    /// [`Error::Io`] if one cannot be read.
    pub fn memory(&self) -> Result<Option<SliceMemory>> {
        self.cgroup()?.map_or(Ok(None), memory_of)
    }

    fn cgroup(&self) -> Result<Option<&Path>> {
        if let Some(cgroup) = self.cgroup.get() {
            return Ok(Some(cgroup));
        }
        let group = systemctl(&["show", "--property=ControlGroup", "--value", &self.slice])?;
        let group = Some(group.trim()).filter(|group| !group.is_empty());
        Ok(group.map(|group| self.cgroup.get_or_init(|| PathBuf::from(format!("{CGROUP_ROOT}{group}"))).as_path()))
    }
}

/// Returns each scope under the control group `slice` whose `memory.events` counts a stopped process.
fn stopped_in(slice: &Path) -> Result<Vec<StoppedProcesses>> {
    let mut stopped = Vec::new();
    for (unit, events) in read_scopes(slice, MEMORY_EVENTS)? {
        let count = value_of(&events, "oom_kill", MEMORY_EVENTS)?;
        if count > 0 {
            stopped.push(StoppedProcesses { unit, count });
        }
    }
    Ok(stopped)
}

/// Returns each scope under the control group `slice` that has a `memory.pressure`, with the total of its `full` line.
fn stalled_in(slice: &Path) -> Result<Vec<MemoryStall>> {
    let scopes = read_scopes(slice, MEMORY_PRESSURE)?.into_iter();
    scopes.map(|(unit, pressure)| Ok(MemoryStall { unit, total_micros: full_total(&pressure)? })).collect()
}

/// Returns the microseconds at the end of the `full` line, such as `full avg10=0.00 avg60=0.00 avg300=0.00 total=0`.
fn full_total(pressure: &str) -> Result<u64> {
    pressure
        .lines()
        .find_map(|line| line.strip_prefix("full "))
        .and_then(|full| full.split_whitespace().find_map(|field| field.strip_prefix("total=")))
        .and_then(|total| total.parse().ok())
        .ok_or_else(|| Error::Config(format!("{MEMORY_PRESSURE} has no readable full total")))
}

/// Returns the unit name of each scope under the control group `slice` with the text of its `file`. A scope that has
/// ended, or that has no such file, is left out.
fn read_scopes(slice: &Path, file: &str) -> Result<Vec<(String, String)>> {
    let entries = match fs::read_dir(slice) {
        Ok(entries) => entries,
        Err(err) if ended(&err) => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };
    let mut scopes = Vec::new();
    for entry in entries {
        let entry = entry?;
        let unit = entry.file_name().to_string_lossy().into_owned();
        if !unit.ends_with(".scope") {
            continue;
        }
        if let Some(text) = read_unless_ended(&entry.path().join(file))? {
            scopes.push((unit, text));
        }
    }
    Ok(scopes)
}

/// Returns the memory of the control group `slice`, or `None` once it has ended.
fn memory_of(slice: &Path) -> Result<Option<SliceMemory>> {
    let read = |file: &str| read_unless_ended(&slice.join(file));
    let (Some(current), Some(max), Some(stat), Some(events)) =
        (read(MEMORY_CURRENT)?, read(MEMORY_MAX)?, read(MEMORY_STAT)?, read(MEMORY_EVENTS_LOCAL)?)
    else {
        return Ok(None);
    };
    let reclaimable = ["active_file", "inactive_file", "slab_reclaimable"]
        .into_iter()
        .try_fold(0_u64, |sum, key| Ok::<_, Error>(sum.saturating_add(value_of(&stat, key, MEMORY_STAT)?)))?;
    let limit = match max.trim() {
        "max" => None,
        bytes => Some(parsed(bytes, MEMORY_MAX)?),
    };
    Ok(Some(SliceMemory {
        unreclaimable: parsed(&current, MEMORY_CURRENT)?.saturating_sub(reclaimable),
        limit,
        oom: value_of(&events, "oom", MEMORY_EVENTS_LOCAL)?,
    }))
}

/// Returns the text of a control group's file, or `None` once the control group has ended.
fn read_unless_ended(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if ended(&err) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Returns whether `err` says that a control group ended after it was listed.
fn ended(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::NotFound || err.raw_os_error() == Some(rustix::io::Errno::NODEV.raw_os_error())
}

/// Returns the value on the `key` line of `text`, which the control group's `file` holds.
fn value_of(text: &str, key: &str, file: &str) -> Result<u64> {
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .find_map(|(name, value)| (name == key).then_some(value))
        .and_then(|value| value.trim().parse().ok())
        .ok_or_else(|| Error::Config(format!("{file} has no readable {key} line")))
}

fn parsed(bytes: &str, file: &str) -> Result<u64> {
    bytes.trim().parse().map_err(|err| Error::Config(format!("{file} holds no number of bytes: {err}")))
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
mod tests;
