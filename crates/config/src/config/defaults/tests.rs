use proptest::collection::vec;
use proptest::option::weighted;
use proptest::prelude::*;

use super::ManifestDefaults;
use crate::archon_files::{ArchonFiles, MachineText};
use crate::config::{ClassifierBackendKind, ProjectConfig, Reviewer, ReviewerPair};
use crate::decision::{DecisionChoice, choose_decision_model};
use crate::edit::Step;
use crate::machine::DaemonConfig;
use crate::schema::{Source, layered_fields};

fn defaults(machine: &str) -> ManifestDefaults {
    DaemonConfig::parse(machine).expect("machine config").defaults
}

fn layered(manifest: &str, machine: &str) -> ProjectConfig {
    ProjectConfig::layered(manifest, &defaults(machine)).expect("layered")
}

fn refusal(machine: &str) -> String {
    DaemonConfig::parse(machine).expect_err("refused").to_string()
}

#[test]
fn each_manifest_table_that_is_not_one_projects_own_takes_a_default() {
    // Setup
    let machine = r#"
        [defaults.forge]
        kind = "gitlab"
        [defaults.classifier]
        samples = 5
        [defaults.review]
        max_diff_lines = 9
        [defaults.lint]
        fallback = "local"
        [defaults.worktree]
        shared_target_dir = false
        [defaults.triage]
        on_fail = "move"
        [defaults.snags]
        file_issues = true
        target = "ledger"
        [defaults.spec]
        enabled = true
        approval = "both"
        [defaults.ci]
        max_repair_attempts = 7
        [defaults.graph]
        finished = true
    "#;

    // Execute
    let config = layered("", machine);

    // Assert
    let taken = (
        config.forge.kind.as_str(),
        config.classifier.samples.get(),
        config.review.max_diff_lines.map(std::num::NonZeroUsize::get),
        config.lint.fallback,
        config.worktree.shared_target_dir,
        config.triage.on_fail.as_str(),
        config.snags.target,
        config.spec.enabled,
        config.spec.approval,
        config.ci.max_repair_attempts,
        config.graph.finished,
    );
    assert_eq!(
        taken,
        (
            "gitlab",
            5,
            Some(9),
            crate::config::LintFallback::Local,
            false,
            "move",
            crate::config::SnagTarget::Ledger,
            true,
            crate::config::SpecApproval::Both,
            7,
            crate::stage::FinishedIssues::All
        )
    );
}

#[test]
fn a_table_or_key_that_belongs_to_one_project_is_refused_by_name() {
    for (machine, named) in [
        ("[defaults.queue]\nunfiltered = true\n", "[defaults.queue]"),
        ("[defaults.tracker]\nkind = \"linear\"\n", "[defaults.tracker]"),
        ("[defaults.labels]\npriority = [\"urgent\"]\n", "[defaults.labels]"),
        ("[defaults.snags]\nrepair_priority = \"p0\"\n", "[defaults.snags] repair_priority"),
        ("[defaults.snags]\nimprovement_priority = \"p0\"\n", "[defaults.snags] improvement_priority"),
        ("[defaults.agents.spec]\nskills = [\"~/s\"]\n", "[agents.<role>]"),
        ("[defaults]\ndefault_branch = \"trunk\"\n", "defaults.default_branch"),
        ("[defaults]\nverify_cmd = [\"make\"]\n", "defaults.verify_cmd"),
        ("[defaults]\nguard_cmd = [\"make\"]\n", "defaults.guard_cmd"),
        ("[defaults]\nreview_rules_cmd = [\"make\"]\n", "defaults.review_rules_cmd"),
    ] {
        // Execute
        let error = refusal(machine);

        // Assert
        assert!(error.contains(named), "{error}");
    }
}

#[test]
fn a_value_a_manifest_refuses_is_refused_as_a_default() {
    for (table, key, named) in [
        ("review", "thresholds = [{ at_least = 0.5, result = \"pass\" }]", "at_least = 0"),
        ("spec", "dir = \"/tmp/specs\"", "spec.dir"),
        ("snags", "repo = \"a/b\"", "snags.repo"),
        ("forge", "kind = \"forgejo\"", "host is required"),
        ("spec", "enable = true", "enable"),
    ] {
        // Execute
        let error = refusal(&format!("[defaults.{table}]\n{key}\n"));

        // Assert
        assert!(error.contains(named) && error.contains("[defaults]"), "{error}");
        assert!(ProjectConfig::parse(&format!("[{table}]\n{key}\n")).is_err(), "[{table}] {key}");
    }
}

