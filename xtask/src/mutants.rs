//! Mutation testing: runs cargo-mutants and hands its results to `.github/scripts/score_mutants.py`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::available_parallelism;

use clap::ValueEnum;
use serde_json::Value;

use crate::run_cap::{Machine, inside_slice, limit_slice};
use crate::runner::{Invocation, Result, Runner, read, run};

const POLICY: &str = ".cargo/mutants-policy.toml";
const NOTHING_TO_MUTATE: &str = "## Pull request mutation score: no mutable Rust changes";

const PLAIN_MUTANTS_REFUSAL: &str = "\
`cargo mutants` is disabled here.

Instead use:
  - `cargo xtask mutants`
  - `cargo xtask mutants-subsystem <subsystem>`";

/// A Cargo workspace of this repository. cargo-mutants reads one at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Workspace {
    /// The crates of the root `Cargo.toml`
    Egregore,
    /// The window, in `ui/`
    Ui,
}

impl Workspace {
    const fn holding(subsystem: &str) -> Self {
        if subsystem.eq_ignore_ascii_case("ui") { Self::Ui } else { Self::Egregore }
    }

    /// Returns the workspace's key in the policy's `[pr_max_mutants]`.
    const fn policy_key(self) -> &'static str {
        match self {
            Self::Egregore => "egregore",
            Self::Ui => "ui",
        }
    }

    const fn manifest(self) -> &'static str {
        match self {
            Self::Egregore => "Cargo.toml",
            Self::Ui => "ui/Cargo.toml",
        }
    }

    const fn results_dir(self) -> &'static str {
        match self {
            Self::Egregore => "mutants.out",
            Self::Ui => "ui/mutants.out",
        }
    }

    /// Returns the `git diff` arguments that keep to this workspace, with paths relative to it.
    const fn diff_scope(self) -> &'static [&'static str] {
        match self {
            Self::Egregore => &["--", ".", ":(exclude)ui"],
            Self::Ui => &["--relative=ui"],
        }
    }

    /// Names the `cargo-mutants` binary, since `cargo mutants` is an alias that refuses.
    fn cargo_mutants(self) -> Invocation {
        let mutants = Invocation::new("cargo-mutants", ["mutants"]);
        match self {
            Self::Egregore => mutants,
            Self::Ui => mutants.args(["--dir", "ui", "--output", "ui"]),
        }
    }
}

/// Fails with the commands to run in place of `cargo mutants`.
pub(crate) fn refuse_plain_mutants() -> Result<()> {
    Err(PLAIN_MUTANTS_REFUSAL.to_owned())
}

/// Runs the mutants in the diff between the merge base with `diff.base` and the working tree, and scores them. The score
/// goes to the `summary` file, or to stdout without one.
///
/// With `diff.shard`, runs only that part and does not score it. `score` scores the results of all shards together.
pub(crate) fn run_diff(
    runner: &dyn Runner,
    machine: Machine,
    diff: &DiffRun<'_>,
    summary: Option<&Path>,
    stdout: &mut dyn Write,
) -> Result<()> {
    let &DiffRun { workspace, base, shard } = diff;
    let (diff, count) = mutants_in_diff(runner, workspace, base)?;
    let mut planned =
        scorer("plan-pr").args(["--workspace", workspace.policy_key(), "--mutant-count", &count.to_string()]);
    if let Some(shard) = shard {
        planned = planned.args(["--shard", shard]);
    }
    let Some(plan) = Plan::parse(&read(runner, &planned)?)? else {
        return record(NOTHING_TO_MUTATE, summary, stdout);
    };
    let mut mutants = run_options(workspace, machine).arg("--in-diff").arg(&diff.0);
    if !plan.shard.is_empty() {
        mutants = mutants.args(shard_options(&plan.shard));
    }
    run_mutants(runner, machine, &mutants)?;
    if shard.is_some() {
        run(runner, &Invocation::new("python3", [".github/scripts/mutant_times.py", workspace.results_dir()]))?;
        return if plan.warning.is_empty() { Ok(()) } else { record(&plan.warning, summary, stdout) };
    }
    let score =
        scorer("score").args(["--mode", "pr", "--results-dir", workspace.results_dir(), "--warning", &plan.warning]);
    run(runner, &with_summary(score, summary))
}

