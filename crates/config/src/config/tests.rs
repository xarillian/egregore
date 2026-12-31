use std::fs;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use super::{
    AutoMergeMode, CiConfig, ClassifierBackendKind, DEFAULT_LINEAR_CLAIMED_STATE, DEFAULT_LINEAR_CLOSED_STATE,
    DEFAULT_LINEAR_NOT_READY_STATE, DEFAULT_LINEAR_READY_STATE, DEFAULT_LINEAR_TRIAGE_STATE, DEFAULT_SIZE_EXCLUDE,
    DEFAULT_SPEC_DIR, ForgeKind, IssueResult, LintFallback, LintResult, LintRun, LintThresholds, ManifestDefaults,
    MergeMethod, ProjectConfig, ReviewResult, ReviewRuns, Reviewer, SnagTarget, SpecApproval, SpecConfig, Threshold,
    TrackerKind,
};
use crate::archon_files::{ArchonFiles, MachineText};
use crate::error::Error;
use crate::labels::Priority;
use crate::machine::DaemonConfig;
use crate::migration::ConfigFile;
use crate::queue::QueueFilter;
use crate::schema::{Source, checkout_fields, explain};
use crate::stage::{FinishedIssues, Stage};
use egregore_contracts::RepoId;

#[test]
fn a_project_names_its_priority_and_duplicate_labels() {
    // Setup
    let toml = "[labels]\nduplicate = \"already-solved\"\npriority = [\"urgent\", \" soon \", \"later\"]\n";

    // Execute
    let config = ProjectConfig::parse(toml).expect("labels");

    // Assert
    assert_eq!(config.labels.duplicate(), "already-solved");
    assert_eq!(config.labels.priority(Priority::Position(0)), Some("urgent"));
    assert_eq!(config.labels.from_name("later"), Some(Priority::Position(2)));
    assert_eq!(config.labels.from_labels(["later", "urgent"]), Priority::Position(0));
}

#[test]
fn a_priority_list_is_refused_when_empty_blank_or_with_a_name_used_twice() {
    for (labels, named) in [
        ("priority = []", "at least one value"),
        ("priority = [\"urgent\", \" \"]", "must not be blank"),
        ("priority = [\"urgent\", \" urgent \"]", "`urgent` is named twice"),
        ("duplicate = \"later\"\npriority = [\"soon\", \"later\"]", "`later` is named twice"),
        ("duplicate = \"p0\"", "`p0` is named twice"),
    ] {
        // Execute
        let refused = ProjectConfig::parse(&format!("[labels]\n{labels}\n")).expect_err(labels).to_string();

        // Assert
        assert!(refused.contains(named), "{refused}");
    }
}

const ON_LINEAR: &str = "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n";

#[test]
fn a_project_on_linear_takes_linears_priorities_and_may_set_no_list() {
    // Setup
    let set = format!("{ON_LINEAR}[labels]\npriority = [\"urgent\"]\n");
    let duplicate = format!("{ON_LINEAR}[labels]\nduplicate = \"High\"\n");

    // Execute
    let refused = ProjectConfig::parse(&set).expect_err("a list on Linear").to_string();
    let named = ProjectConfig::parse(&duplicate).expect("a Linear priority is not a label").labels;

    // Assert
    assert!(refused.contains("labels.priority") && refused.contains("Urgent, High, Medium, Low"), "{refused}");
    assert_eq!(named.priorities(), ["Urgent", "High", "Medium", "Low"]);
    assert_eq!(named.duplicate(), "High");
}

/// Returns the names that `manifest` gives its repair and improvement snags in the project's own list.
fn snag_names(manifest: &str) -> [Option<String>; 2] {
    let config = ProjectConfig::parse(manifest).expect("manifest");
    let priorities = config.snags.priorities;
    [priorities.repair, priorities.improvement].map(|priority| config.labels.priority(priority).map(str::to_owned))
}

#[test]
fn snags_default_to_the_second_and_third_priority_or_the_last_of_a_shorter_list() {
    for (list, expected) in [
        ("[\"a\"]", ["a", "a"]),
        ("[\"a\", \"b\"]", ["b", "b"]),
        ("[\"a\", \"b\", \"c\"]", ["b", "c"]),
        ("[\"a\", \"b\", \"c\", \"d\", \"e\"]", ["b", "c"]),
    ] {
        // Execute
        let names = snag_names(&format!("[labels]\npriority = {list}\n"));

        // Assert
        assert_eq!(names, expected.map(|name| Some(name.to_owned())), "{list}");
    }
    assert_eq!(snag_names(ON_LINEAR), ["High", "Medium"].map(|name| Some(name.to_owned())));
}

#[test]
fn a_snag_priority_is_a_name_in_the_projects_list_and_no_other() {
    // Setup
    let labels = "[labels]\npriority = [\"urgent\", \"soon\", \"later\"]\n";

    // Execute
    let named =
        snag_names(&format!("{labels}[snags]\nrepair_priority = \"urgent\"\nimprovement_priority = \" soon \"\n"));
    let refused = ProjectConfig::parse(&format!("{labels}[snags]\nrepair_priority = \"p1\"\n"));

    // Assert
    assert_eq!(named, ["urgent", "soon"].map(|name| Some(name.to_owned())));
    let refused = refused.expect_err("a name outside the list").to_string();
    assert!(refused.contains("snags.repair_priority `p1` is not one of urgent, soon, later"), "{refused}");
}

#[test]
fn a_snag_for_linear_takes_linears_names_first_and_then_the_projects() {
    // Setup
    let snags = "[labels]\npriority = [\"soon\", \"Urgent\"]\n[snags]\ntarget = \"linear\"\nteam_key = \"OPS\"\n";
    let repair = |name: &str| ProjectConfig::parse(&format!("{snags}repair_priority = \"{name}\"\n"));

    // Execute
    let [linears, own] = ["Urgent", "soon"].map(|name| repair(name).expect(name).snags.priorities);
    let unknown = repair("p1").expect_err("unknown").to_string();

    // Assert
    assert_eq!(linears.repair, Priority::Position(0));
    assert_eq!(own.repair, Priority::Position(0));
    assert_eq!(own.improvement, Priority::Position(2), "the default counts in Linear's list");
    assert!(unknown.contains("is not one of Urgent, High, Medium, Low, soon"), "{unknown}");
}