#[test]
fn a_default_out_of_range_is_refused() {
    // Execute
    let refused = DaemonConfig::parse("[defaults.review]\nthresholds = [{ at_least = 2.0, result = \"pass\" }]\n");

    // Assert
    assert!(refused.expect_err("out of range").to_string().contains("from 0 to 1"));
}

#[test]
fn the_written_file_is_a_machine_config_that_holds_the_defaults_and_nothing_else() {
    // Setup
    let path = std::env::temp_dir().join(format!("egregore-defaults-written-{}.toml", std::process::id()));
    let machine = "poll_interval_secs = 9\n[defaults.spec]\nenabled = true\n";

    // Execute
    defaults(machine).write(&path).expect("written");
    let written = DaemonConfig::load(&path);
    drop(std::fs::remove_file(&path));

    // Assert
    assert_eq!(written.expect("loads"), DaemonConfig::parse("[defaults.spec]\nenabled = true\n").expect("expected"));
}

#[test]
fn the_manifests_value_wins_even_when_it_is_egregores_own_default() {
    // Execute
    let config = layered("[spec]\nenabled = false\n", "[defaults.spec]\nenabled = true\ndir = \".specs\"\n");

    // Assert
    assert_eq!((config.spec.enabled, config.spec.dir.to_str()), (false, Some(".specs")));
}

#[test]
fn a_list_in_the_manifest_replaces_the_default_list() {
    // Execute
    let config = layered("[lint]\nexclude = [\"b\"]\n", "[defaults.lint]\nexclude = [\"a\"]\n");

    // Assert
    assert_eq!(config.lint.exclude, ["b"]);
}

#[test]
fn a_manifest_with_steps_for_one_harness_inherits_the_steps_of_the_others() {
    // Setup
    let machine = "[defaults.review.passes]\nclaude = [\"/a\"]\npi = [\"A.\"]\n";

    // Execute
    let config = layered("[review.passes]\npi = [\"B.\"]\n", machine);

    // Assert
    let egregores = ProjectConfig::parse("").expect("empty manifest").review.passes.antigravity;
    assert_eq!(config.review.passes.claude, ["/a"]);
    assert_eq!(config.review.passes.pi, ["B."]);
    assert_eq!(config.review.passes.antigravity, egregores);
}

#[test]
fn another_forge_classifier_or_snag_target_inherits_nothing_of_its_table() {
    // Setup
    let machine = r#"
        [defaults.forge]
        host = "https://github.example"
        [defaults.classifier]
        backend = "jev"
        model = "jev-9"
        [defaults.snags]
        file_issues = true
        target = "github"
        repo = "acme/snags"
    "#;
    let manifest = "[forge]\nkind = \"gitlab\"\n[classifier]\nbackend = \"none\"\n[snags]\ntarget = \"ledger\"\n";

    // Execute
    let config = layered(manifest, machine);

    // Assert
    assert_eq!(config.forge.host, None);
    assert_eq!(config.classifier.model, "none");
    assert_eq!(config.snags.target, crate::config::SnagTarget::Ledger);
}

#[test]
fn a_manifest_that_names_the_defaults_own_selection_or_none_inherits_per_key() {
    // Setup
    let machine = "[defaults.forge]\nkind = \"gitlab\"\nhost = \"https://gitlab.example\"\n";

    // Execute
    let hosts = ["[forge]\nkind = \"gitlab\"\n", "", "[forge]\nhost = \"https://own.example\"\n"]
        .map(|manifest| layered(manifest, machine).forge.host);

    // Assert
    let inherited = Some("https://gitlab.example".to_owned());
    assert_eq!(hosts, [inherited.clone(), inherited, Some("https://own.example".to_owned())]);
}