/// Lists the jobs that together run the mutants of the diff with `base`, as a GitHub Actions matrix. The list goes to
/// stdout, and to the `github_output` file when there is one.
pub(crate) fn plan_shards(runner: &dyn Runner, base: &str, github_output: Option<&Path>) -> Result<()> {
    let mut plan = scorer("pr-shards");
    for &workspace in Workspace::value_variants() {
        let (_, count) = mutants_in_diff(runner, workspace, base)?;
        plan = plan.arg("--mutants").arg(format!("{}={count}", workspace.policy_key()));
    }
    if let Some(file) = github_output {
        plan = plan.arg("--github-output").arg(file);
    }
    run(runner, &plan)
}

/// Runs the mutants of every tracked package in `subsystem`, or one `shard` of them, such as `0/8`.
pub(crate) fn run_subsystem(runner: &dyn Runner, machine: Machine, subsystem: &str, shard: Option<&str>) -> Result<()> {
    let workspace = Workspace::holding(subsystem);
    let tracked = ["--subsystem", subsystem, "--manifest-path", workspace.manifest()];
    let packages = read(runner, &scorer("subsystem-packages").args(tracked))?;
    let mut mutants = run_options(workspace, machine).args(packages.split_whitespace());
    if let Some(shard) = shard {
        mutants = mutants.args(shard_options(shard));
    }
    run_mutants(runner, machine, &mutants)
}

/// Scores the results under `results_dir`, which holds one directory for each job that ran mutants.
pub(crate) fn score(runner: &dyn Runner, floors: Floors, results_dir: &Path, summary: Option<&Path>) -> Result<()> {
    let score = scorer("score").args(["--mode", floors.scorer_mode(), "--results-dir"]).arg(results_dir);
    run(runner, &with_summary(score, summary))
}

/// The mutants of a branch to run.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DiffRun<'a> {
    pub(crate) workspace: Workspace,
    pub(crate) base: &'a str,
    pub(crate) shard: Option<&'a str>,
}

/// Which floors a score is held to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Floors {
    /// Those of whole packages, for the weekly workflow
    Weekly,
    /// Those of changed lines, for a pull request
    Pr,
}

impl Floors {
    const fn scorer_mode(self) -> &'static str {
        match self {
            Self::Weekly => "weekly",
            Self::Pr => "pr",
        }
    }
}

/// How to run a diff that has mutants.
#[derive(Debug)]
struct Plan {
    /// The `--shard` value when the diff has more mutants than one runner's budget, or empty.
    shard: String,
    warning: String,
}

impl Plan {
    /// Reads what `score_mutants.py plan-pr` prints. Returns `None` when there is nothing to run.
    fn parse(json: &str) -> Result<Option<Self>> {
        let plan: Value =
            serde_json::from_str(json).map_err(|err| format!("cannot read the plan from score_mutants.py: {err}"))?;
        let missing = |key: &str| format!("the plan from score_mutants.py has no `{key}`");
        if !plan.get("run").and_then(Value::as_bool).ok_or_else(|| missing("run"))? {
            return Ok(None);
        }
        let text = |key: &str| plan.get(key).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| missing(key));
        Ok(Some(Self { shard: text("shard_arg")?, warning: text("capped_warning")? }))
    }
}

/// The diff cargo-mutants reads, removed when dropped.
struct DiffFile(PathBuf);

impl DiffFile {
    fn write(diff: &str) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let file = Self(std::env::temp_dir().join(format!("egregore-xtask-{}-{id}.diff", std::process::id())));
        fs::write(&file.0, diff).map_err(|err| format!("cannot write {}: {err}", file.0.display()))?;
        Ok(file)
    }
}

impl Drop for DiffFile {
    fn drop(&mut self) {
        drop(fs::remove_file(&self.0));
    }
}

/// Returns the diff of `workspace` with `base`, and how many mutants it has.
fn mutants_in_diff(runner: &dyn Runner, workspace: Workspace, base: &str) -> Result<(DiffFile, usize)> {
    let diff = DiffFile::write(&diff_against(runner, workspace, base)?)?;
    let count = count_mutants(runner, workspace, &diff)?;
    Ok((diff, count))
}