#[test]
fn the_highest_priority_gets_the_thorough_review_unless_the_manifest_names_others() {
    // Setup
    let renamed = "[labels]\npriority = [\"urgent\", \"p0\"]\n";

    // Execute
    let [own, linear] = [renamed, ON_LINEAR].map(|manifest| ProjectConfig::parse(manifest).expect("manifest").review);

    // Assert
    let thorough = ["/simplify", "/code-review xhigh"];
    assert_eq!(own.effective_passes("claude", Some("urgent"), &[]), thorough);
    assert_eq!(own.effective_passes("claude", Some("p0"), &[]), ["/simplify", "/code-review medium"]);
    assert_eq!(linear.effective_passes("claude", Some("Urgent"), &[]), thorough);
}

#[test]
fn github_holds_a_review_stage_but_no_ready_stage_so_it_triages_queued_issues() {
    assert!(TrackerKind::GitHub.holds(Stage::InReview));
    assert!(!TrackerKind::GitHub.holds(Stage::Ready));
    assert_eq!(TrackerKind::GitHub.queue_stage(), Stage::Triage);
    for tracker in [TrackerKind::GitLab, TrackerKind::Linear] {
        assert!(!tracker.holds(Stage::InReview));
        assert_eq!(tracker.queue_stage(), Stage::Ready);
    }
}

#[test]
fn parses_gitlab_forge_and_tracker_configuration() {
    let toml = r#"
[forge]
kind = "gitlab"
host = "https://gitlab.example.com/"

[tracker]
kind = "gitlab"
"#;
    let config = ProjectConfig::parse(toml).expect("valid gitlab config");
    assert_eq!(config.forge.kind, ForgeKind::GitLab);
    assert_eq!(config.forge.effective_gitlab_api_base(), "https://gitlab.example.com/api/v4");
    assert_eq!(config.tracker.kind, TrackerKind::GitLab);
    assert!(ProjectConfig::parse("[forge]\nhost = \"  \"").is_err());
}

#[test]
fn issue_keys_are_unique_only_on_linear_or_when_one_github_or_forgejo_numbers_issues_and_pull_requests() {
    use ForgeKind as F;
    use TrackerKind as T;
    // Setup
    let trackers = [T::GitHub, T::GitLab, T::Linear, T::Forgejo];
    let forges = [F::GitHub, F::GitLab, F::Forgejo];
    let pairs = trackers.into_iter().flat_map(|tracker| forges.map(|forge| (tracker, forge)));
    let mut config = ProjectConfig::parse("").expect("defaults");

    // Execute
    let unique: Vec<_> = pairs
        .filter(|&(tracker, forge)| {
            (config.tracker.kind, config.forge.kind) = (tracker, forge);
            config.has_unique_issue_keys()
        })
        .collect();

    // Assert
    let expected = [
        (T::GitHub, F::GitHub),
        (T::Linear, F::GitHub),
        (T::Linear, F::GitLab),
        (T::Linear, F::Forgejo),
        (T::Forgejo, F::Forgejo),
    ];
    assert_eq!(unique, expected);
}

#[test]
fn parses_linear_and_harness_configuration() {
    let toml = r#"
default_branch = "master"
verify_cmd = ["cargo", "xtask"]
review_rules_cmd = ["cargo", "xtask", "review-rules"]

[tracker]
kind = "linear"
team_key = "ENG"
triage_state = "Triage"
ready_state = "Ready for Agent"

[classifier]
backend = "harness"
model = "claude-sonnet"
command = ["claude", "-p", "--output-format", "json"]
samples = 5

[review]
max_diff_lines = 400
thresholds = [{ at_least = 0.85, result = "pass" }, { at_least = 0.5, result = "fix" }, { at_least = 0, result = "hold" }]
auto_merge = "squash"

[worktree]
shared_target_dir = false
"#;

    let config = ProjectConfig::parse(toml).expect("valid config parses");
    assert_eq!(config.default_branch, "master");
    assert_eq!(config.tracker.kind, TrackerKind::Linear);
    assert_eq!(config.tracker.team_key.as_deref(), Some("ENG"));
    assert_eq!(config.tracker.states.triage, "Triage");
    assert_eq!(config.tracker.states.ready, "Ready for Agent");
    assert_eq!(config.tracker.states.claimed, "In Progress");
    assert_eq!(config.classifier.backend, ClassifierBackendKind::Harness);
    assert_eq!(config.classifier.samples.get(), 5);
    assert_eq!(config.review.max_diff_lines, NonZeroUsize::new(400));
    let judged = [0.85, 0.5, 0.49].map(|confidence| config.review.thresholds.judge(confidence));
    assert_eq!(judged, [ReviewResult::Pass, ReviewResult::Fix, ReviewResult::Hold]);
    assert_eq!(config.review.auto_merge, AutoMergeMode::Squash);
    assert!(!config.worktree.shared_target_dir);
}

#[test]
fn defaults_populate_github_and_jev() {
    let config = ProjectConfig::parse("").expect("empty config uses defaults");
    assert_eq!(config.default_branch, "main");
    assert_eq!(config.tracker.kind, TrackerKind::GitHub);
    assert_eq!(config.classifier.backend, ClassifierBackendKind::Jev);
    assert_eq!(config.classifier.model, "jev-1.14.0");
    assert_eq!(config.review.max_diff_lines, NonZeroUsize::new(500));
    assert_eq!(config.review.auto_merge, AutoMergeMode::Off);
    assert!(config.worktree.shared_target_dir);
}

#[test]
fn a_worktree_teardown_command_is_kept_and_an_empty_one_is_refused() {
    // Execute
    let declared =
        ProjectConfig::parse("[worktree]\nteardown_cmd = [\"docker\", \"compose\", \"down\"]").expect("loads");
    let unset = ProjectConfig::parse("[worktree]\nshared_target_dir = false").expect("loads");
    let empty = ProjectConfig::parse("[worktree]\nteardown_cmd = []").expect_err("empty command");

    // Assert
    assert_eq!(
        declared.worktree.teardown_cmd,
        Some(vec!["docker".to_owned(), "compose".to_owned(), "down".to_owned()])
    );
    assert_eq!(unset.worktree.teardown_cmd, None);
    assert!(empty.to_string().contains("worktree.teardown_cmd must be a non-empty command array"), "{empty}");
}

#[test]
fn zero_max_diff_lines_turns_the_size_limit_off() {
    let config = ProjectConfig::parse("[review]\nmax_diff_lines = 0").expect("zero loads");

    assert_eq!(config.review.max_diff_lines, None);
}

#[test]
fn review_table_without_max_diff_lines_keeps_the_default_limit() {
    let config = ProjectConfig::parse("[review]\nauto_merge = \"squash\"").expect("no max_diff_lines");

    assert_eq!(config.review.max_diff_lines, NonZeroUsize::new(500));
}