#[test]
fn a_default_backend_beats_the_machines_decision_model_and_the_manifests_beats_both() {
    // Setup
    let machine = "[decision]\ndefault = \"small\"\n[decision.models.small]\npath = \"/m.gguf\"\n\
                   [defaults.classifier]\nbackend = \"none\"\n";
    let decision = DaemonConfig::parse(machine).expect("machine config").decision;
    let backend_of = |manifest: &str| {
        let classifier = layered(manifest, machine).classifier;
        match choose_decision_model(None, &classifier, decision.as_ref()).expect("choice") {
            DecisionChoice::Classifier(chosen) => chosen.backend,
            DecisionChoice::Local { .. } => ClassifierBackendKind::Local,
        }
    };

    // Execute
    let chosen = [backend_of(""), backend_of("[classifier]\nbackend = \"jev\"\n")];

    // Assert
    assert_eq!(chosen, [ClassifierBackendKind::None, ClassifierBackendKind::Jev]);
}

fn pair(harness: &str, model: Option<&str>) -> Reviewer {
    Reviewer::Pair(ReviewerPair { harness: harness.to_owned(), model: model.map(str::to_owned) })
}

#[test]
fn a_project_overrides_each_setting_of_the_machine() {
    // Setup
    let machine = r#"
        [defaults.adversarial_review]
        enabled = true
        reviews = 3
        steps = ["Look twice."]
        random = ["claude:", "pi:qwen:30b"]
        claude = { by = "pi", model = "qwen" }
        antigravity.by = "random"
    "#;
    let manifest = r#"
        [adversarial_review]
        enabled = false
        reviews = 2
        steps = ["Look once."]
        random = ["antigravity:gemini"]
        claude.model = "llama"
        antigravity.by = "claude"
    "#;

    // Execute
    let [inherited, own] = ["", manifest].map(|manifest| layered(manifest, machine).adversarial_review);

    // Assert
    let random = |harness: &str, model: Option<&str>| ReviewerPair {
        harness: harness.to_owned(),
        model: model.map(str::to_owned),
    };
    assert_eq!(
        (inherited.enabled, inherited.reviews.get(), &*inherited.steps),
        (true, 3, &["Look twice.".to_owned()][..])
    );
    assert_eq!(inherited.random, [random("claude", None), random("pi", Some("qwen:30b"))]);
    assert_eq!(
        ["claude", "antigravity", "pi"].map(|author| inherited.reviewer_of(author)),
        [pair("pi", Some("qwen")), Reviewer::Random, pair("claude", None)]
    );
    assert_eq!((own.enabled, own.reviews.get(), &*own.steps), (false, 2, &["Look once.".to_owned()][..]));
    assert_eq!(own.random, [random("antigravity", Some("gemini"))]);
    assert_eq!(
        ["claude", "antigravity"].map(|author| own.reviewer_of(author)),
        [pair("pi", Some("llama")), pair("claude", None)]
    );
}

#[test]
fn a_project_that_names_another_reviewer_does_not_inherit_its_model() {
    // Setup
    let machine = "[defaults.adversarial_review.claude]\nmodel = \"gemini\"\n";
    let reviewer = |own: &str, machine: &str| {
        layered(&format!("[adversarial_review.claude]\n{own}\n"), machine).adversarial_review.reviewer_of("claude")
    };

    // Execute
    let [same, other, random] = ["antigravity", "pi", "random"].map(|by| reviewer(&format!("by = \"{by}\""), machine));
    let own_model = reviewer("model = \"pro\"", "[defaults.adversarial_review.claude]\nby = \"random\"\n");

    // Assert
    assert_eq!([same, other, random], [pair("antigravity", Some("gemini")), pair("pi", None), Reviewer::Random]);
    assert_eq!(own_model, pair("antigravity", Some("pro")), "random takes no model");
}

/// A dotted table, one of its keys, and values for the key.
type Key = (&'static str, &'static str, &'static [&'static str]);