/// Diffs the merge base against the working tree, since cargo-mutants refuses a diff that differs from the source.
fn diff_against(runner: &dyn Runner, workspace: Workspace, base: &str) -> Result<String> {
    let merge_base = read(runner, &Invocation::new("git", ["merge-base", base, "HEAD"]))?;
    let diff = ["diff", "--no-color", "--no-ext-diff", "--src-prefix=a/", "--dst-prefix=b/", merge_base.trim()];
    read(runner, &Invocation::new("git", diff).args(workspace.diff_scope()))
}

fn count_mutants(runner: &dyn Runner, workspace: Workspace, diff: &DiffFile) -> Result<usize> {
    let listed = read(runner, &workspace.cargo_mutants().args(["--list", "--json", "--in-diff"]).arg(&diff.0))?;
    // cargo-mutants prints nothing, not `[]`, for a diff without Rust changes.
    if listed.trim().is_empty() {
        return Ok(0);
    }
    serde_json::from_str::<Vec<Value>>(&listed)
        .map(|mutants| mutants.len())
        .map_err(|err| format!("cannot read the mutants cargo-mutants listed: {err}"))
}

fn run_options(workspace: Workspace, machine: Machine) -> Invocation {
    workspace.cargo_mutants().args(build_options(workspace, machine)).arg("--cargo-arg=--locked")
}

/// Returns the `cargo-mutants` arguments that choose where mutants build.
const fn build_options(workspace: Workspace, machine: Machine) -> &'static [&'static str] {
    match (workspace, machine) {
        // Copies keep mutants out of the checkout that someone works in.
        (Workspace::Egregore, Machine::Shared) => &["--jobs", "2"],
        // A copy would leave behind the dependencies that the workflow restored to `target/`. Also, cargo-mutants
        // rewrites outward `path`s in a copy only under `[dependencies]`, `[replace]`, and `[patch]`, so a copy of
        // `ui/` cannot find its `[target]` path dependencies. `--in-place` excludes `--jobs`.
        (Workspace::Ui, _) | (_, Machine::CiRunner) => &["--in-place"],
    }
}

/// Spreads the mutants of each file over the shards, so that every shard samples the whole diff or subsystem.
const fn shard_options(shard: &str) -> [&str; 4] {
    ["--sharding", "round-robin", "--shard", shard]
}

/// Runs cargo-mutants and accepts the exit codes that leave results to score: 0 when every mutant was caught, 2 when
/// some were missed, and 3 when some timed out.
fn run_mutants(runner: &dyn Runner, machine: Machine, invocation: &Invocation) -> Result<()> {
    let code = match machine {
        Machine::Shared => {
            let cpus = available_parallelism().map_err(|err| format!("cannot count this machine's CPUs: {err}"))?;
            limit_slice(runner, cpus.get())?;
            runner.status(&inside_slice(invocation))?
        }
        Machine::CiRunner => runner.status(invocation)?,
    };
    match code {
        0 | 2 | 3 => Ok(()),
        code => Err(format!("`{invocation}` exited with {code}, so there is nothing to score")),
    }
}

fn scorer(command: &str) -> Invocation {
    Invocation::new("python3", [".github/scripts/score_mutants.py", command, "--policy", POLICY])
}

fn with_summary(score: Invocation, summary: Option<&Path>) -> Invocation {
    match summary {
        Some(file) => score.arg("--summary-file").arg(file),
        None => score,
    }
}