#[test]
fn max_diff_lines_outside_usize_fails_naming_the_key() {
    for value in ["-1", "99999999999999999999"] {
        let err = ProjectConfig::parse(&format!("[review]\nmax_diff_lines = {value}")).expect_err(value);

        assert!(err.to_string().contains("review.max_diff_lines"), "{value}: {err}");
    }
}

#[test]
fn size_exclude_defaults_to_tests_and_docs_and_a_listed_value_replaces_it() {
    let silent = ProjectConfig::parse("[review]\nmax_diff_lines = 1500").expect("no size_exclude");
    let custom = ProjectConfig::parse("[review]\nsize_exclude = [\"vendor/\"]").expect("custom size_exclude");
    let empty = ProjectConfig::parse("[review]\nsize_exclude = []").expect("empty size_exclude");

    assert_eq!(silent.review.size_exclude, DEFAULT_SIZE_EXCLUDE);
    assert_eq!(ProjectConfig::parse("").expect("empty manifest").review.size_exclude, DEFAULT_SIZE_EXCLUDE);
    assert_eq!(custom.review.size_exclude, ["vendor/"]);
    assert!(empty.review.size_exclude.is_empty());
}

#[test]
fn auto_merge_off_merges_nothing_and_each_other_mode_merges_by_its_own_method() {
    let methods = [AutoMergeMode::Off, AutoMergeMode::Merge, AutoMergeMode::Squash, AutoMergeMode::Rebase]
        .map(|mode| mode.merge_method().map(MergeMethod::as_str));

    assert_eq!(methods, [None, Some("merge"), Some("squash"), Some("rebase")]);
}

#[test]
fn classifier_records_whether_the_manifest_named_a_backend() {
    let named = ProjectConfig::parse("[classifier]\nbackend = \"jev\"").expect("named backend");
    let model_only = ProjectConfig::parse("[classifier]\nmodel = \"jev-2.0.0\"").expect("model only");
    let silent = ProjectConfig::parse("").expect("empty manifest");

    assert!(named.classifier.explicit_backend);
    assert!(!model_only.classifier.explicit_backend);
    assert!(!silent.classifier.explicit_backend);
}

#[test]
fn rejects_a_missing_linear_team_and_zero_bounds() {
    assert!(ProjectConfig::parse("default_branch = \"  \"").is_err());
    assert!(ProjectConfig::parse("[tracker]\nkind = \"linear\"").is_err());
    assert!(ProjectConfig::parse("[classifier]\nsamples = 0").is_err());
    assert!(ProjectConfig::parse("review_rules_cmd = []").is_err());
}

#[test]
fn thresholds_default_to_passing_at_0_8_and_below_it_a_lint_fails_an_issue_fails_and_a_change_is_held() {
    // Setup
    let config = ProjectConfig::parse("").expect("empty manifest");

    // Execute
    let lints = [0.8, 0.79].map(|confidence| config.lint.thresholds.judge(confidence));
    let issues = [0.8, 0.79].map(|confidence| config.triage.thresholds.judge(confidence));
    let changes = [0.8, 0.79].map(|confidence| config.review.thresholds.judge(confidence));

    // Assert
    assert_eq!(lints, [LintResult::Pass, LintResult::Fail]);
    assert_eq!(issues, [IssueResult::Pass, IssueResult::Fail]);
    assert_eq!(changes, [ReviewResult::Pass, ReviewResult::Hold]);
}

#[test]
fn a_confidence_under_the_lowest_passing_one_names_it_as_the_floor_and_any_other_names_none() {
    // Setup
    let list = |entries: &[(f64, LintResult)]| {
        LintThresholds::new(entries.iter().map(|&(at_least, result)| Threshold { at_least, result }).collect())
            .expect("valid list")
    };
    let passes_from_the_top = list(&[(0.8, LintResult::Pass), (0.0, LintResult::Fail)]);
    let refuses_above_a_pass = list(&[(0.9, LintResult::Hold), (0.5, LintResult::Pass), (0.0, LintResult::Fail)]);
    let never_passes = list(&[(0.0, LintResult::Warn)]);

    // Execute
    let floors = [0.79, 0.8, 0.95].map(|confidence| passes_from_the_top.unmet_floor(confidence));
    let refused = [0.49, 0.95].map(|confidence| refuses_above_a_pass.unmet_floor(confidence));

    // Assert
    assert_eq!(floors, [Some(0.8), None, None]);
    assert_eq!(refused, [Some(0.5), None]);
    assert_eq!(never_passes.unmet_floor(0.3), None);
}

#[test]
fn issue_triage_reads_its_own_thresholds_and_not_those_of_review_triage() {
    // Setup
    let review = "[review]\nthresholds = [{ at_least = 0, result = \"fix\" }]\n";
    let triage = "[triage]\nthresholds = [{ at_least = 0.6, result = \"ask\" }, { at_least = 0, result = \"fail\" }]\n";

    // Execute
    let review_only = ProjectConfig::parse(review).expect("review only");
    let both = ProjectConfig::parse(&format!("{review}{triage}")).expect("both tables");

    // Assert
    assert_eq!([0.8, 0.6].map(|c| review_only.triage.thresholds.judge(c)), [IssueResult::Pass, IssueResult::Fail]);
    assert_eq!([0.8, 0.59].map(|c| both.triage.thresholds.judge(c)), [IssueResult::Ask, IssueResult::Fail]);
    assert_eq!(both.review.thresholds.judge(1.0), ReviewResult::Fix);
}

#[test]
fn every_lint_key_reads_from_its_own_table() {
    // Setup
    let manifest = "[lint]\nthresholds = [{ at_least = 0.9, result = \"pass\" }, { at_least = 0.5, result = \"warn\" }, \
                    { at_least = 0.2, result = \"hold\" }, { at_least = 0, result = \"fail\" }]\n\
                    exclude = [\"docs/\"]\nrun = \"ci\"\nbackend = \"harness\"\nmodel = \"claude-x\"\n\
                    command = [\"claude\", \"-p\"]\nsamples = 2\n";

    // Execute
    let config = ProjectConfig::parse(manifest).expect("lint table");
    let judged = [0.9, 0.5, 0.2, 0.19].map(|confidence| config.lint.thresholds.judge(confidence));
    let judge = config.lint.judge(&config.classifier);

    // Assert
    assert_eq!(judged, [LintResult::Pass, LintResult::Warn, LintResult::Hold, LintResult::Fail]);
    assert_eq!(config.lint.exclude, ["docs/"]);
    assert_eq!(config.lint.run, LintRun::Ci);
    assert_eq!(judge.backend, ClassifierBackendKind::Harness);
    assert_eq!((judge.model.as_str(), judge.samples.get()), ("claude-x", 2));
    assert_eq!(config.classifier.backend, ClassifierBackendKind::Jev);
}