/// Keys of the accepted tables, each with values that are valid on their own.
const KEYS: [Key; 35] = [
    ("forge", "kind", &["github", "gitlab", "forgejo"]),
    ("forge", "host", &["https://h.example"]),
    ("classifier", "backend", &["jev", "harness", "local", "none"]),
    ("classifier", "model", &["m"]),
    ("classifier", "samples", &["1", "5"]),
    ("review", "max_diff_lines", &["0", "10"]),
    (
        "review",
        "thresholds",
        &[
            "[{ at_least = 0, result = \"fix\" }]",
            "[{ at_least = 0.5, result = \"pass\" }, { at_least = 0, result = \"hold\" }]",
        ],
    ),
    ("review", "runs", &["daemon", "ci"]),
    ("review", "self", &["true", "false"]),
    ("review.passes", "claude", &["[]", "[\"/a\"]"]),
    ("review.passes", "antigravity", &["[]", "[\"A.\"]"]),
    ("review.passes", "pi", &["[]", "[\"A.\", \"B.\"]"]),
    ("adversarial_review", "enabled", &["true", "false"]),
    ("adversarial_review", "reviews", &["1", "3"]),
    ("adversarial_review", "steps", &["[]", "[\"A.\"]"]),
    ("adversarial_review", "random", &["[]", "[\"claude:\"]"]),
    ("adversarial_review.claude", "by", &["claude", "antigravity", "pi", "random"]),
    ("adversarial_review.claude", "model", &["m", "n"]),
    ("adversarial_review.pi", "by", &["claude", "antigravity", "pi", "random"]),
    ("adversarial_review.pi", "model", &["m", "n"]),
    ("lint", "fallback", &["local", "none"]),
    ("worktree", "shared_target_dir", &["false", "true"]),
    ("triage", "environment", &["Prod"]),
    ("triage", "on_fail", &["move", "none"]),
    (
        "triage",
        "thresholds",
        &[
            "[{ at_least = 0, result = \"ask\" }]",
            "[{ at_least = 0.5, result = \"pass\" }, { at_least = 0, result = \"fail\" }]",
        ],
    ),
    ("snags", "file_issues", &["true", "false"]),
    ("snags", "target", &["tracker", "ledger", "github", "linear"]),
    ("snags", "repo", &["a/b"]),
    ("snags", "team_key", &["ENG"]),
    ("snags", "project", &["p"]),
    ("spec", "enabled", &["true", "false"]),
    ("spec", "dir", &[".specs"]),
    ("spec", "approval", &["aeon", "operator", "both"]),
    ("ci", "max_repair_attempts", &["1"]),
    ("graph", "finished", &["true", "false"]),
];

/// Keys that `[defaults]` refuses because they name one project's priorities, as [`KEYS`] lists the others.
const PRIORITY_KEYS: [Key; 3] = [
    ("labels", "priority", &["[\"soon\"]", "[\"High\", \"soon\", \"p0\"]"]),
    ("snags", "repair_priority", &["p0", "soon", "High"]),
    ("snags", "improvement_priority", &["p0", "soon", "High"]),
];

/// Returns tables that set some of `keys`.
fn tables(keys: Vec<Key>) -> impl Strategy<Value = toml::Table> {
    vec(weighted(0.25, any::<prop::sample::Index>()), keys.len()).prop_map(move |chosen| {
        let mut tables = toml::Table::new();
        for ((table, key, values), choice) in keys.iter().zip(chosen) {
            let Some(value) = choice.and_then(|choice| values.get(choice.index(values.len()))) else {
                continue;
            };
            let value = value.parse::<toml::Value>().ok().unwrap_or_else(|| (*value).into());
            let holder = table.split('.').fold(&mut tables, |holder, name| {
                let entry = holder.entry(name).or_insert_with(|| toml::Table::new().into());
                entry.as_table_mut().expect("table")
            });
            holder.insert((*key).to_owned(), value);
        }
        tables
    })
}

fn manifests() -> impl Strategy<Value = String> {
    tables(KEYS.into_iter().chain(PRIORITY_KEYS).collect())
        .prop_map(|tables| toml::to_string(&tables).expect("manifest"))
        .prop_filter("a manifest that loads alone", |manifest| ProjectConfig::parse(manifest).is_ok())
}

fn machines() -> impl Strategy<Value = String> {
    tables(KEYS.to_vec())
        .prop_map(|tables| {
            let machine: toml::Table = [("defaults".to_owned(), tables.into())].into_iter().collect();
            toml::to_string(&machine).expect("machine config")
        })
        .prop_filter("a machine config that loads", |machine| DaemonConfig::parse(machine).is_ok())
}