fn record(line: &str, summary: Option<&Path>, stdout: &mut dyn Write) -> Result<()> {
    let written = match summary {
        Some(file) => {
            fs::OpenOptions::new().append(true).create(true).open(file).and_then(|mut file| writeln!(file, "{line}"))
        }
        None => writeln!(stdout, "{line}"),
    };
    written.map_err(|err| format!("cannot write the mutation summary: {err}"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::{DiffFile, DiffRun, Floors, NOTHING_TO_MUTATE, Workspace, plan_shards, run_diff, run_subsystem, score};
    use crate::run_cap::Machine;
    use crate::runner::Result;
    use crate::runner::fake::FakeRunner;

    const LIST: &str = "cargo-mutants mutants --list";
    const RUN: &str = "cargo-mutants mutants --in-place --cargo-arg=--locked";
    const PLAN: &str = "python3 .github/scripts/score_mutants.py plan-pr";
    const SCORE: &str = "python3 .github/scripts/score_mutants.py score";
    const SKIP: &str = r#"{"run": false, "mutant_count": 0, "shard_arg": "", "capped_warning": ""}"#;
    const WHOLE: &str = r#"{"run": true, "mutant_count": 2, "shard_arg": "", "capped_warning": ""}"#;
    const CAPPED: &str = r#"{"run": true, "mutant_count": 900, "shard_arg": "0/2", "capped_warning": "sampling 0/2"}"#;

    fn planned(plan: &str) -> FakeRunner {
        FakeRunner::default()
            .answer("git merge-base", 0, "abc123\n")
            .answer("git diff", 0, "a diff")
            .answer(PLAN, 0, plan)
    }

    const WHOLE_DIFF: DiffRun<'_> = DiffRun { workspace: Workspace::Egregore, base: "origin/main", shard: None };

    fn mutate(runner: &FakeRunner, summary: Option<&Path>) -> (Result<()>, String) {
        let mut stdout = Vec::new();
        let outcome = run_diff(runner, Machine::CiRunner, &WHOLE_DIFF, summary, &mut stdout);
        (outcome, String::from_utf8(stdout).expect("utf-8"))
    }

    fn line_starting(runner: &FakeRunner, prefix: &str) -> Option<String> {
        runner.lines().into_iter().find(|line| line.starts_with(prefix))
    }

    #[test]
    fn a_diff_without_rust_changes_plans_zero_mutants_and_runs_none() {
        // Setup
        let runner = planned(SKIP).answer(LIST, 0, "");

        // Execute
        let (outcome, stdout) = mutate(&runner, None);

        // Assert
        assert_eq!(outcome, Ok(()));
        assert_eq!(stdout, format!("{NOTHING_TO_MUTATE}\n"));
        assert!(line_starting(&runner, PLAN).expect("a plan").ends_with("--mutant-count 0"));
        assert_eq!(line_starting(&runner, RUN), None);
    }

    #[test]
    fn a_skipped_run_is_appended_to_the_summary_file() {
        // Setup
        let summary = DiffFile::write("earlier\n").expect("summary file");
        let runner = planned(SKIP).answer(LIST, 0, "");

        // Execute
        let (outcome, stdout) = mutate(&runner, Some(&summary.0));

        // Assert
        assert_eq!((outcome, stdout.as_str()), (Ok(()), ""));
        assert_eq!(fs::read_to_string(&summary.0).expect("summary"), format!("earlier\n{NOTHING_TO_MUTATE}\n"));
    }

    #[test]
    fn the_diff_runs_from_the_merge_base_to_the_working_tree_and_its_mutants_are_scored() {
        // Setup
        let runner = planned(WHOLE).answer(LIST, 0, "[{}, {}]");

        // Execute
        let (outcome, _) = mutate(&runner, None);

        // Assert
        assert_eq!(outcome, Ok(()));
        let lines = runner.lines();
        let [merge_base, diff, _, plan, run, score] = lines.as_slice() else { panic!("six commands, got {lines:?}") };
        assert_eq!(merge_base, "git merge-base origin/main HEAD");
        assert_eq!(diff, "git diff --no-color --no-ext-diff --src-prefix=a/ --dst-prefix=b/ abc123 -- . :(exclude)ui");
        assert_eq!(plan, &format!("{PLAN} --policy .cargo/mutants-policy.toml --workspace egregore --mutant-count 2"));
        assert!(run.starts_with(&format!("{RUN} --in-diff ")) && !run.contains("--shard"), "{run}");
        assert_eq!(
            score,
            &format!("{SCORE} --policy .cargo/mutants-policy.toml --mode pr --results-dir mutants.out --warning \"\"")
        );
    }

    #[test]
    fn a_capped_plan_runs_one_shard_and_warns_in_the_summary() {
        // Setup
        let runner = planned(CAPPED).answer(LIST, 0, "[{}]");

        // Execute
        let (outcome, _) = mutate(&runner, Some(Path::new("/summary.md")));

        // Assert
        assert_eq!(outcome, Ok(()));
        assert!(line_starting(&runner, RUN).expect("a run").ends_with(" --sharding round-robin --shard 0/2"));
        let score = line_starting(&runner, SCORE).expect("a score");
        assert!(score.ends_with("--warning \"sampling 0/2\" --summary-file /summary.md"), "{score}");
    }

    #[test]
    fn one_shard_of_the_diff_runs_its_part_and_leaves_the_score_to_a_later_job() {
        // Setup
        let runner = planned(CAPPED).answer(LIST, 0, "[{}]").answer(RUN, 2, "");
        let shard = DiffRun { shard: Some("0/4"), ..WHOLE_DIFF };
        let mut stdout = Vec::new();

        // Execute
        let outcome = run_diff(&runner, Machine::CiRunner, &shard, None, &mut stdout);

        // Assert
        assert_eq!(outcome, Ok(()));
        assert!(line_starting(&runner, PLAN).expect("a plan").ends_with(" --shard 0/4"));
        assert!(line_starting(&runner, RUN).is_some());
        assert_eq!(line_starting(&runner, SCORE), None);
        assert_eq!(String::from_utf8(stdout).expect("utf-8"), "sampling 0/2\n");
    }

    #[test]
    fn the_shards_are_planned_from_the_mutant_count_of_each_workspace() {
        // Setup
        let runner = planned(WHOLE)
            .answer("cargo-mutants mutants --dir ui --output ui --list", 0, "[{}]")
            .answer(LIST, 0, "[{}, {}]");

        // Execute
        let outcome = plan_shards(&runner, "origin/main", Some(Path::new("/output")));

        // Assert
        assert_eq!(outcome, Ok(()));
        assert_eq!(
            line_starting(&runner, "python3").expect("a plan"),
            "python3 .github/scripts/score_mutants.py pr-shards --policy .cargo/mutants-policy.toml \
             --mutants egregore=2 --mutants ui=1 --github-output /output"
        );
    }

    #[test]
    fn missed_and_timed_out_mutants_are_scored_and_a_failed_baseline_is_not() {
        for (code, scored) in [(0, true), (2, true), (3, true), (4, false)] {
            // Setup
            let runner = planned(WHOLE).answer(LIST, 0, "[{}]").answer(RUN, code, "");

            // Execute
            let (outcome, _) = mutate(&runner, None);

            // Assert
            assert_eq!(outcome.is_ok(), scored, "exit {code}: {outcome:?}");
            assert_eq!(line_starting(&runner, SCORE).is_some(), scored, "exit {code}");
        }
    }

    #[test]
    fn a_score_below_the_floor_fails() {
        // Setup
        let runner = planned(WHOLE).answer(LIST, 0, "[{}]").answer(SCORE, 1, "");

        // Execute
        let (outcome, _) = mutate(&runner, None);

        // Assert
        assert!(outcome.expect_err("score fails").contains("exited with 1"));
    }

    #[test]
    fn a_plan_without_the_expected_keys_is_an_error() {
        // Setup
        let runner = planned(r#"{"run": true}"#);

        // Execute
        let (outcome, _) = mutate(&runner, None);

        // Assert
        assert!(outcome.expect_err("bad plan").contains("`shard_arg`"));
    }

    #[test]
    fn the_diff_file_is_removed_after_use() {
        // Setup
        let diff = DiffFile::write("a diff").expect("diff file");
        let path = diff.0.clone();
        let written = fs::read_to_string(&path).expect("diff");

        // Execute
        drop(diff);

        // Assert
        assert_eq!(written, "a diff");
        assert!(!path.exists());
    }

    #[test]
    fn a_subsystem_runs_the_packages_the_policy_tracks() {
        // Setup
        let runner = FakeRunner::default()
            .answer("python3 .github/scripts/score_mutants.py subsystem-packages", 0, "-p one -p two\n")
            .answer(RUN, 2, "");

        // Execute
        let outcome = run_subsystem(&runner, Machine::CiRunner, "Egregore", None);

        // Assert
        assert_eq!(outcome, Ok(()));
        assert_eq!(
            runner.lines(),
            [
                "python3 .github/scripts/score_mutants.py subsystem-packages --policy .cargo/mutants-policy.toml \
                 --subsystem Egregore --manifest-path Cargo.toml"
                    .to_owned(),
                format!("{RUN} -p one -p two"),
            ]
        );
    }

    #[test]
    fn the_window_is_diffed_mutated_and_scored_inside_its_own_workspace() {
        // Setup
        let runner = planned(WHOLE).answer("cargo-mutants mutants --dir ui --output ui --list", 0, "[{}, {}]");

        // Execute
        let window = DiffRun { workspace: Workspace::Ui, ..WHOLE_DIFF };
        let outcome = run_diff(&runner, Machine::CiRunner, &window, None, &mut Vec::new());

        // Assert
        assert_eq!(outcome, Ok(()));
        let lines = runner.lines();
        let [_, diff, _, plan, run, score] = lines.as_slice() else { panic!("six commands, got {lines:?}") };
        assert!(diff.ends_with(" abc123 --relative=ui"), "{diff}");
        assert!(plan.ends_with(" --workspace ui --mutant-count 2"), "{plan}");
        assert!(run.starts_with("cargo-mutants mutants --dir ui --output ui --in-place "), "{run}");
        assert!(score.contains(" --results-dir ui/mutants.out "), "{score}");
    }

    #[test]
    fn one_shard_of_the_window_runs_the_packages_of_its_workspace() {
        // Setup
        let runner = FakeRunner::default().answer(
            "python3 .github/scripts/score_mutants.py subsystem-packages",
            0,
            "-p terminal\n",
        );

        // Execute
        let outcome = run_subsystem(&runner, Machine::CiRunner, "Ui", Some("3/8"));

        // Assert
        assert_eq!(outcome, Ok(()));
        let lines = runner.lines();
        assert!(lines[0].ends_with(" --subsystem Ui --manifest-path ui/Cargo.toml"), "{lines:?}");
        assert!(
            lines[1].starts_with("cargo-mutants mutants --dir ui ")
                && lines[1].ends_with(" -p terminal --sharding round-robin --shard 3/8"),
            "{lines:?}"
        );
    }

    #[test]
    fn a_shared_machine_limits_the_slice_before_the_mutants_run_inside_it() {
        // Setup
        let runner = FakeRunner::default();
        let half_the_cpus = std::thread::available_parallelism().expect("CPU count").get() * 50;

        // Execute
        let outcome = run_subsystem(&runner, Machine::Shared, "Egregore", None);

        // Assert
        assert_eq!(outcome, Ok(()));
        assert_eq!(
            runner.lines()[1..],
            [
                format!(
                    "systemctl --user set-property --runtime egregore-mutants.slice MemoryMax=25% MemorySwapMax=0 \
                     CPUQuota={half_the_cpus}%"
                ),
                "TMPDIR=\"/var/tmp\" systemd-run --user --scope --quiet --collect --slice egregore-mutants.slice \
                 --property OOMPolicy=continue -- cargo-mutants mutants --jobs 2 --cargo-arg=--locked"
                    .to_owned(),
            ]
        );
    }

    #[test]
    fn no_mutant_runs_when_the_slice_cannot_be_limited() {
        // Setup
        let runner = FakeRunner::default().missing("systemctl");

        // Execute
        let outcome = run_subsystem(&runner, Machine::Shared, "Egregore", None);

        // Assert
        assert!(outcome.is_err());
        assert!(!runner.lines().iter().any(|line| line.contains("cargo-mutants")), "{:?}", runner.lines());
    }

    #[test]
    fn a_score_covers_the_whole_results_directory_under_the_floors_asked_for() {
        for (floors, mode) in [(Floors::Weekly, "weekly"), (Floors::Pr, "pr")] {
            // Setup
            let runner = FakeRunner::default();

            // Execute
            let outcome = score(&runner, floors, Path::new("/results"), Some(Path::new("/summary.md")));

            // Assert
            assert_eq!(outcome, Ok(()));
            assert_eq!(
                runner.lines(),
                [format!(
                    "{SCORE} --policy .cargo/mutants-policy.toml --mode {mode} --results-dir /results \
                     --summary-file /summary.md"
                )]
            );
        }
    }
}