#[test]
fn lints_without_a_backend_use_the_classifier() {
    let config = ProjectConfig::parse("[classifier]\nbackend = \"local\"\n[lint]\nrun = \"before\"").expect("manifest");

    assert_eq!(config.lint.judge(&config.classifier), &config.classifier);
    assert_eq!(ProjectConfig::parse("").expect("empty").lint.run, LintRun::Both);
}

#[test]
fn lint_judge_keys_without_a_backend_are_refused() {
    for key in ["model = \"jev-2\"", "command = [\"claude\"]", "samples = 2"] {
        let refused = ProjectConfig::parse(&format!("[lint]\n{key}")).expect_err("no backend").to_string();

        assert!(refused.contains("need lint.backend"), "{key}: {refused}");
    }
}

#[test]
fn threshold_lists_that_leave_a_confidence_without_one_result_are_refused() {
    let entry = |at_least: &str| format!("{{ at_least = {at_least}, result = \"pass\" }}");
    let refused = [
        (Vec::new(), "must not be empty"),
        (vec![entry("0.5")], "must end at at_least = 0"),
        (vec![entry("1.5"), entry("0")], "from 0 to 1"),
        (vec![entry("-0.1")], "from 0 to 1"),
        (vec![entry("0.5"), entry("0.5"), entry("0")], "from the highest down"),
        (vec![entry("0"), entry("0.5")], "from the highest down"),
    ];

    for (entries, problem) in refused {
        for table in ["lint", "triage", "review"] {
            let manifest = format!("[{table}]\nthresholds = [{}]", entries.join(", "));
            let message = ProjectConfig::parse(&manifest).expect_err(&manifest).to_string();

            assert!(message.contains(problem), "{manifest}: {message}");
        }
    }
    assert!(ProjectConfig::parse("[lint]\nfloor = 0.9").is_err());
}

#[test]
fn lint_fallback_defaults_to_none_and_reads_local() {
    let silent = ProjectConfig::parse("[lint]\nrun = \"both\"").expect("lint table");
    let local = ProjectConfig::parse("[lint]\nfallback = \"local\"").expect("local fallback");

    assert_eq!(ProjectConfig::parse("").expect("empty").lint.fallback, LintFallback::None);
    assert_eq!(silent.lint.fallback, LintFallback::None);
    assert_eq!(local.lint.fallback, LintFallback::Local);
}

proptest::proptest! {
    #[test]
    fn a_valid_threshold_list_gives_every_confidence_the_result_of_the_highest_threshold_it_reaches(
        mut above in proptest::collection::btree_set(1u32..=1000, 0..5),
        results in proptest::collection::vec(0usize..4, 6),
        confidence in 0.0f64..=1.0,
    ) {
        // Setup
        above.insert(0);
        let result = |index: usize| [LintResult::Pass, LintResult::Warn, LintResult::Hold, LintResult::Fail][results[index]];
        let listed: Vec<Threshold<LintResult>> = above
            .iter()
            .rev()
            .enumerate()
            .map(|(index, permille)| Threshold { at_least: f64::from(*permille) / 1000.0, result: result(index) })
            .collect();
        let reached: Vec<LintResult> = listed.iter().filter(|t| confidence >= t.at_least).map(|t| t.result).collect();

        // Execute
        let thresholds = LintThresholds::new(listed.clone()).expect("valid list");

        // Assert
        proptest::prop_assert_eq!(Some(&thresholds.judge(confidence)), reached.first());
        proptest::prop_assert_eq!(Vec::from(thresholds), listed);
    }
}

#[test]
fn unknown_lint_fallback_is_a_config_error() {
    let result = ProjectConfig::parse("[lint]\nfallback = \"jev\"");

    let Err(Error::Config(message)) = result else { panic!("expected a config error, got {result:?}") };
    assert!(message.contains("unknown variant `jev`"), "{message}");
}

#[test]
fn triage_environment_defaults_to_triage_and_accepts_a_named_environment() {
    assert_eq!(ProjectConfig::parse("").expect("empty manifest").triage.environment, "Triage");
    let named = ProjectConfig::parse("[triage]\nenvironment = \"Classifier Keys\"").expect("named environment");
    assert_eq!(named.triage.environment, "Classifier Keys");
}

#[test]
fn a_failing_issue_verdict_moves_and_comments_unless_the_manifest_says_otherwise() {
    use super::TriageOnFail;
    let on_fail = |manifest: &str| ProjectConfig::parse(manifest).expect("manifest").triage.on_fail;

    assert_eq!(on_fail(""), TriageOnFail::MoveAndComment);
    assert_eq!(on_fail("[triage]\nenvironment = \"Keys\""), TriageOnFail::MoveAndComment);
    assert_eq!(on_fail("[triage]\non_fail = \"move_and_comment\""), TriageOnFail::MoveAndComment);
    assert_eq!(on_fail("[triage]\non_fail = \"move\""), TriageOnFail::Move);
    assert_eq!(on_fail("[triage]\non_fail = \"comment\""), TriageOnFail::Comment);
    assert_eq!(on_fail("[triage]\non_fail = \"none\""), TriageOnFail::Nothing);
}

#[test]
fn an_unknown_on_fail_value_is_refused_naming_the_accepted_ones() {
    let err = ProjectConfig::parse("[triage]\non_fail = \"send_back\"").expect_err("unknown value");

    let message = err.to_string();
    assert!(["move_and_comment", "comment", "none"].iter().all(|name| message.contains(name)), "{message}");
}

#[test]
fn triage_environment_rejects_empty_names_and_yaml_syntax() {
    assert!(ProjectConfig::parse("[triage]\nenvironment = \" \"").is_err());
    assert!(ProjectConfig::parse("[triage]\nenvironment = \"Triage\\n  injected: true\"").is_err());
    assert!(ProjectConfig::parse("[triage]\nenvironment = \"a: b\"").is_err());
}