proptest! {
    #[test]
    fn a_manifest_and_defaults_that_each_load_alone_load_together(manifest in manifests(), machine in machines()) {
        // Execute
        let config = ProjectConfig::layered(&manifest, &defaults(&machine));

        // Assert
        prop_assert!(config.is_ok(), "{config:?}");
    }

    #[test]
    fn each_reported_value_is_the_one_the_project_runs_by(manifest in manifests(), machine in machines()) {
        // Setup
        let written: toml::Table = toml::from_str(&manifest).expect("manifest");
        let run_by = defaults(&machine).under(written);

        // Execute
        let archons = ArchonFiles::default();
        let fields =
            layered_fields(&manifest, Some(MachineText { text: &machine, archons: &archons })).expect("fields");

        // Assert
        for field in fields {
            let (Some(Step::Key(first)), 2..) = (field.steps.first(), field.steps.len()) else {
                continue;
            };
            let run = field.steps.iter().skip(1).try_fold(run_by.get(first), |value, step| match step {
                Step::Key(name) => Some(value.and_then(|value| value.get(name))),
                Step::Index(_) => None,
            });
            let Some(run) = run else {
                continue;
            };
            let reported = field.setting.value.parse::<toml::Value>().ok();
            match field.setting.source {
                Source::ReviewWorkflow | Source::Default => prop_assert_eq!(run, None, "{}", field.setting.key),
                Source::Line(_) | Source::Defaults(_) => {
                    prop_assert_eq!(run, reported.as_ref(), "{}", field.setting.key);
                }
            }
        }
    }
}

/// Returns tables of a manifest, each one or absent, whatever the others are.
fn any_tables(tables: &'static [&'static [&'static str]]) -> impl Strategy<Value = Vec<&'static str>> {
    tables.iter().map(|bodies| prop::sample::select(bodies.to_vec())).collect::<Vec<_>>()
}

const SHARED_TABLES: &[&[&str]] = &[
    &[
        "",
        "[forge]\nkind = \"gitlab\"",
        "[forge]\nkind = \"forgejo\"\nhost = \"https://git.example\"",
        "[forge]\nkind = \"github\"",
    ],
    &[
        "",
        "[classifier]\nbackend = \"none\"",
        "[classifier]\nmodel = \"m\"",
        "[classifier]\nbackend = \"harness\"\nsamples = 2",
    ],
    &[
        "",
        "[lint]\nbackend = \"local\"\nmodel = \"m\"",
        "[lint]\nrun = \"ci\"\nfallback = \"local\"",
        "[lint]\nbackend = \"harness\"\ncommand = [\"x\"]",
    ],
    &[
        "",
        "[snags]\ntarget = \"ledger\"",
        "[snags]\ntarget = \"github\"\nrepo = \"acme/snags\"",
        "[snags]\ntarget = \"linear\"\nteam_key = \"ENG\"",
    ],
    &["", "[review]\nruns = \"ci\"\nmax_diff_lines = 0", "[review]\nthorough_priorities = [\"p0\"]\npasses.pi = []"],
];
const PROJECT_ONLY_TABLES: &[&[&str]] = &[
    &[
        "",
        "[tracker]\nkind = \"linear\"\nteam_key = \"ENG\"\nmaintainer = \"m\"",
        "[tracker]\nkind = \"forgejo\"\nhost = \"https://git.example\"",
    ],
    &["", "[queue]\nunfiltered = true"],
];

proptest! {
    // A save of `[defaults]` relies on this: it checks the machine config alone, and not each project under it.
    #[test]
    fn a_manifest_that_loads_alone_loads_over_any_defaults_that_load(
        shared in any_tables(SHARED_TABLES),
        own in any_tables(PROJECT_ONLY_TABLES),
        inherited in any_tables(SHARED_TABLES),
        priority in prop::sample::select(vec!["", "repair_priority = \"p1\"", "repair_priority = \"High\""]),
    ) {
        // Setup
        let mut manifest = [own, shared].concat().join("\n");
        if !priority.is_empty() {
            manifest = if manifest.contains("[snags]\n") {
                manifest.replace("[snags]\n", &format!("[snags]\n{priority}\n"))
            } else {
                format!("{manifest}\n[snags]\n{priority}\n")
            };
        }
        let machine = inherited.join("\n").replace('[', "[defaults.").replace("= [defaults.", "= [");
        prop_assume!(ProjectConfig::parse(&manifest).is_ok());
        let defaults = DaemonConfig::parse(&machine).expect("defaults that load").defaults;

        // Execute
        let layered = ProjectConfig::layered(&manifest, &defaults);

        // Assert
        prop_assert!(layered.is_ok(), "{:?}\n{manifest}\nover\n{machine}", layered.err());
    }
}