#[test]
fn the_spec_stage_stays_off_unless_the_manifest_enables_it() {
    // Setup
    let no_table = "";
    let empty_table = "[spec]";
    let enabled_toml = "[spec]\nenabled = true";
    let bad_model = "[spec]\nmodel = \"opus\"";

    // Execute
    let default_spec = ProjectConfig::parse(no_table).expect("no table").spec;
    let empty_spec = ProjectConfig::parse(empty_table).expect("empty table").spec;
    let enabled_spec = ProjectConfig::parse(enabled_toml).expect("enabled").spec;
    let model_err = ProjectConfig::parse(bad_model);

    // Assert
    assert_eq!(default_spec, SpecConfig::default());
    assert_eq!(empty_spec, SpecConfig::default());
    assert_eq!(default_spec.dir, PathBuf::from(DEFAULT_SPEC_DIR));
    assert_eq!(enabled_spec, SpecConfig { enabled: true, ..SpecConfig::default() });
    assert!(model_err.is_err(), "[spec] carries no model settings");
}

#[test]
fn spec_approval_defaults_to_the_aeon_and_takes_each_accepted_value() {
    // Setup
    let approval = |toml: &str| ProjectConfig::parse(toml).map(|config| config.spec.approval);

    // Execute
    let defaults = ["", "[spec]\nenabled = true"].map(|toml| approval(toml).expect("default"));
    let written = ["aeon", "operator", "both"]
        .map(|value| approval(&format!("[spec]\napproval = \"{value}\"")).expect("accepted"));
    let refused = approval("[spec]\napproval = \"maintainer\"").expect_err("unknown value").to_string();

    // Assert
    assert_eq!(defaults, [SpecApproval::Aeon; 2]);
    assert_eq!(written, [SpecApproval::Aeon, SpecApproval::Operator, SpecApproval::Both]);
    assert!(["`aeon`", "`operator`", "`both`"].iter().all(|name| refused.contains(name)), "{refused}");
}

#[test]
fn spec_dir_defaults_to_agents_specs_and_normalizes_custom_relative_paths() {
    // Setup
    let spec = |toml: &str| ProjectConfig::parse(&format!("[spec]\nenabled = true\n{toml}")).map(|c| c.spec);

    // Execute
    let default_dir = spec("").expect("default dir");
    let custom = spec("dir = \"docs/specs\"").expect("custom dir");
    let normalized = spec("dir = \" ./docs/specs/ \"").expect("normalized dir");

    // Assert
    assert_eq!(default_dir.dir, PathBuf::from(DEFAULT_SPEC_DIR));
    assert_eq!(custom.dir, PathBuf::from("docs/specs"));
    assert_eq!(normalized.dir, PathBuf::from("docs/specs"));
}

#[test]
fn a_bad_spec_dir_or_removed_destination_is_a_config_error() {
    // Setup
    let bad = |toml: &str| ProjectConfig::parse(&format!("[spec]\n{toml}")).expect_err(toml).to_string();

    // Execute
    let blank = bad("dir = \"  \"");
    let dot = bad("dir = \".\"");
    let absolute = bad("dir = \"/etc\"");
    let parent = bad("dir = \"../elsewhere\"");
    let dest_issue = bad("destination = \"issue\"");
    let dest_both = bad("destination = \"both\"\ndir = \"docs/specs\"");
    let dest_file = bad("destination = \"file\"\ndir = \"docs/specs\"");

    // Assert
    assert!(blank.contains("spec.dir must not be empty"), "{blank}");
    assert!(dot.contains("spec.dir must name a subdirectory inside the worktree"), "{dot}");
    assert!(absolute.contains("relative to the worktree"), "{absolute}");
    assert!(parent.contains("stay inside it"), "{parent}");
    for refused in [dest_issue, dest_both, dest_file] {
        assert!(refused.contains("spec.destination") && refused.contains("egregore config migrate"), "{refused}");
    }
}

#[test]
fn filed_snags_go_to_the_project_tracker_unless_the_manifest_says_otherwise() {
    assert_eq!(ProjectConfig::parse("[snags]\nfile_issues = true").expect("on").snags.target, SnagTarget::Tracker);
    assert_eq!(
        ProjectConfig::parse("[snags]\nfile_issues = true\ntarget = \"ledger\"").expect("ledger").snags.target,
        SnagTarget::Ledger
    );
    let github = ProjectConfig::parse("[snags]\nfile_issues = true\ntarget = \"github\"\nrepo = \"acme/factory\"")
        .expect("github");
    assert_eq!(github.snags.target, SnagTarget::GitHub(RepoId::parse("acme/factory").expect("slug")));
    let linear = ProjectConfig::parse(
        "[snags]\nfile_issues = true\ntarget = \"linear\"\nteam_key = \"OPS\"\nproject = \"Tech Debt\"",
    )
    .expect("linear");
    assert_eq!(
        linear.snags.target,
        SnagTarget::Linear { team_key: "OPS".to_owned(), project: Some("Tech Debt".to_owned()) }
    );
}

#[test]
fn snags_repo_must_accompany_a_github_target_and_nothing_else() {
    assert!(ProjectConfig::parse("[snags]\ntarget = \"github\"").is_err());
    assert!(ProjectConfig::parse("[snags]\ntarget = \"github\"\nrepo = \"not-a-repo\"").is_err());
    assert!(ProjectConfig::parse("[snags]\nrepo = \"acme/factory\"").is_err());
    assert!(ProjectConfig::parse("[snags]\ntarget = \"ledger\"\nrepo = \"acme/factory\"").is_err());
    assert!(ProjectConfig::parse("[snags]\ntarget = \"slack\"").is_err());
    assert!(ProjectConfig::parse("[snags]\ntarget = \"github\"\nrepo = \"acme/factory\"\nproject = \"Debt\"").is_err());
}

#[test]
fn snags_linear_target_needs_a_team_and_takes_only_linear_fields() {
    assert!(ProjectConfig::parse("[snags]\ntarget = \"linear\"").is_err());
    assert!(ProjectConfig::parse("[snags]\ntarget = \"linear\"\nteam_key = \" \"").is_err());
    assert!(ProjectConfig::parse("[snags]\ntarget = \"linear\"\nteam_key = \"OPS\"\nproject = \"\"").is_err());
    assert!(ProjectConfig::parse("[snags]\ntarget = \"linear\"\nteam_key = \"OPS\"\nproject = \"  \"").is_err());
    assert!(ProjectConfig::parse("[snags]\ntarget = \"linear\"\nteam_key = \"OPS\"\nrepo = \"acme/factory\"").is_err());
    assert!(ProjectConfig::parse("[snags]\ntarget = \"tracker\"\nteam_key = \"OPS\"").is_err());
    let team_only = ProjectConfig::parse("[snags]\nfile_issues = true\ntarget = \"linear\"\nteam_key = \"OPS\"")
        .expect("team only");
    assert_eq!(team_only.snags.target, SnagTarget::Linear { team_key: "OPS".to_owned(), project: None });
    let trimmed_project = ProjectConfig::parse(
        "[snags]\nfile_issues = true\ntarget = \"linear\"\nteam_key = \" OPS \"\nproject = \" Tech Debt \"",
    )
    .expect("trimmed linear snag target");
    assert_eq!(
        trimmed_project.snags.target,
        SnagTarget::Linear { team_key: "OPS".to_owned(), project: Some("Tech Debt".to_owned()) }
    );
}

#[test]
fn a_project_files_no_snags_until_its_manifest_says_so() {
    // Setup
    let github = "[snags]\ntarget = \"github\"\nrepo = \"acme/factory\"\n";

    // Execute
    let targets = ["", "[snags]\nfile_issues = false\n", github]
        .map(|manifest| ProjectConfig::parse(manifest).expect("manifest").snags.target);

    // Assert
    assert_eq!(targets, [SnagTarget::Ledger, SnagTarget::Ledger, SnagTarget::Ledger]);
}

#[test]
fn a_project_names_where_its_issues_that_are_not_ready_wait() {
    // Setup
    let tracker = |kind: &str, name: &str| {
        ProjectConfig::parse(&format!("[tracker]\nkind = \"{kind}\"\nteam_key = \"OPS\"\n{name}"))
    };
    let named = |kind| tracker(kind, "not_ready_state = \" Icebox \"\n").expect(kind).tracker.backlog().to_owned();
    let default = |kind| tracker(kind, "").expect(kind).tracker.backlog().to_owned();

    // Execute
    let defaults = ["github", "gitlab", "linear"].map(default);
    let own = ["github", "gitlab"].map(named);
    let taken = [("github", "todo"), ("gitlab", "egregore:implementation")]
        .map(|(kind, name)| tracker(kind, &format!("not_ready_state = \"{name}\"\n")).expect_err(name).to_string());

    // Assert
    assert_eq!(defaults, ["Backlog", "egregore:under-specified", "Todo"]);
    assert_eq!(own, ["Icebox", "Icebox"]);
    assert!(taken.iter().all(|refusal| refusal.contains("already holds another step")), "{taken:?}");
}

#[test]
fn load_or_default_reads_present_manifest_returns_defaults_when_absent_and_errors_when_invalid() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
    let root = std::env::temp_dir().join(format!("egregore-config-load-{nanos}-{}", std::process::id()));
    fs::create_dir_all(&root).expect("temp root");

    let absent = ProjectConfig::load_or_default(&root).expect("absent manifest uses defaults");
    assert_eq!(absent, ProjectConfig::parse("").expect("default config"));

    fs::create_dir_all(root.join(".agents")).expect("agents dir");
    fs::write(root.join(".agents/egregore.toml"), "default_branch = \"trunk\"\n").expect("valid manifest");
    let loaded = ProjectConfig::load_or_default(&root).expect("valid manifest loads");
    assert_eq!(loaded.default_branch, "trunk");

    fs::write(root.join(".agents/egregore.toml"), "default_branch = \"  \"\n").expect("invalid manifest");
    assert!(ProjectConfig::load_or_default(&root).is_err());

    let _cleanup = fs::remove_dir_all(&root);
}

#[test]
fn the_forge_loads_from_a_manifest_with_a_removed_or_unknown_key_but_not_from_an_invalid_forge_table() {
    // Setup
    let root = std::env::temp_dir().join(format!("egregore-config-forge-{}", std::process::id()));
    let manifest = ProjectConfig::manifest_path(&root);
    fs::create_dir_all(manifest.parent().expect("agents dir")).expect("agents dir");
    let forge_of = |text: &str| {
        fs::write(&manifest, text).expect("manifest");
        ProjectConfig::load_forge(&root, &ManifestDefaults::default())
    };

    // Execute
    let other_version =
        forge_of("[pickup]\nassignee = \"me\"\n[later]\nkey = 1\n[forge]\nhost = \"git.example.com\"\n");
    let invalid = [forge_of("[forge]\nhost = \"  \"\n"), forge_of("[forge")];
    fs::remove_dir_all(&root).expect("cleanup");

    // Assert
    assert_eq!(other_version.expect("forge").host.as_deref(), Some("git.example.com"));
    assert!(invalid.iter().all(Result::is_err), "{invalid:?}");
}

#[test]
fn linear_states_default_to_separate_triage_ready_claimed_and_not_ready_steps() {
    let states =
        ProjectConfig::parse("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"").expect("linear").tracker.states;
    assert_eq!(
        [states.triage.as_str(), states.ready.as_str(), states.claimed.as_str(), states.not_ready.as_str()],
        ["Queued", "Agent Queue", "In Progress", "Todo"]
    );
}

#[test]
fn the_schema_describes_each_linear_state_default_the_parser_applies() {
    // Setup
    let defaults = [
        ("triage", DEFAULT_LINEAR_TRIAGE_STATE),
        ("ready", DEFAULT_LINEAR_READY_STATE),
        ("claimed", DEFAULT_LINEAR_CLAIMED_STATE),
        ("not_ready", DEFAULT_LINEAR_NOT_READY_STATE),
        ("closed", DEFAULT_LINEAR_CLOSED_STATE),
    ];

    for (state, default) in defaults {
        // Execute
        let flat = explain(ConfigFile::Manifest, &format!("tracker.{state}_state"));
        let nested = explain(ConfigFile::Manifest, &format!("tracker.states.{state}"));

        // Assert
        for doc in flat.iter().chain(&nested) {
            let description = doc.description.as_deref().unwrap_or_default();
            assert!(description.contains(&format!("`{default}`")), "{}: {description}", doc.key);
        }
        assert_eq!((flat.len(), nested.len()), (1, 1), "{state} is documented once per spelling");
    }
}

#[test]
fn a_removed_tracker_project_or_assignee_fails_naming_its_queue_replacement() {
    for kind in ["github", "linear"] {
        let tracker = format!("[tracker]\nkind = \"{kind}\"\nteam_key = \"OPS\"\n");

        let project = ProjectConfig::parse(&format!("{tracker}project = \"X\"")).expect_err("project");
        let assignee = ProjectConfig::parse(&format!("{tracker}assignee = \"viewer\"")).expect_err("assignee");

        assert!(project.to_string().contains("[queue] project"), "{kind}: {project}");
        assert!(assignee.to_string().contains("[queue] assignee"), "{kind}: {assignee}");
    }
}

#[test]
fn a_manifest_without_queue_parses_and_lists_by_the_default_filter() {
    let config = ProjectConfig::parse("[tracker]\nkind = \"github\"").expect("no queue");

    assert_eq!(config.queue, None);
    assert_eq!(config.queue_filter(), QueueFilter::default());
}

#[test]
fn a_queue_section_is_the_filter_the_trackers_list_by() {
    let config = ProjectConfig::parse("[queue]\nlabels = [\"agent\"]").expect("queue");

    assert_eq!(config.queue_filter().labels(), ["agent"]);
}

#[test]
fn queue_is_checked_against_the_tracker_kind() {
    let gitlab = "[tracker]\nkind = \"gitlab\"\n[queue]\n";

    let err = ProjectConfig::parse(&format!("{gitlab}status = [\"Doing\"]")).expect_err("gitlab status");

    assert!(err.to_string().contains("queue.status is not available on GitLab"), "{err}");
}

#[test]
fn a_manifest_without_a_maintainer_misses_it_on_every_tracker() {
    let linear = "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"";
    let manifests = ["", linear, "[tracker]\nkind = \"github\"", "[tracker]\nkind = \"gitlab\""];

    for manifest in manifests {
        let tracker = ProjectConfig::parse(manifest).expect("manifest").tracker;
        assert!(tracker.is_missing_maintainer(), "{manifest}");
    }
}

#[test]
fn a_manifest_that_names_the_maintainer_misses_nothing() {
    let linear = "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\nmaintainer = \"austin@example.com\"";
    let manifests = [linear, "[tracker]\nmaintainer = \"austin\""];

    for manifest in manifests {
        let tracker = ProjectConfig::parse(manifest).expect("manifest").tracker;
        assert!(!tracker.is_missing_maintainer(), "{manifest}");
    }
}

#[test]
fn linear_states_must_all_differ() {
    let shared = "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\nready_state = \"In Progress\"";
    assert!(ProjectConfig::parse(shared).is_err());
    assert!(
        ProjectConfig::parse("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\nqueue_state = \"Queued\"").is_err()
    );
    assert!(
        ProjectConfig::parse("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n[tracker.states]\nclosed = \"Todo\"")
            .is_err()
    );
}

#[test]
fn linear_states_accept_nested_table_and_reject_duplicate_flat_and_nested_keys() {
    let cfg = ProjectConfig::parse(
        "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\nmaintainer = \"austin@example.com\"\n\
         [tracker.states]\ntriage = \"Inbox\"\nnot_ready = \"Backlog\"\nready = \"Ready\"\n\
         claimed = \"Working\"\nclosed = \"Completed\"\n",
    )
    .expect("nested states");
    assert_eq!(cfg.tracker.states.triage, "Inbox");
    assert_eq!(cfg.tracker.states.not_ready, "Backlog");
    assert_eq!(cfg.tracker.states.ready, "Ready");
    assert_eq!(cfg.tracker.states.claimed, "Working");
    assert_eq!(cfg.tracker.states.closed, "Completed");
    let repo = RepoId::parse("acme/app").expect("repo");
    assert_eq!(cfg.tracker.effective_maintainer(&repo), "austin@example.com");

    let conflict = ProjectConfig::parse(
        "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\nready_state = \"A\"\n[tracker.states]\nready = \"B\"\n",
    );
    assert!(conflict.is_err());
}

#[test]
fn self_review_and_ci_repair_take_defaults_and_manifest_values() {
    // Setup
    let set = "[review]\nself = false\npasses.claude = [\"/simplify\"]\nthorough_priorities = [\"p1\"]\n\
               [ci]\nrepair_delay_minutes = 5\nmax_repair_attempts = 4\n";

    // Execute
    let defaults = ProjectConfig::parse("").expect("empty manifest");
    let configured = ProjectConfig::parse(set).expect("manifest");

    // Assert
    let in_words = ["Remove duplicated and unneeded code from the change.", "Review the change for bugs."];
    assert!(defaults.review.self_review);
    assert_eq!(defaults.review.passes.claude, ["/simplify", "/code-review medium"]);
    assert_eq!(defaults.review.passes.antigravity, in_words);
    assert_eq!(defaults.review.passes.pi, in_words);
    assert_eq!(defaults.review.thorough_priorities, ["p0"]);
    assert_eq!(defaults.ci, CiConfig { repair_delay_minutes: 10, max_repair_attempts: 2 });
    assert!(!configured.review.self_review);
    assert_eq!(configured.review.passes.claude, ["/simplify"]);
    assert_eq!(configured.review.passes.antigravity, in_words);
    assert_eq!(configured.review.passes.pi, in_words);
    assert_eq!(configured.review.thorough_priorities, ["p1"]);
    assert_eq!(configured.ci, CiConfig { repair_delay_minutes: 5, max_repair_attempts: 4 });
}

#[test]
fn self_review_steps_for_an_unknown_harness_are_refused() {
    // Execute
    let refused = ProjectConfig::parse("[review.passes]\ncodex = []\n").expect_err("unknown harness").to_string();

    // Assert
    assert!(refused.contains("codex"), "{refused}");
}

#[test]
fn the_graph_lists_finished_issues_only_where_they_block_unless_the_manifest_asks_for_all() {
    let unset = ProjectConfig::parse("").expect("empty manifest");
    let all = ProjectConfig::parse("[graph]\nfinished = true").expect("finished");

    assert_eq!(unset.graph.finished, FinishedIssues::Blocking);
    assert_eq!(all.graph.finished, FinishedIssues::All);
    assert!(ProjectConfig::parse("[graph]\nfinished = \"yes\"").is_err());
}

#[test]
fn lint_results_are_reported_as_the_manifest_spells_them() {
    let results = [LintResult::Pass, LintResult::Warn, LintResult::Hold, LintResult::Fail];

    assert_eq!(results.map(LintResult::as_str), ["pass", "warn", "hold", "fail"]);
}

#[test]
fn run_says_whether_lints_run_before_a_pull_request_in_ci_or_both() {
    let runs = [LintRun::Before, LintRun::Ci, LintRun::Both];

    let before_and_ci = runs.map(|run| (run.runs_before(), run.runs_in_ci()));

    assert_eq!(before_and_ci, [(true, false), (false, true), (true, true)]);
}

#[test]
fn lint_judge_is_named_by_the_table_that_chose_it_and_takes_no_empty_model() {
    // Setup
    let own = ProjectConfig::parse("[lint]\nbackend = \"jev\"").expect("lint backend");
    let shared = ProjectConfig::parse("").expect("empty manifest");

    // Execute
    let tables = [&own, &shared].map(|config| config.lint.judge(&config.classifier).table());
    let refused = ProjectConfig::parse("[lint]\nbackend = \"jev\"\nmodel = \" \"").expect_err("empty model");

    // Assert
    assert_eq!(tables, ["lint", "classifier"]);
    assert!(refused.to_string().contains("lint.model must not be empty"), "{refused}");
}

/// A checkout that holds `files`, removed when the test ends.
struct Checkout(PathBuf);

impl Checkout {
    fn holding(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("egregore-config-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("directories");
            fs::write(path, text).expect("file");
        }
        Self(root)
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

#[test]
fn review_runs_is_the_manifests_own_then_ci_beside_a_workflow_then_the_machines_then_daemon() {
    // Setup
    let github = ".github/workflows/egregore.yml";
    let machine = |runs: &str| {
        DaemonConfig::parse(&format!("[defaults.review]\nruns = \"{runs}\"\n")).expect("machine config").defaults
    };
    let none = ManifestDefaults::default;
    let gitlab = "[forge]\nkind = \"gitlab\"\n";
    let pipeline = ".gitlab-ci.yml";
    let cases = [
        ("[review]\nruns = \"daemon\"\n", Some((github, "")), machine("ci"), ReviewRuns::Daemon),
        ("[review]\nruns = \"ci\"\n", None, machine("daemon"), ReviewRuns::Ci),
        ("", Some((github, "")), machine("daemon"), ReviewRuns::Ci),
        ("", None, machine("ci"), ReviewRuns::Ci),
        ("", None, none(), ReviewRuns::Daemon),
        (gitlab, Some((pipeline, "script: egregore triage review \"$CI_PROJECT_PATH\"")), none(), ReviewRuns::Ci),
        (gitlab, Some((pipeline, "script: make test")), none(), ReviewRuns::Daemon),
        (gitlab, Some((github, "")), none(), ReviewRuns::Daemon),
    ];

    for (manifest, ci_file, defaults, expected) in cases {
        let manifest_file = Some((".agents/egregore.toml", manifest));
        let files: Vec<_> = manifest_file.into_iter().chain(ci_file).collect();
        let checkout = Checkout::holding(&files);

        // Execute
        let config = ProjectConfig::load_layered(&checkout.0, &defaults).expect("loads");

        // Assert
        assert_eq!(config.review.runs, expected, "{manifest:?} with {ci_file:?} over {defaults:?}");
    }
}

#[test]
fn the_shown_review_runs_is_the_one_the_checkout_runs_by() {
    // Setup
    let github = (".github/workflows/egregore.yml", "");
    let manifest = ".agents/egregore.toml";
    let machine = "[defaults.review]\nruns = \"daemon\"\n";
    let shown = |text: &str, files: &[(&str, &str)]| {
        let checkout = Checkout::holding(files);
        let archons = ArchonFiles::default();
        let machine = MachineText { text: machine, archons: &archons };
        let fields = checkout_fields(&checkout.0.join(manifest), text, Some(machine)).expect("fields");
        let runs = fields.into_iter().find(|field| field.setting.key == "review.runs").expect("review.runs");
        (runs.text(), runs.setting.source)
    };

    // Execute
    let beside_workflow = shown("", &[github]);
    let own = shown("[review]\nruns = \"daemon\"\n", &[github]);
    let inherited = shown("", &[(manifest, "")]);

    // Assert
    assert_eq!(beside_workflow, ("ci".to_owned(), Source::ReviewWorkflow));
    assert_eq!(own, ("daemon".to_owned(), Source::Line(2)));
    assert_eq!(inherited, ("daemon".to_owned(), Source::Defaults(2)));
}

#[test]
fn a_ci_file_that_cannot_be_read_is_an_error_and_not_a_missing_workflow() {
    // Setup
    let checkout = Checkout::holding(&[(".gitlab-ci.yml/a_folder_in_its_place", "")]);

    // Execute
    let read = ForgeKind::GitLab.has_review_workflow(&checkout.0);

    // Assert
    assert!(read.is_err(), "{read:?}");
}

#[test]
fn the_shown_review_runs_follows_the_ci_file_of_the_forge_the_manifest_names() {
    // Setup
    let checkout = Checkout::holding(&[(".github/workflows/egregore.yml", "")]);
    let manifest = checkout.0.join(".agents/egregore.toml");
    let shown = |forge: &str| {
        let text = format!("[forge]\nkind = \"{forge}\"\n");
        let fields = checkout_fields(&manifest, &text, None).expect("fields");
        fields.into_iter().find(|field| field.setting.key == "review.runs").expect("review.runs").text()
    };

    // Execute
    let runs = [shown("github"), shown("gitlab")];

    // Assert
    assert_eq!(runs, ["ci", "daemon"]);
}

#[test]
fn a_change_gets_no_review_by_another_agent_unless_the_manifest_turns_it_on() {
    // Execute
    let review = ProjectConfig::parse("").expect("defaults").adversarial_review;

    // Assert
    let reviewers = ["claude", "antigravity", "pi"].map(|author| match review.reviewer_of(author) {
        Reviewer::Pair(pair) => (pair.harness, pair.model),
        Reviewer::Random => ("random".to_owned(), None),
    });
    assert_eq!((review.enabled, review.reviews.get(), review.steps.len()), (false, 1, 3));
    assert_eq!(reviewers, ["antigravity", "claude", "claude"].map(|harness| (harness.to_owned(), None)));
}

#[test]
fn an_adversarial_review_setting_that_cannot_work_is_refused_by_its_key() {
    for (setting, named) in [
        ("reviews = 0", "adversarial_review.reviews must be a number from 1"),
        ("reviews = -1", "not -1"),
        ("random = [\"claude\"]", "\"claude\", which has no colon"),
        ("random = [\"codex:gpt\"]", "not one of claude, antigravity, pi"),
        ("claude = { by = \"random\", model = \"m\" }", "adversarial_review.claude.model is not allowed"),
        ("pi = { by = \"codex\" }", "codex"),
        ("pi = { model = \" \" }", "adversarial_review.pi.model must not be empty"),
    ] {
        // Execute
        let refused = ProjectConfig::parse(&format!("[adversarial_review]\n{setting}\n")).expect_err(setting);

        // Assert
        assert!(refused.to_string().contains(named), "{refused}");
    }
}
