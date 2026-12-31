use super::{ConfigFile, ConfigText, Migration, MissingManifest};
use crate::archon_files::ArchonFiles;
use crate::config::{LintFallback, LintResult, ProjectConfig, ReviewPasses};
use crate::error::Result;
use crate::labels::Priority;
use crate::machine::DaemonConfig;
use crate::roles::Role;

const MACHINE_SCHEMA_LINE: &str =
    "#:schema https://raw.githubusercontent.com/xarillian/egregore/main/schemas/machine.schema.json\n";
const MANIFEST_SCHEMA_LINE: &str =
    "#:schema https://raw.githubusercontent.com/xarillian/egregore/main/schemas/manifest.schema.json\n";

fn no_archon_files() -> ArchonFiles {
    ArchonFiles::default()
}

/// Migrates `text` alone.
fn migrate(file: ConfigFile, text: &str) -> Result<Migration> {
    let mut migrations = super::migrate(&[ConfigText { file, name: "the file", text }], &[], &no_archon_files())?;
    Ok(migrations.remove(0))
}

/// The TECHNICOLOR machine config of 2026-12-11, with private values replaced and its digest settings left out.
const TECHNICOLOR: &str = r#"# Multi-project configuration for `egregore run`.

poll_interval_secs = 300

[[projects]]
repo = "xarillian/egregore"
path = "/home/maintainer/dev/projects/egregore"
max_concurrent = 2

[[projects]]
repo = "xarillian/chorus-rust"
path = "/home/maintainer/dev/projects/chorus-rust"

# Claude by day and night.
[[harnesses]]
name = "claude"
daytime_slots = 2
nighttime_slots = 3
default_model = "opus"

[[harnesses]]
name = "antigravity"
daytime_slots = 0
nighttime_slots = 0
default_model = "gemini-pro-orchestrator-neon"

[[routing]]
issue_type = "Docs"
harness = "antigravity"

[[strata]]
model = "llama.cpp/qwen4-35b-a3b-gsq-rco-iq3_xxs"
serve = ["strata", "launch", "--preset", "egregore-gsq-rco-iq3_xxs-256k", "--no-tui", "--yes"]

[demiurge]
harness = "antigravity"
effort = "low"

[demiurge.models]
antigravity = ["gemini-4-neon-low"]
"#;

#[test]
fn the_technicolor_config_of_2026_12_11_migrates_to_a_config_that_loads() {
    // Setup
    let refused = DaemonConfig::parse(TECHNICOLOR).expect_err("the old config does not load").to_string();

    // Execute
    let migration = migrate(ConfigFile::Machine, TECHNICOLOR).expect("migration");

    // Assert
    assert!(refused.contains("Run `egregore config migrate`"), "{refused}");
    let config = DaemonConfig::parse(&migration.text).expect("the migrated config loads");
    let repos: Vec<&str> = config.projects.iter().map(|project| project.repo.as_str()).collect();
    assert_eq!(repos, ["xarillian/egregore", "xarillian/chorus-rust"], "projects keep their file order");
    let harnesses: Vec<&str> = config.harnesses.iter().map(|harness| harness.name.as_str()).collect();
    assert_eq!(harnesses, ["claude", "antigravity"], "harnesses keep their file order");
    assert_eq!(config.strata[0].model, "llama.cpp/qwen4-35b-a3b-gsq-rco-iq3_xxs");
    let chain: Vec<String> = config.aeon_chain().iter().map(|c| format!("{}/{}", c.harness, c.model)).collect();
    assert_eq!(chain, ["antigravity/gemini-4-neon-low"]);
    assert!(migration.text.contains("# Claude by day and night.\n[harnesses.claude]"), "{}", migration.text);
    assert!(migration.text.contains("[projects.\"xarillian/egregore\"]"), "{}", migration.text);
    assert!(migration.text.contains("# [[routing]]\n# issue_type = \"Docs\""), "{}", migration.text);
    assert!(migration.text.starts_with("#:schema https://"), "{}", migration.text);
    assert_eq!(migration.changes.len(), 9, "{:?}", migration.changes);
}

#[test]
fn a_current_config_without_a_schema_line_gains_only_the_line() {
    // Setup
    let current = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";

    // Execute
    let migration = migrate(ConfigFile::Machine, current).expect("migration");

    // Assert
    assert_eq!(migration.text, format!("{MACHINE_SCHEMA_LINE}{current}"));
    assert_eq!(migration.changes, ["Added a #:schema line that points editors at the file's schema."]);
}

#[test]
fn a_current_config_with_a_schema_line_comes_back_unchanged() {
    // Setup
    let current = "#:schema ./machine.schema.json\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";

    // Execute
    let migration = migrate(ConfigFile::Machine, current).expect("migration");

    // Assert
    assert_eq!(migration.text, current);
    assert!(migration.changes.is_empty());
}

#[test]
fn a_schema_line_above_a_deleted_key_stays_the_first_line() {
    // Setup
    let old = "#:schema ./machine.schema.json\nworktree_base_dir = \"/w\"\npoll_interval_secs = 30\n";

    // Execute
    let migration = migrate(ConfigFile::Machine, old).expect("migration");

    // Assert
    assert_eq!(migration.text, "#:schema ./machine.schema.json\npoll_interval_secs = 30\n");
    assert_eq!(migration.changes, ["Deleted worktree_base_dir, which no code read."]);
}

#[test]
fn every_removed_machine_key_fails_to_load_and_names_the_command() {
    // Setup
    let removed = [
        "[[projects]]\nrepo = \"a/b\"\npath = \"/r\"\n",
        "[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
        "[[strata]]\nmodel = \"llama.cpp/q\"\nserve = [\"s\"]\n",
        "[[routing]]\nharness = \"claude\"\n",
        "worktree_base_dir = \"/w\"\n",
        "[notify.discord]\nuser_id = \"1\"\n",
        "[demiurge]\nharness = \"claude\"\n",
        "[demiurge.models]\nclaude = [\"opus\"]\n",
        "ci_repair_delay_minutes = 20\n",
        "max_ci_repair_attempts = 2\n",
        "[demiurge]\nreview_passes = [\"/simplify\"]\n",
        "[demiurge]\nthorough_priorities = []\n",
        "[demiurge]\nspec_review_minutes = 30\n",
        "[archons.smith]\nmemory_max = \"2G\"\n",
        "[archons.smith]\ncpu_quota = \"200%\"\n",
        "[archons.smith]\ntasks_max = 128\n",
        "[archons.smith]\nidle_ttl_secs = 3000\n",
        "archons = { smith = { memory_max = \"2G\" } }\n",
        "[archons.smith]\nhandoff_max_tokens = 300000\n",
        "[archons.smith]\nhandoff_warn_tokens = 250000\n",
        "[archons.herald.budget]\nmax_wakes_per_day = 12\n",
        "[archons.herald.budget]\nmax_writes_per_hour = 8\n",
        "[archons.herald.budget]\nmax_turn_secs = 60\n",
        "[archons.herald.budget]\nmax_budget_usd = 2.0\n",
        "[archons.herald.budget]\n",
        "[defaults.review]\npasses = [\"/simplify\"]\n",
    ];

    // Execute
    let errors: Vec<String> =
        removed.iter().map(|text| DaemonConfig::parse(text).expect_err(text).to_string()).collect();

    // Assert
    for error in &errors {
        assert!(error.contains("no longer reads") && error.contains("egregore config migrate"), "{error}");
    }
    assert!(
        errors[20].contains("archons.herald.budget.max_wakes_per_day") && errors[20].contains("agent_wakes_per_day")
    );
    assert!(errors[21].contains("archons.herald.budget.max_writes_per_hour") && errors[21].contains("removed"));
    assert!(errors[22].contains("archons.herald.budget.max_turn_secs") && errors[22].contains("removed"));
    assert!(errors[23].contains("archons.herald.budget.max_budget_usd") && errors[23].contains("removed"));
    assert!(errors[24].contains("archons.herald.budget") && errors[24].contains("removed"));
}

#[test]
fn every_removed_machine_key_migrates_to_a_config_that_loads() {
    // Setup
    let harness = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";
    let removed = [
        "[[projects]]\nrepo = \"a/b\"\npath = \"/r\"\n".to_owned(),
        "[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n".to_owned(),
        "[[strata]]\nmodel = \"llama.cpp/q\"\nserve = [\"s\"]\n".to_owned(),
        "[[routing]]\nharness = \"claude\"\n".to_owned(),
        "worktree_base_dir = \"/w\"\n".to_owned(),
        "[notify.discord]\nuser_id = \"1\"\n".to_owned(),
        format!("{harness}[demiurge]\nharness = \"claude\"\n"),
        format!("{harness}[demiurge.models]\nclaude = [\"opus\"]\n"),
        "max_ci_repair_attempts = 2\n".to_owned(),
        "[demiurge]\nspec_review_minutes = 15\n".to_owned(),
        "[archons.smith]\nmemory_max = \"2G\"\ncpu_quota = \"200%\"\ntasks_max = 128\nidle_ttl_secs = 3000\n".to_owned(),
        "archons = { smith = { memory_max = \"2G\", network = \"host\" } }\n".to_owned(),
        "[archons.smith]\nhandoff_warn_tokens = 250000\nhandoff_max_tokens = 300000\n".to_owned(),
        "archons = { smith = { handoff_max_tokens = 300000, network = \"host\" } }\n".to_owned(),
        "[archons.herald.budget]\nmax_wakes_per_day = 12\nmax_writes_per_hour = 8\nmax_turn_secs = 60\nmax_budget_usd = 2.0\n".to_owned(),
        "[archons.herald]\nbudget = { max_wakes_per_day = 10, max_turn_secs = 120 }\n".to_owned(),
        "[archons.herald]\nbudget.max_turn_secs = 60\n".to_owned(),
        "archons = { herald = { budget = { max_wakes_per_day = 5, max_writes_per_hour = 1 } } }\n".to_owned(),
    ];

    // Execute
    let migrated: Vec<String> =
        removed.iter().map(|text| migrate(ConfigFile::Machine, text).expect(text).text).collect();

    // Assert
    for text in &migrated {
        assert!(DaemonConfig::parse(text).is_ok(), "{text}");
    }
}

#[test]
fn each_removed_archon_limit_is_deleted_with_a_sentence_naming_the_archon_and_its_old_value() {
    // Setup
    let old = "[archons.smith]\nmemory_max = \"2G\" # a build\ncpu_quota = \"200%\"\ntasks_max = 128\nidle_ttl_secs = 60\n\
         effort = \"low\"\n";

    // Execute
    let migration = migrate(ConfigFile::Machine, old).expect("migration");

    // Assert
    assert!(migration.text.ends_with("[archons.smith]\neffort = \"low\"\n"), "{}", migration.text);
    assert_eq!(
        migration.changes[..4],
        [
            "Deleted [archons.smith] memory_max = \"2G\". Set memory_share to give smith a memory limit of its own, \
             because until then only the shared limit applies to it.",
            "Deleted [archons.smith] cpu_quota = \"200%\". Set cpu_share to give smith a CPU limit of its own, because \
             until then only the shared limit applies to it.",
            "Deleted [archons.smith] tasks_max = 128, which has no replacement.",
            "Deleted [archons.smith] idle_ttl_secs = 60, which has no replacement.",
        ]
    );
}

const CLAUDE_ON_HAIKU: &str =
    "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"claude-haiku-4-5\"\n";

#[test]
fn handoff_max_tokens_becomes_context_limit_in_the_same_place_with_its_comments() {
    // Setup
    let old = "[archons.smith]\neffort = \"low\"\n# rotate early\nhandoff_max_tokens = 150000 # a small model\n\
               handoff_warn_tokens = 120000\nnetwork = \"host\"\n";

    // Execute
    let migration = migrate(ConfigFile::Machine, old).expect("migration");

    // Assert
    let renamed = "effort = \"low\"\n# rotate early\ncontext_limit = 150000 # a small model\nnetwork = \"host\"\n";
    assert!(migration.text.contains(renamed), "{}", migration.text);
    assert_eq!(
        migration.changes[..2],
        [
            "Renamed [archons.smith] handoff_max_tokens = 150000 to context_limit.",
            "Deleted [archons.smith] handoff_warn_tokens = 120000, which has no replacement.",
        ]
    );
}

#[test]
fn an_inline_archon_keeps_the_place_of_its_renamed_key() {
    // Setup
    let old = "archons = { smith = { effort = \"low\", handoff_max_tokens = 150000, network = \"host\" } }\n";

    // Execute
    let migration = migrate(ConfigFile::Machine, old).expect("migration");

    // Assert
    let renamed = "{ effort = \"low\", context_limit = 150000, network = \"host\" }";
    assert!(migration.text.contains(renamed), "{}", migration.text);
}

#[test]
fn archon_budget_migrates_every_table_form_and_keeps_unknown_keys() {
    // Setup
    let table_only = "[archons.herald.budget]\nmax_wakes_per_day = 12\nmax_writes_per_hour = 8\nmax_turn_secs = 60\nmax_budget_usd = 2.5\n";
    let inline_budget =
        "[archons.herald]\nagent_wakes_per_day = 7\nbudget = { max_wakes_per_day = 12, max_turn_secs = 60 }\n";
    let dotted = "[archons.herald]\nbudget.max_turn_secs = 60\n";
    let inline_archon = "archons = { herald = { budget = { max_wakes_per_day = 9, max_writes_per_hour = 2 } } }\n";
    let unknown_key = "[archons.herald.budget]\nmax_wakes_per_day = 12\nunknown_knob = 1\n";

    // Execute
    let migrated_table = migrate(ConfigFile::Machine, table_only).expect("table only");
    let migrated_inline = migrate(ConfigFile::Machine, inline_budget).expect("inline budget");
    let migrated_dotted = migrate(ConfigFile::Machine, dotted).expect("dotted");
    let migrated_archon = migrate(ConfigFile::Machine, inline_archon).expect("inline archon");
    let unknown_err = migrate(ConfigFile::Machine, unknown_key).expect_err("unknown key").to_string();

    // Assert
    let cfg_table = DaemonConfig::parse(&migrated_table.text).expect("loads table");
    assert_eq!(cfg_table.archons[0].agent_wakes_per_day, 12);
    assert!(!migrated_table.text.contains("budget"), "{}", migrated_table.text);
    assert!(
        migrated_table.changes[0].contains("agent_wakes_per_day")
            && migrated_table.changes[0].contains("only wakes by other agents"),
        "{:?}",
        migrated_table.changes
    );
    assert_eq!(DaemonConfig::parse(&migrated_inline.text).expect("loads inline").archons[0].agent_wakes_per_day, 7);
    assert!(!migrated_inline.text.contains("budget"), "{}", migrated_inline.text);
    assert!(migrated_inline.changes[0].contains("already sets the limit"), "{:?}", migrated_inline.changes);
    assert_eq!(DaemonConfig::parse(&migrated_dotted.text).expect("loads dotted").archons[0].agent_wakes_per_day, 20);
    assert!(!migrated_dotted.text.contains("budget"), "{}", migrated_dotted.text);
    assert_eq!(DaemonConfig::parse(&migrated_archon.text).expect("loads archon").archons[0].agent_wakes_per_day, 9);
    assert!(!migrated_archon.text.contains("budget"), "{}", migrated_archon.text);
    assert!(unknown_err.contains("[archons.herald.budget]"), "{unknown_err}");
}

#[test]
fn a_handoff_limit_outside_what_the_archon_runs_on_moves_to_the_nearest_accepted_value() {
    // Setup
    let cases = [
        (CLAUDE_ON_HAIKU, 20, 100_000, "claude-haiku-4-5 on claude accepts 100000 to 200000"),
        (CLAUDE_ON_HAIKU, 300_000, 200_000, "claude-haiku-4-5 on claude accepts 100000 to 200000"),
        ("", 5_000_000, 1_000_000, "every harness accepts 50000 to 1000000"),
    ];

    for (harness, old, fitted, reason) in cases {
        // Execute
        let text = format!("{harness}[archons.smith]\nhandoff_max_tokens = {old}\n");
        let migration = migrate(ConfigFile::Machine, &text).expect(&text);

        // Assert
        let sentence = format!(
            "Replaced [archons.smith] handoff_max_tokens = {old} with context_limit = {fitted}, because {reason} \
             context tokens."
        );
        assert!(migration.changes.contains(&sentence), "{:?}", migration.changes);
        assert!(migration.text.contains(&format!("context_limit = {fitted}")), "{}", migration.text);
    }
}

#[test]
fn a_context_limit_already_set_wins_over_both_handoff_keys() {
    // Setup
    let old = "[archons.smith]\ncontext_limit = 200000\nhandoff_max_tokens = 300000\nhandoff_warn_tokens = 250000\n";

    // Execute
    let migration = migrate(ConfigFile::Machine, old).expect("migration");

    // Assert
    assert!(migration.text.contains("[archons.smith]\ncontext_limit = 200000\n"), "{}", migration.text);
    assert!(!migration.text.contains("handoff"), "{}", migration.text);
    assert_eq!(
        migration.changes[0],
        "Deleted [archons.smith] handoff_max_tokens = 300000, because context_limit already sets the limit."
    );
}

#[test]
fn migrate_deletes_notify_discord_and_keeps_notify_herdr() {
    // Setup
    let old = format!(
        "{MACHINE_SCHEMA_LINE}poll_interval_secs = 30\n\n[notify.discord]\nuser_id = \"1\"\n\n[notify.herdr]\naction = \"peek\"\n"
    );

    // Execute
    let migration = migrate(ConfigFile::Machine, &old).expect("migrates");

    // Assert
    assert_eq!(
        migration.text,
        format!("{MACHINE_SCHEMA_LINE}poll_interval_secs = 30\n\n[notify.herdr]\naction = \"peek\"\n")
    );
    assert_eq!(
        migration.changes,
        ["Deleted [notify.discord], because egregore no longer sends board threads to Discord."]
    );
}

#[test]
fn an_inline_list_of_each_kind_becomes_keyed_tables() {
    // Setup
    let inline = [
        "projects = [{ repo = \"a/b\", path = \"/r\" }, { repo = \"c/d\", path = \"/s\" }]\n",
        "harnesses = [{ name = \"claude\", daytime_slots = 1, nighttime_slots = 1 }, \
         { name = \"pi\", daytime_slots = 0, nighttime_slots = 1 }]\n",
        "strata = [{ model = \"llama.cpp/q\", serve = [\"s\"] }, { model = \"llama.cpp/r\", serve = [\"t\"] }]\n",
    ];

    // Execute
    let migrated: Vec<DaemonConfig> = inline
        .iter()
        .map(|text| DaemonConfig::parse(&migrate(ConfigFile::Machine, text).expect(text).text).expect(text))
        .collect();

    // Assert
    let projects: Vec<&str> = migrated[0].projects.iter().map(|project| project.repo.as_str()).collect();
    assert_eq!(projects, ["a/b", "c/d"]);
    let harnesses: Vec<&str> = migrated[1].harnesses.iter().map(|harness| harness.name.as_str()).collect();
    assert_eq!(harnesses, ["claude", "pi"]);
    let strata: Vec<&str> = migrated[2].strata.iter().map(|model| model.model.as_str()).collect();
    assert_eq!(strata, ["llama.cpp/q", "llama.cpp/r"]);
}

#[test]
fn an_inline_list_element_that_is_not_a_table_is_refused() {
    // Execute
    let refused = migrate(ConfigFile::Machine, "projects = [\"a/b\"]\n").expect_err("not a table").to_string();

    // Assert
    assert!(refused.contains("projects holds an element that is not an inline table"), "{refused}");
}

#[test]
fn comments_on_the_key_line_move_to_the_table_header() {
    // Setup
    let old = "[[projects]]\n# work laptop checkout\nrepo = \"a/b\"  # main\npath = \"/r\"\n";

    // Execute
    let migration = migrate(ConfigFile::Machine, old).expect("migration");

    // Assert
    assert_eq!(
        migration.text,
        format!("{MACHINE_SCHEMA_LINE}# work laptop checkout\n[projects.\"a/b\"]  # main\npath = \"/r\"\n")
    );
}

#[test]
fn a_demiurge_without_a_harness_keeps_the_antigravity_then_claude_chain_with_its_model_overrides() {
    // Setup
    let old = "[harnesses.antigravity]\ndaytime_slots = 0\nnighttime_slots = 0\n\
               [harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\
               [demiurge]\neffort = \"high\"\n\
               [demiurge.models]\nantigravity = [{ model = \"gemini-neon\", mode = \"orchestrator\" }]\n";

    // Execute
    let migration = migrate(ConfigFile::Machine, old).expect("migration");

    // Assert
    let config = DaemonConfig::parse(&migration.text).expect("config");
    let chain: Vec<(String, String, Option<String>)> =
        config.aeon_chain().into_iter().map(|c| (c.harness, c.model, c.mode)).collect();
    assert_eq!(
        chain,
        [
            ("antigravity".to_owned(), "gemini-neon".to_owned(), Some("orchestrator".to_owned())),
            ("claude".to_owned(), "fable".to_owned(), None),
            ("claude".to_owned(), "opus".to_owned(), None),
        ]
    );
    assert_eq!(config.aeon.as_ref().expect("[aeon]").effort, "high");
    assert_eq!(config.role_pool(&Role::Aeon).len(), 3);
}

#[test]
fn a_demiurge_model_on_an_unlisted_harness_is_dropped_and_said_so() {
    // Setup
    let old = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n[demiurge]\n";
    let with_models = format!("{old}[demiurge.models]\nantigravity = [\"gemini-neon\"]\n");

    // Execute
    let migration = migrate(ConfigFile::Machine, &with_models).expect("migration");

    // Assert
    assert!(
        migration.changes.iter().any(|change| change.contains("Dropped antigravity/gemini-neon")),
        "{:?}",
        migration.changes
    );
    let chain: Vec<String> = DaemonConfig::parse(&migration.text)
        .expect("config")
        .aeon_chain()
        .into_iter()
        .map(|c| format!("{}/{}", c.harness, c.model))
        .collect();
    assert_eq!(chain, ["claude/fable", "claude/opus"]);
}

#[test]
fn a_demiurge_on_a_harness_without_default_models_cannot_migrate() {
    // Setup
    let old = "[harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\n[demiurge]\nharness = \"pi\"\n";

    // Execute
    let refused = migrate(ConfigFile::Machine, old).expect_err("no chain").to_string();

    // Assert
    assert!(refused.contains("selects harness `pi` without models"), "{refused}");
}

#[test]
fn a_demiurge_chain_without_a_listed_harness_cannot_migrate() {
    // Setup
    let old = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\
               [demiurge]\nharness = \"antigravity\"\n\
               [demiurge.models]\nantigravity = [\"gemini-neon\", \"gemini-flash\"]\n";

    // Execute
    let refused = migrate(ConfigFile::Machine, old).expect_err("no chain survives").to_string();

    // Assert
    assert!(refused.contains("(antigravity/gemini-neon, antigravity/gemini-flash)"), "{refused}");
    assert!(refused.contains("[[role_slots]] entries with role = \"aeon\""), "{refused}");
}

#[test]
fn demiurge_entries_already_in_role_slots_win_over_the_removed_keys() {
    // Setup
    let old = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\
               [demiurge]\nharness = \"claude\"\n\
               [[role_slots]]\nrole = \"demiurge\"\nharness = \"claude\"\nmodel = \"sonnet\"\n\
               daytime_slots = 1\nnighttime_slots = 1\n";

    // Execute
    let migration = migrate(ConfigFile::Machine, old).expect("migration");

    // Assert
    let chain = DaemonConfig::parse(&migration.text).expect("config").aeon_chain();
    assert_eq!(chain.iter().map(|c| c.model.as_str()).collect::<Vec<_>>(), ["sonnet"]);
}

#[test]
fn removed_tracker_keys_move_to_queue() {
    // Setup
    let old = "[tracker]\nkind = \"github\"\nproject = \"acme/3\"\nassignee = \"@daemon\"\n";
    let refused = ProjectConfig::parse(old).expect_err("old manifest").to_string();

    // Execute
    let migration = migrate(ConfigFile::Manifest, old).expect("migration");

    // Assert
    assert!(
        refused.contains("no longer reads tracker.project") && refused.contains("egregore config migrate"),
        "{refused}"
    );
    let queue = ProjectConfig::parse(&migration.text).expect("manifest").queue_filter();
    assert!(format!("{queue:?}").contains("acme/3"), "{queue:?}");
    assert!(migration.text.contains("assignee = [\"@daemon\"]"), "{}", migration.text);
}

#[test]
fn a_pickup_table_becomes_the_queue_with_its_comments_and_takes_the_removed_tracker_keys() {
    // Setup
    let old = "[tracker]\nassignee = \"@none\"\n\n# What agents take.\n[pickup]\nlabels = [\"agent\"] # ours\n\n[spec]\nenabled = true\n";
    let refused = ProjectConfig::parse(old).expect_err("old manifest").to_string();

    // Execute
    let migration = migrate(ConfigFile::Manifest, old).expect("migration");

    // Assert
    assert!(refused.contains("no longer reads [pickup]: name the table [queue]"), "{refused}");
    assert!(
        migration.text.contains("# What agents take.\n[queue]\nlabels = [\"agent\"] # ours\n"),
        "{}",
        migration.text
    );
    let queue = ProjectConfig::parse(&migration.text).expect("manifest").queue_filter();
    assert!(format!("{queue:?}").contains("agent"), "{queue:?}");
    assert!(migration.text.contains("assignee = [\"@none\"]"), "{}", migration.text);
}

#[test]
fn a_manifest_with_both_pickup_and_queue_is_left_to_the_maintainer() {
    // Setup
    let old = "[pickup]\nlabels = [\"old\"]\n[queue]\nlabels = [\"new\"]\n";

    // Execute
    let refused = migrate(ConfigFile::Manifest, old).expect_err("two filters").to_string();

    // Assert
    assert!(refused.contains("both [pickup] and [queue]"), "{refused}");
}

#[test]
fn a_gitlab_tracker_project_has_nowhere_to_go() {
    // Setup
    let old = "[tracker]\nkind = \"gitlab\"\nproject = \"group/app\"\n";

    // Execute
    let refused = migrate(ConfigFile::Manifest, old).expect_err("gitlab").to_string();

    // Assert
    assert!(refused.contains("set [queue] labels or raw by hand"), "{refused}");
}

#[test]
fn a_file_that_is_not_toml_is_refused() {
    // Execute
    let refused = migrate(ConfigFile::Machine, "[[projects").expect_err("not TOML").to_string();

    // Assert
    assert!(refused.contains("not TOML"), "{refused}");
}

const MANIFEST_WITH_HOME_PATHS: &str = r#"default_branch = "main"

[agents.spec]
skills = ["skills/truesight"]
context_files = ["~/.agents/build/AGENTS.md"]

[agents.demiurge]
context_files = ["~/.agents/build/AGENTS.md"]

[agents.implementation.antigravity]
hooks = "/etc/agy/hooks.json"
"#;

#[test]
fn manifest_paths_on_the_machine_move_to_the_machine_config_once_each() {
    // Setup
    let machine = "[agents.spec]\ncontext_files = [\"~/.agents/build/AGENTS.md\"]\n";
    let files = [
        ConfigText { file: ConfigFile::Machine, name: "config.toml", text: machine },
        ConfigText { file: ConfigFile::Manifest, name: "egregore.toml", text: MANIFEST_WITH_HOME_PATHS },
    ];

    // Execute
    let migrations = super::migrate(&files, &[], &no_archon_files()).expect("migration");

    // Assert
    let machine = DaemonConfig::parse(&migrations[0].text).expect("machine config");
    let manifest = ProjectConfig::parse(&migrations[1].text).expect("manifest");
    assert_eq!(machine.agents[&Role::Spec].context_files, ["~/.agents/build/AGENTS.md"]);
    assert_eq!(machine.agents[&Role::Aeon].context_files, ["~/.agents/build/AGENTS.md"]);
    let hooks = machine.agents[&Role::Implementation].antigravity.as_ref().and_then(|agy| agy.hooks.as_deref());
    assert_eq!(hooks, Some("/etc/agy/hooks.json"));
    assert_eq!(manifest.agents[&Role::Spec].skills, ["skills/truesight"]);
    assert!(manifest.agents[&Role::Spec].context_files.is_empty());
    assert!(!manifest.agents.contains_key(&Role::Aeon), "an emptied role table goes");
    assert!(!manifest.agents.contains_key(&Role::Implementation), "an emptied harness table goes too");
    assert_eq!(
        migrations[0].changes,
        [
            "Added ~/.agents/build/AGENTS.md to [agents.aeon] context_files, from egregore.toml.",
            "Added /etc/agy/hooks.json to [agents.implementation] antigravity.hooks, from egregore.toml.",
            "Added a #:schema line that points editors at the file's schema.",
        ]
    );
    assert!(
        migrations[1].changes.contains(
            &"Moved ~/.agents/build/AGENTS.md from [agents.spec] context_files to the machine config, where it \
              applies to every project."
                .to_owned()
        ),
        "{:?}",
        migrations[1].changes
    );
}

#[test]
fn manifest_paths_on_the_machine_without_a_machine_config_migrate_nothing() {
    // Setup
    let files = [ConfigText { file: ConfigFile::Manifest, name: "egregore.toml", text: MANIFEST_WITH_HOME_PATHS }];

    // Execute
    let refused = super::migrate(&files, &[], &no_archon_files()).expect_err("nowhere to go").to_string();

    // Assert
    assert!(refused.contains("no machine config"), "{refused}");
}

#[test]
fn moving_paths_out_of_a_role_keeps_its_tables_that_were_already_empty() {
    // Setup
    let manifest = "[agents.spec]\ncontext_files = [\"~/AGENTS.md\"]\n\n[agents.spec.pi]\n";
    let files = [
        ConfigText { file: ConfigFile::Machine, name: "config.toml", text: "" },
        ConfigText { file: ConfigFile::Manifest, name: "egregore.toml", text: manifest },
    ];

    // Execute
    let migrations = super::migrate(&files, &[], &no_archon_files()).expect("migration");

    // Assert
    let manifest = ProjectConfig::parse(&migrations[1].text).expect("manifest");
    let spec = &manifest.agents[&Role::Spec];
    assert!(spec.context_files.is_empty(), "{}", migrations[1].text);
    assert!(spec.pi.is_some(), "the empty [agents.spec.pi] stays: {}", migrations[1].text);
    let machine = DaemonConfig::parse(&migrations[0].text).expect("machine config");
    assert_eq!(machine.agents[&Role::Spec].context_files, ["~/AGENTS.md"]);
}

/// Migrates `MANIFEST_WITH_HOME_PATHS` with `machine` as the machine config, expecting a refusal.
fn refusal_with_machine(machine: &str) -> String {
    let files = [
        ConfigText { file: ConfigFile::Machine, name: "config.toml", text: machine },
        ConfigText { file: ConfigFile::Manifest, name: "egregore.toml", text: MANIFEST_WITH_HOME_PATHS },
    ];
    super::migrate(&files, &[], &no_archon_files()).expect_err("refused").to_string()
}

#[test]
fn a_machine_antigravity_hooks_that_differs_from_the_moved_one_is_refused() {
    // Setup
    let machine = "[agents.implementation.antigravity]\nhooks = \"~/hooks.json\"\n";

    // Execute
    let refused = refusal_with_machine(machine);

    // Assert
    assert!(
        refused.contains(
            "config.toml: [agents.implementation] antigravity.hooks in the machine config is ~/hooks.json, so \
             /etc/agy/hooks.json from egregore.toml has nowhere to go"
        ),
        "{refused}"
    );
}

#[test]
fn a_machine_path_key_that_is_not_a_list_is_refused() {
    // Setup
    let machine = "[agents.spec]\ncontext_files = \"~/.agents/build/AGENTS.md\"\n";

    // Execute
    let refused = refusal_with_machine(machine);

    // Assert
    assert!(
        refused.contains("config.toml: [agents.spec] context_files in the machine config is not a list"),
        "{refused}"
    );
}

#[test]
fn a_machine_agents_item_that_is_not_a_table_is_refused() {
    // Setup
    let machine = "[agents]\ndemiurge = \"~/.agents/build/AGENTS.md\"\n";

    // Execute
    let refused = refusal_with_machine(machine);

    // Assert
    assert!(refused.contains("config.toml: agents.aeon in the machine config is not a table"), "{refused}");
}

#[test]
fn a_file_that_cannot_migrate_names_itself() {
    // Setup
    let files = [
        ConfigText { file: ConfigFile::Machine, name: "config.toml", text: "worktree_base_dir = \"/w\"\n" },
        ConfigText { file: ConfigFile::Manifest, name: "egregore.toml", text: "[tracker\n" },
    ];

    // Execute
    let refused = super::migrate(&files, &[], &no_archon_files()).expect_err("broken manifest").to_string();

    // Assert
    assert!(refused.starts_with("Configuration error: egregore.toml: cannot migrate"), "{refused}");
}

#[test]
fn review_and_ci_repair_settings_move_to_every_manifest_unless_they_set_the_default() {
    // Setup
    let machine = "max_ci_repair_attempts = 2\nci_repair_delay_minutes = 20\n\n\
                                      [demiurge]\nreview_passes = [\"/simplify\"]\n";
    let overrides = "[ci]\nrepair_delay_minutes = 5\n";
    let files = [
        ConfigText { file: ConfigFile::Machine, name: "config.toml", text: machine },
        ConfigText { file: ConfigFile::Manifest, name: "green.toml", text: "" },
        ConfigText { file: ConfigFile::Manifest, name: "red.toml", text: overrides },
        ConfigText { file: ConfigFile::Manifest, name: "blue.toml", text: "[review.passes]\npi = [\"Think.\"]\n" },
        ConfigText { file: ConfigFile::Manifest, name: "grey.toml", text: "[review.passes]\nclaude = []\n" },
    ];

    // Execute
    let migrations = super::migrate(&files, &[], &no_archon_files()).expect("migration");

    // Assert
    let machine = DaemonConfig::parse(&migrations[0].text).expect("machine config");
    let green = ProjectConfig::parse(&migrations[1].text).expect("green manifest");
    let red = ProjectConfig::parse(&migrations[2].text).expect("red manifest");
    let blue = ProjectConfig::parse(&migrations[3].text).expect("blue manifest");
    let grey = ProjectConfig::parse(&migrations[4].text).expect("grey manifest");
    let simplify_in_claude = ReviewPasses { claude: vec!["/simplify".to_owned()], ..ReviewPasses::default() };
    assert!(machine.aeon.is_some(), "the emptied [aeon] still turns the aeon on");
    assert_eq!(green.ci.repair_delay_minutes, 20);
    assert_eq!(green.review.passes, simplify_in_claude);
    assert!(
        !migrations[1].text.contains("[review]\n")
            && migrations[1].text.contains("[review.passes]\nclaude = [\"/simplify\"]\n"),
        "{}",
        migrations[1].text
    );
    assert_eq!(blue.review.passes.claude, ["/simplify"], "a harness the table leaves out gets the moved list");
    assert_eq!(blue.review.passes.pi, ["Think."]);
    assert_eq!(grey.review.passes, ReviewPasses { claude: Vec::new(), ..ReviewPasses::default() });
    assert_eq!(red.ci.repair_delay_minutes, 5, "a manifest's own value wins");
    assert_eq!(red.review.passes, simplify_in_claude);
    assert!(!migrations[1].text.contains("max_repair_attempts"), "a default needs no manifest entry");

    assert!(
        migrations[0].changes.contains(&"Deleted max_ci_repair_attempts, which set its default.".to_owned()),
        "{:?}",
        migrations[0].changes
    );
    assert!(
        migrations[2].changes.contains(
            &"Kept [ci] repair_delay_minutes, which already overrides ci_repair_delay_minutes from config.toml."
                .to_owned()
        ),
        "{:?}",
        migrations[2].changes
    );
    assert!(
        migrations[1].changes.iter().any(|change| change.starts_with("Rewrote review.passes as [review.passes].")),
        "{:?}",
        migrations[1].changes
    );
    assert!(
        migrations[3].changes.contains(
            &"Added [\"/simplify\"] to [review.passes] for claude, from demiurge.review_passes in config.toml."
                .to_owned()
        ),
        "{:?}",
        migrations[3].changes
    );
    assert!(
        migrations[4].changes.contains(
            &"Kept [review] passes, which already overrides demiurge.review_passes from config.toml.".to_owned()
        ),
        "{:?}",
        migrations[4].changes
    );
}

#[test]
fn the_spec_review_timeout_is_deleted_from_a_manifest() {
    // Setup
    let old = "[spec]\nenabled = true\nreview_minutes = 10\n";
    let refused = ProjectConfig::parse(old).expect_err("removed key").to_string();

    // Execute
    let migration = migrate(ConfigFile::Manifest, old).expect("migrates");

    // Assert
    assert!(refused.contains("egregore config migrate"), "{refused}");
    assert!(ProjectConfig::parse(&migration.text).expect("manifest").spec.enabled);
    assert!(!migration.text.contains("review_minutes"), "{}", migration.text);
    assert_eq!(
        migration.changes[0],
        "Deleted [spec] review_minutes, because a spec waits until it is approved or denied."
    );
}

#[test]
fn a_moved_setting_without_a_manifest_to_receive_it_migrates_nothing() {
    // Setup
    let files = [ConfigText { file: ConfigFile::Machine, name: "config.toml", text: "ci_repair_delay_minutes = 20\n" }];

    // Execute
    let refused = super::migrate(&files, &[], &no_archon_files()).expect_err("nowhere to go").to_string();

    // Assert
    assert!(refused.contains("ci_repair_delay_minutes = 20") && refused.contains("--manifest"), "{refused}");
}

#[test]
fn a_moved_setting_with_a_listed_project_missing_its_manifest_migrates_nothing() {
    // Setup
    let files = [
        ConfigText { file: ConfigFile::Machine, name: "config.toml", text: "ci_repair_delay_minutes = 20\n" },
        ConfigText { file: ConfigFile::Manifest, name: "green.toml", text: "" },
    ];
    let missing = [MissingManifest { project: "/src/red".into(), manifest: "/src/red/.agents/egregore.toml".into() }];

    // Execute
    let refused = super::migrate(&files, &missing, &no_archon_files()).expect_err("red has no manifest").to_string();

    // Assert
    assert!(refused.contains("ci_repair_delay_minutes = 20"), "{refused}");
    assert!(refused.contains("/src/red (looked for /src/red/.agents/egregore.toml)"), "{refused}");
}

#[test]
fn a_listed_project_missing_its_manifest_does_not_stop_a_migration_that_moves_no_setting() {
    // Setup
    let files = [ConfigText { file: ConfigFile::Machine, name: "config.toml", text: "worktree_base_dir = \"/w\"\n" }];
    let missing = [MissingManifest { project: "/src/red".into(), manifest: "/src/red/.agents/egregore.toml".into() }];

    // Execute
    let migrations = super::migrate(&files, &missing, &no_archon_files()).expect("nothing to receive");

    // Assert
    assert_eq!(
        migrations[0].changes,
        [
            "Deleted worktree_base_dir, which no code read.",
            "Added a #:schema line that points editors at the file's schema."
        ]
    );
}

#[test]
fn a_moved_setting_carries_its_trailing_comment_into_the_manifest() {
    // Setup
    let files = [
        ConfigText {
            file: ConfigFile::Machine,
            name: "config.toml",
            text: "ci_repair_delay_minutes = 20 # our CI is slow\n",
        },
        ConfigText { file: ConfigFile::Manifest, name: "egregore.toml", text: "" },
    ];

    // Execute
    let migrations = super::migrate(&files, &[], &no_archon_files()).expect("migration");

    // Assert
    assert_eq!(migrations[1].text, format!("{MANIFEST_SCHEMA_LINE}[ci]\nrepair_delay_minutes = 20 # our CI is slow\n"));
    assert_eq!(
        migrations[1].changes,
        [
            "Added [ci] repair_delay_minutes = 20, from ci_repair_delay_minutes in config.toml.",
            "Added a #:schema line that points editors at the file's schema."
        ]
    );
}

#[test]
fn a_machine_config_setting_only_defaults_migrates_alone() {
    // Execute
    let migration = migrate(ConfigFile::Machine, "[demiurge]\nthorough_priorities = [\"p0\"]\n").expect("migration");

    // Assert
    assert_eq!(
        migration.changes,
        [
            "Deleted demiurge.thorough_priorities, which set its default.",
            "Renamed [demiurge] to [aeon].",
            "Added a #:schema line that points editors at the file's schema."
        ]
    );
    assert!(DaemonConfig::parse(&migration.text).is_ok(), "{}", migration.text);
}

#[test]
fn listed_project_paths_come_from_keyed_or_listed_projects() {
    // Execute
    let keyed = super::listed_project_paths("[projects.\"a/b\"]\npath = \"/src/b\"\n");
    let listed = super::listed_project_paths("[[projects]]\nrepo = \"a/c\"\npath = \"/src/c\"\n");

    // Assert
    assert_eq!(keyed, [std::path::PathBuf::from("/src/b")]);
    assert_eq!(listed, [std::path::PathBuf::from("/src/c")]);
}

#[test]
fn removed_spec_destination_is_refused_on_load_and_deleted_by_migrate() {
    // Setup
    let cases = [
        ("[spec]\nenabled = true\ndestination = \"issue\"\n", ".agents/specs"),
        ("[spec]\nenabled = true\ndestination = \"both\"\ndir = \"docs/specs\"\n", "docs/specs"),
        ("[spec]\ndestination = \"file\"\ndir = \"docs/specs\"\n", "docs/specs"),
    ];

    for (old, expected_dir) in cases {
        // Execute
        let refused = ProjectConfig::parse(old).expect_err("old manifest").to_string();
        let migration = migrate(ConfigFile::Manifest, old).expect("migration");
        let loaded = ProjectConfig::parse(&migration.text).expect("migrated manifest");

        // Assert
        assert!(refused.contains("spec.destination") && refused.contains("egregore config migrate"), "{refused}");
        assert!(!migration.text.contains("destination"), "{}", migration.text);
        assert_eq!(loaded.spec.dir, std::path::PathBuf::from(expected_dir));
    }
}

#[test]
fn migrating_spec_destination_refuses_an_invalid_dir() {
    // Setup
    let old = "[spec]\ndestination = \"file\"\ndir = \"../outside\"\n";

    // Execute
    let refused = migrate(ConfigFile::Manifest, old).expect_err("invalid dir").to_string();

    // Assert
    assert!(refused.contains("spec.dir must be relative to the worktree"), "{refused}");
}

#[test]
fn exclude_mcp_servers_fails_to_load_in_either_file_naming_its_replacement() {
    // Setup
    let old = "[agents.spec]\nexclude_mcp_servers = [\"linear\"]\n";

    // Execute
    let refusals = [
        DaemonConfig::parse(old).expect_err("old machine config").to_string(),
        ProjectConfig::parse(old).expect_err("old manifest").to_string(),
    ];

    // Assert
    for refused in refusals {
        assert!(refused.contains("[agents.spec] exclude_mcp_servers"), "{refused}");
        assert!(refused.contains("user_mcp_servers") && refused.contains("egregore config migrate"), "{refused}");
    }
}

#[test]
fn migrate_deletes_exclude_mcp_servers_from_every_role_table() {
    // Setup
    let old = "# Spec roles.\n[agents.spec]\nuser_mcp_servers = [\"figma\"] # kept\nexclude_mcp_servers = [\"linear\"]\n\n\
               [agents.implementation]\nexclude_mcp_servers = [\"playwright\"]\nno_context = true\n";

    // Execute
    let migrations: Vec<Migration> = [ConfigFile::Machine, ConfigFile::Manifest]
        .into_iter()
        .map(|file| migrate(file, old).expect("migration"))
        .collect();

    // Assert
    for migration in &migrations {
        assert!(!migration.text.contains("exclude_mcp_servers"), "{}", migration.text);
        assert!(
            migration.text.contains("# Spec roles.\n[agents.spec]\nuser_mcp_servers = [\"figma\"] # kept\n"),
            "{}",
            migration.text
        );
        let deletions = migration.changes.iter().filter(|change| change.contains("exclude_mcp_servers")).count();
        assert_eq!(deletions, 2, "{:?}", migration.changes);
    }
    let machine = DaemonConfig::parse(&migrations[0].text).expect("machine config");
    assert!(machine.agents[&Role::Implementation].no_context);
    let manifest = ProjectConfig::parse(&migrations[1].text).expect("manifest");
    assert_eq!(manifest.agents[&Role::Spec].user_mcp_servers, ["figma"]);
}

#[test]
fn migrate_drops_a_role_table_that_held_only_exclude_mcp_servers_and_keeps_an_empty_one() {
    // Setup
    let old = "[agents.spec]\nexclude_mcp_servers = [\"linear\"]\n\n[agents.implementation]\n";

    // Execute
    let migration = migrate(ConfigFile::Manifest, old).expect("migration");

    // Assert
    assert!(!migration.text.contains("[agents.spec]"), "{}", migration.text);
    assert!(migration.text.contains("[agents.implementation]"), "{}", migration.text);
    let manifest = ProjectConfig::parse(&migration.text).expect("manifest");
    assert!(manifest.agents.contains_key(&Role::Implementation));
}

#[test]
fn demiurge_table_and_show_rename_to_aeon_preserving_comments_and_bare_header() {
    // Setup
    let old = "# Top comment.\n\n# Aeon settings.\n[demiurge]\nshow = \"demiurge\" # focus agent\n";
    let bare = "[demiurge]\n";
    let aeon_show = "[aeon]\nshow = \"demiurge\"\n";

    // Execute
    let migrated_old = migrate(ConfigFile::Machine, old).expect("migrate old");
    let migrated_bare = migrate(ConfigFile::Machine, bare).expect("migrate bare");
    let migrated_show = migrate(ConfigFile::Machine, aeon_show).expect("migrate aeon show");

    // Assert
    let loaded = DaemonConfig::parse(&migrated_old.text).expect("loads");
    assert_eq!(loaded.interface.show, crate::aeon::ShownPane::Aeon);
    assert!(migrated_old.text.contains("# Aeon settings.\n[aeon]"), "{}", migrated_old.text);
    assert!(migrated_old.text.contains("[interface]"), "{}", migrated_old.text);
    assert!(migrated_old.text.contains("show = \"aeon\" # focus agent"), "{}", migrated_old.text);
    assert!(migrated_bare.text.contains("[aeon]"), "{}", migrated_bare.text);
    assert!(DaemonConfig::parse(&migrated_bare.text).expect("bare loads").aeon.is_some());
    assert_eq!(
        DaemonConfig::parse(&migrated_show.text).expect("show loads").interface.show,
        crate::aeon::ShownPane::Aeon
    );
}

#[test]
fn aeon_interface_settings_migrate_into_interface_table_keeping_bare_aeon() {
    // Setup
    let old = "[aeon]\nshow = \"aeon\"\ninterface_mode = \"night\"\n";

    // Execute
    let refused = DaemonConfig::parse(old).expect_err("removed").to_string();
    let migrated = migrate(ConfigFile::Machine, old).expect("migrate");
    let loaded = DaemonConfig::parse(&migrated.text).expect("loads");

    // Assert
    assert!(refused.contains("[aeon].show") && refused.contains("[interface]"), "{refused}");
    assert!(loaded.aeon.is_some());
    assert_eq!(loaded.interface.show, crate::aeon::ShownPane::Aeon);
    assert_eq!(loaded.interface.interface_mode, crate::aeon::InterfaceMode::Night);
}

#[test]
fn role_slots_with_demiurge_role_migrate_to_aeon_in_both_table_and_inline_forms() {
    // Setup
    let tables = "[aeon]\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\n\
                  [[role_slots]]\nrole = \"demiurge\"\nharness = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n";
    let inline = "role_slots = [{ role = \"demiurge\", harness = \"claude\", daytime_slots = 1, nighttime_slots = 1 }]\n\n\
                  [aeon]\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";

    // Execute
    let migrated_tables = migrate(ConfigFile::Machine, tables).expect("tables");
    let migrated_inline = migrate(ConfigFile::Machine, inline).expect("inline");

    // Assert
    assert_eq!(DaemonConfig::parse(&migrated_tables.text).expect("tables load").role_pool(&Role::Aeon).len(), 1);
    assert_eq!(DaemonConfig::parse(&migrated_inline.text).expect("inline loads").role_pool(&Role::Aeon).len(), 1);
    assert!(migrated_tables.text.contains("role = \"aeon\""), "{}", migrated_tables.text);
    assert!(migrated_inline.text.contains("role = \"aeon\""), "{}", migrated_inline.text);
}

#[test]
fn agents_demiurge_table_renames_to_agents_aeon_preserving_subtables() {
    // Setup
    let old = "[agents.demiurge]\nno_context = true\n\n[agents.demiurge.claude]\n";

    // Execute
    let machine = migrate(ConfigFile::Machine, old).expect("machine");
    let manifest = migrate(ConfigFile::Manifest, old).expect("manifest");

    // Assert
    let loaded_machine = DaemonConfig::parse(&machine.text).expect("machine loads");
    let loaded_manifest = ProjectConfig::parse(&manifest.text).expect("manifest loads");
    assert!(loaded_machine.agents[&Role::Aeon].no_context);
    assert!(loaded_machine.agents[&Role::Aeon].claude.is_some());
    assert!(loaded_manifest.agents[&Role::Aeon].no_context);
    assert!(loaded_manifest.agents[&Role::Aeon].claude.is_some());
}

#[test]
fn migrating_refuses_conflicting_demiurge_and_aeon_tables() {
    // Setup
    let both_top = "[demiurge]\n\n[aeon]\n";
    let both_agents = "[agents.demiurge]\nno_context = true\n\n[agents.aeon]\nno_context = false\n";

    // Execute
    let top_err = migrate(ConfigFile::Machine, both_top).expect_err("conflict").to_string();
    let agents_err = migrate(ConfigFile::Machine, both_agents).expect_err("conflict").to_string();

    // Assert
    assert!(top_err.contains("both [demiurge] and [aeon]"), "{top_err}");
    assert!(agents_err.contains("both [agents.demiurge] and [agents.aeon]"), "{agents_err}");
}

const OLDEST_MACHINE: &str = r#"worktree_base_dir = "/worktrees"
ci_repair_delay_minutes = 20

[[projects]]
repo = "acme/app"
path = "/app"

[[harnesses]]
name = "claude"
daytime_slots = 1
nighttime_slots = 1

[[strata]]
model = "llama.cpp/q"
serve = ["strata"]

[[routing]]
harness = "claude"

[[role_slots]]
role = "demiurge"
harness = "claude"
daytime_slots = 1
nighttime_slots = 1

[notify.discord]
user_id = "1"

[demiurge]
harness = "claude"
show = "demiurge"
spec_review_minutes = 30
review_passes = ["/simplify"]
thorough_priorities = ["p0", "p1"]

[agents.demiurge]
no_context = true

[agents.spec]
exclude_mcp_servers = ["linear"]

[defaults.review]
passes = ["/simplify"]

[archons.smith]
memory_max = "2G"
handoff_max_tokens = 300000

[archons.smith.budget]
max_wakes_per_day = 9
max_turn_secs = 60
"#;

const OLDEST_MANIFEST: &str = r#"[tracker]
project = "acme/1"
assignee = "@daemon"

[labels]
priority_0 = "now"
priority_1 = "next"

[spec]
destination = "issue"
review_minutes = 30

[agents.demiurge]
no_context = true

[agents.spec]
skills = ["~/skills/specs"]
exclude_mcp_servers = ["linear"]

[lint]
min_probability = 0.6

[review]
passes = ["Read the diff."]
"#;

#[test]
fn a_machine_config_and_a_manifest_that_need_every_rewrite_at_once_load_after_one_migration() {
    // Setup
    let files = [
        ConfigText { file: ConfigFile::Machine, name: "config.toml", text: OLDEST_MACHINE },
        ConfigText { file: ConfigFile::Manifest, name: "egregore.toml", text: OLDEST_MANIFEST },
    ];
    let unread: Vec<&str> = files
        .iter()
        .flat_map(|config| {
            let table: toml::Table = toml::from_str(config.text).expect("TOML");
            super::removals(config.file).filter(move |removal| (removal.found)(&table).is_none())
        })
        .filter(|removal| !matches!(removal.rewrite, super::Rewrite::ByHand))
        .map(|removal| removal.replacement)
        .collect();

    // Execute
    let migrations = super::migrate(&files, &[], &no_archon_files()).expect("migrates");
    let migrated =
        [ConfigText { text: &migrations[0].text, ..files[0] }, ConfigText { text: &migrations[1].text, ..files[1] }];
    let second = super::migrate(&migrated, &[], &no_archon_files()).expect("migrates again");

    // Assert
    let machine = DaemonConfig::parse(&migrations[0].text).expect("machine config");
    let manifest = ProjectConfig::parse(&migrations[1].text).expect("manifest");
    let after_another = ["move `show` and `interface_mode` to `[interface]`", "name the table [queue] instead"];
    assert_eq!(unread, after_another, "one needs [demiurge] renamed first, and one reads what [tracker] moves");
    assert!(second.iter().all(|migration| migration.changes.is_empty()), "{second:?}");
    assert_eq!(machine.interface.show, crate::aeon::ShownPane::Aeon);
    assert!(machine.agents[&Role::Aeon].no_context && machine.agents.contains_key(&Role::Spec));
    assert_eq!(manifest.review.thorough_priorities, ["now", "next"], "the moved names are the manifest's own");
    assert_eq!(manifest.review.passes.claude, ["Read the diff."], "the manifest's own list stays");
    assert_eq!(manifest.ci.repair_delay_minutes, 20);
    assert_eq!(manifest.lint.thresholds.passes_at(), Some(0.6));
}

mod properties {
    use proptest::prelude::*;

    use super::{ConfigFile, DaemonConfig, migrate};

    /// Any combination of retired top-level keys and tables, each in the form an old machine config wrote it.
    fn old_machine_config() -> impl Strategy<Value = (String, Option<u32>, Option<u32>)> {
        let keys = prop::sample::subsequence(vec!["poll_interval_secs = 300\n", "worktree_base_dir = \"/w\"\n"], 0..=2);
        let tables = prop::sample::subsequence(
            vec![
                "[[projects]]\nrepo = \"a/b\"\npath = \"/r\"\n",
                "[[projects]]\nrepo = \"a/c\"\npath = \"/s\"\n",
                "[[strata]]\nmodel = \"llama.cpp/q\"\nserve = [\"s\"]\n",
                "[[routing]]\nharness = \"claude\"\n",
                "[notify.discord]\nuser_id = \"1\"\n",
                "[demiurge]\nharness = \"claude\"\nshow = \"demiurge\"\nspec_review_minutes = 30\n",
                "[agents.demiurge]\nno_context = true\nexclude_mcp_servers = [\"linear\"]\n",
                "[defaults.review]\npasses = [\"/simplify\"]\n",
                "[archons.smith]\nmemory_max = \"2G\"\ntasks_max = 8\n",
                "[archons.scribe]\ncpu_quota = \"50%\"\n",
            ],
            0..=10,
        );
        let harness = "[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n";
        let wakes = prop::option::of(0_u32..500);
        let writes = prop::option::of(0_u32..200);
        let turn = prop::option::of(1_u64..3600);
        let usd = prop::option::of(1_u32..500);
        let empty_budget = any::<bool>();
        let existing_wakes = prop::option::of(0_u32..500);
        let handoff = prop::option::of((1_u64..2_000_000, 1_u64..2_000_000));
        (keys, tables, wakes, writes, turn, usd, empty_budget, existing_wakes, handoff).prop_map(
            move |(keys, tables, wakes, writes, turn, usd, empty_budget, existing_wakes, handoff)| {
                let mut archon_lines = Vec::new();
                if let Some(value) = existing_wakes {
                    archon_lines.push(format!("agent_wakes_per_day = {value}\n"));
                }
                if let Some((warn, max)) = handoff {
                    archon_lines.push(format!("handoff_warn_tokens = {warn}\nhandoff_max_tokens = {max}\n"));
                }
                let archon_section = if archon_lines.is_empty() {
                    String::new()
                } else {
                    format!("[archons.herald]\n{}", archon_lines.concat())
                };
                let mut budget_lines = Vec::new();
                if let Some(value) = wakes {
                    budget_lines.push(format!("max_wakes_per_day = {value}\n"));
                }
                if let Some(value) = writes {
                    budget_lines.push(format!("max_writes_per_hour = {value}\n"));
                }
                if let Some(value) = turn {
                    budget_lines.push(format!("max_turn_secs = {value}\n"));
                }
                if let Some(cents) = usd {
                    budget_lines.push(format!("max_budget_usd = {cents}.5\n"));
                }
                let budget_section = if !budget_lines.is_empty() || empty_budget {
                    format!("[archons.herald.budget]\n{}", budget_lines.concat())
                } else {
                    String::new()
                };
                (
                    format!("{}{harness}{}{archon_section}{budget_section}", keys.concat(), tables.concat()),
                    existing_wakes,
                    wakes,
                )
            },
        )
    }

    proptest! {
        #[test]
        fn any_mix_of_retired_settings_migrates_once_to_a_config_that_loads(
            (old, existing_wakes, old_wakes) in old_machine_config()
        ) {
            // Execute
            let first = migrate(ConfigFile::Machine, &old).expect("first migration");
            let second = migrate(ConfigFile::Machine, &first.text).expect("second migration");

            // Assert
            let parsed = DaemonConfig::parse(&first.text).expect("migrated config loads");
            prop_assert!(!first.text.contains("budget"), "{}", first.text);
            prop_assert_eq!(&second.text, &first.text);
            prop_assert!(second.changes.is_empty(), "{:?}", second.changes);
            if let Some(expected) = existing_wakes.or(old_wakes) {
                let herald = parsed.archons.iter().find(|a| a.name == "herald").expect("herald");
                prop_assert_eq!(herald.agent_wakes_per_day, expected);
            }
        }
    }
}

#[test]
fn a_lint_floor_migrates_to_thresholds_that_fail_below_it_and_keeps_its_comments() {
    // Setup
    let old = "[lint]\n# Benched.\nmin_probability = 0.6 # floor\nfallback = \"local\"\n";
    let refused = ProjectConfig::parse(old).expect_err("removed key").to_string();

    // Execute
    let migration = migrate(ConfigFile::Manifest, old).expect("migrates");
    let loaded = ProjectConfig::parse(&migration.text).expect("manifest").lint;

    // Assert
    assert!(refused.contains("lint.min_probability") && refused.contains("thresholds"), "{refused}");
    assert!(migration.text.contains("# Benched.\nthresholds = ["), "{}", migration.text);
    assert!(migration.text.contains("] # floor\n"), "{}", migration.text);
    assert_eq!([0.6, 0.59].map(|confidence| loaded.thresholds.judge(confidence)), [LintResult::Pass, LintResult::Fail]);
    assert_eq!(loaded.fallback, LintFallback::Local);
}

#[test]
fn a_lint_floor_beside_thresholds_is_only_deleted() {
    // Setup
    let old = "[lint]\nmin_probability = 0.6\nthresholds = [{ at_least = 0, result = \"warn\" }]\n";

    // Execute
    let migration = migrate(ConfigFile::Manifest, old).expect("migrates");
    let loaded = ProjectConfig::parse(&migration.text).expect("manifest").lint;

    // Assert
    assert!(!migration.text.contains("min_probability"), "{}", migration.text);
    assert_eq!(loaded.thresholds.judge(0.1), LintResult::Warn);
    assert!(migration.changes.iter().any(|change| change.contains("already sets it")), "{:?}", migration.changes);
}

proptest::proptest! {
    #[test]
    fn a_migrated_lint_floor_parses_back_as_that_floor(permille in 1u32..=1000) {
        // Setup
        let floor = f64::from(permille) / 1000.0;
        let old = format!("[lint]\nmin_probability = {floor}\n");

        // Execute
        let migration = migrate(ConfigFile::Manifest, &old).expect("migrates");
        let loaded = ProjectConfig::parse(&migration.text).expect("manifest").lint;

        // Assert
        proptest::prop_assert_eq!(loaded.thresholds.passes_at(), Some(floor));
    }
}

/// Returns the self-review steps a migrated file gives every project.
fn migrated_passes(file: ConfigFile, migrated: &str) -> ReviewPasses {
    let manifest = match file {
        ConfigFile::Machine => {
            let defaults = DaemonConfig::parse(migrated).expect("machine config").defaults;
            ProjectConfig::layered("", &defaults)
        }
        ConfigFile::Manifest | ConfigFile::Archon => ProjectConfig::parse(migrated),
    };
    manifest.expect("manifest").review.passes
}

#[test]
fn a_passes_list_with_a_command_becomes_the_claude_list_and_keeps_its_comments() {
    // Setup
    let old = "default_branch = \"trunk\"\n\n[review]\nmax_diff_lines = 300\n\n# Agreed in review.\n\
               passes = [\"/simplify\", \"Think.\"] # both\nauto_merge = \"squash\"\n\n[ci]\nmax_repair_attempts = 3\n";
    let refused = ProjectConfig::parse(old).expect_err("one list").to_string();

    // Execute
    let migration = migrate(ConfigFile::Manifest, old).expect("migrates");

    // Assert
    assert!(refused.contains("review.passes") && refused.contains("egregore config migrate"), "{refused}");
    assert_eq!(
        migration.text,
        format!(
            "{MANIFEST_SCHEMA_LINE}default_branch = \"trunk\"\n\n[review]\nmax_diff_lines = 300\n\
             auto_merge = \"squash\"\n\n# Agreed in review.\n[review.passes]\n\
             claude = [\"/simplify\", \"Think.\"] # both\n\n[ci]\nmax_repair_attempts = 3\n"
        )
    );
    assert!(
        migration.changes[0].contains("claude only") && migration.changes[0].contains("antigravity and pi now use")
    );
}

#[test]
fn a_passes_list_in_words_or_an_empty_one_goes_to_every_harness() {
    for steps in [vec!["Think.".to_owned()], Vec::new()] {
        // Setup
        let old = format!("[review]\npasses = {steps:?}\n");

        // Execute
        let migration = migrate(ConfigFile::Manifest, &old).expect("migrates");

        // Assert
        let every = ReviewPasses { claude: steps.clone(), antigravity: steps.clone(), pi: steps };
        assert_eq!(migrated_passes(ConfigFile::Manifest, &migration.text), every);
        assert!(migration.changes[0].contains("claude, antigravity, and pi"), "{:?}", migration.changes);
    }
}

#[test]
fn a_schema_line_above_a_passes_list_stays_the_first_line_and_is_not_repeated() {
    // Setup
    let old = "#:schema ./manifest.schema.json\n# Ours.\nreview.passes = [\"/a\"]\ndefault_branch = \"trunk\"\n";

    // Execute
    let migration = migrate(ConfigFile::Manifest, old).expect("migrates");

    // Assert
    assert_eq!(
        migration.text,
        "#:schema ./manifest.schema.json\ndefault_branch = \"trunk\"\n\n# Ours.\n[review.passes]\nclaude = [\"/a\"]\n"
    );
}

#[test]
fn a_default_passes_list_migrates_in_a_machine_config_that_also_has_handoff_tokens() {
    // Setup
    let old = "[archons.smith]\nhandoff_max_tokens = 300000\n\n[defaults.review]\npasses = [\"/a\"]\n";

    // Execute
    let migration = migrate(ConfigFile::Machine, old).expect("migrates");

    // Assert
    assert_eq!(migrated_passes(ConfigFile::Machine, &migration.text).claude, ["/a"]);
    assert!(migration.text.contains("context_limit = 300000"), "{}", migration.text);
}

#[test]
fn a_passes_list_of_anything_but_strings_is_refused_by_its_type() {
    // Execute
    let refused = ProjectConfig::parse("[review]\npasses = [1]\n").expect_err("a number").to_string();

    // Assert
    assert!(!refused.contains("egregore config migrate"), "{refused}");
}

proptest::proptest! {
    #[test]
    fn a_passes_list_migrates_once_from_any_file_and_table_form(
        file in proptest::sample::select(vec![ConfigFile::Machine, ConfigFile::Manifest]),
        form in 0_usize..3,
        steps in proptest::collection::vec("(/[a-z]{1,8}( (low|high))?|[A-Z][a-z# ]{0,12}\\.)", 0..4),
    ) {
        // Setup
        let review = match file {
            ConfigFile::Machine => "defaults.review",
            ConfigFile::Manifest | ConfigFile::Archon => "review",
        };
        let old = match form {
            0 => format!("[{review}]\nmax_diff_lines = 300\npasses = {steps:?}\n"),
            1 => format!("{review}.max_diff_lines = 300\n{review}.passes = {steps:?}\n"),
            _ => format!("{review} = {{ max_diff_lines = 300, passes = {steps:?} }}\n"),
        };

        // Execute
        let first = migrate(file, &old).expect("first migration");
        let second = migrate(file, &first.text).expect("second migration");

        // Assert
        let passes = migrated_passes(file, &first.text);
        let others = if steps.iter().any(|step| step.starts_with('/')) { ReviewPasses::default().pi } else { steps.clone() };
        proptest::prop_assert_eq!(&passes.claude, &steps);
        proptest::prop_assert_eq!(&passes.pi, &others);
        proptest::prop_assert_eq!(&passes.antigravity, &others);
        proptest::prop_assert_eq!(second.text, first.text);
        proptest::prop_assert!(second.changes.is_empty(), "{:?}", second.changes);
    }
}

#[test]
fn the_four_priority_keys_become_one_list_in_place_and_keep_their_comments() {
    // Setup
    let old = "default_branch = \"trunk\"\n\n# Ours.\n[labels]\nduplicate = \"solved\"\n\n# Agreed in March.\n\
               priority_0 = \"urgent\" # drop everything\n# Rarely used.\npriority_2 = \"later\"\n\n[review]\n\
               thorough_priorities = [\"P0\", \"security\", \"p1\"] # both\n\n[queue]\npriority = [\"urgent\", \"p1\"]\n";
    let refused = ProjectConfig::parse(old).expect_err("old keys").to_string();

    // Execute
    let migration = migrate(ConfigFile::Manifest, old).expect("migrates");

    // Assert
    assert!(refused.contains("labels.priority_0") && refused.contains("egregore config migrate"), "{refused}");
    assert_eq!(
        migration.text,
        format!(
            "{MANIFEST_SCHEMA_LINE}default_branch = \"trunk\"\n\n# Ours.\n[labels]\nduplicate = \"solved\"\n\n\
             # Agreed in March.\n# urgent: drop everything\n# Rarely used.\n\
             priority = [\"urgent\", \"p1\", \"later\", \"p3\"]\n\n[review]\n\
             thorough_priorities = [\"urgent\", \"security\", \"p1\"] # both\n\n[queue]\npriority = [\"urgent\", \"p1\"]\n"
        )
    );
    assert_eq!(
        migration.changes[..2],
        [
            "Replaced labels.priority_0, labels.priority_2 with [labels] priority = [\"urgent\", \"p1\", \"later\", \"p3\"].",
            "Replaced P0 with urgent in [review] thorough_priorities.",
        ]
    );
}

#[test]
fn a_manifest_on_linear_drops_the_priority_keys_and_takes_linears_names() {
    // Setup
    let old = "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n\n[labels]\npriority_0 = \"now\"\npriority_1 = \"next\"\n\n\
               [queue]\npriority = [\"now\", \"p3\"]\n\n[review]\nthorough_priorities = [\"p0\", \"p1\"]\n";

    // Execute
    let migration = migrate(ConfigFile::Manifest, old).expect("migrates");

    // Assert
    assert_eq!(
        migration.text,
        format!(
            "{MANIFEST_SCHEMA_LINE}[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n\n\
             [queue]\npriority = [\"Urgent\", \"Low\"]\n\n[review]\nthorough_priorities = [\"Urgent\", \"High\"]\n"
        )
    );
    assert_eq!(
        migration.changes[..3],
        [
            "Deleted labels.priority_0, labels.priority_1, because a project on Linear uses Linear's own priorities.",
            "Replaced now with Urgent, p3 with Low in [queue] priority.",
            "Replaced p0 with Urgent, p1 with High in [review] thorough_priorities.",
        ]
    );
}

#[test]
fn a_manifest_on_linear_without_priority_keys_still_swaps_the_default_names() {
    for (table, key) in [("queue", "priority"), ("review", "thorough_priorities")] {
        // Setup
        let old = format!("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n[{table}]\n{key} = [\"p1\"]\n");
        let refused = ProjectConfig::parse(&old).expect_err("an old name").to_string();

        // Execute
        let migration = migrate(ConfigFile::Manifest, &old).expect("migrates");

        // Assert
        assert!(refused.contains(&format!("\"p1\" in {table}.{key} on Linear")), "{refused}");
        assert!(migration.text.ends_with(&format!("{key} = [\"High\"]\n")), "{}", migration.text);
    }
}

#[test]
fn a_priority_key_beside_the_list_is_only_deleted() {
    // Setup
    let old = "[labels]\npriority = [\"urgent\", \"later\"]\npriority_3 = \"low\"\n[review]\nthorough_priorities = [\"p0\"]\n";

    // Execute
    let migration = migrate(ConfigFile::Manifest, old).expect("migrates");

    // Assert
    let config = ProjectConfig::parse(&migration.text).expect("manifest");
    assert_eq!(config.labels.priorities(), ["urgent", "later"]);
    assert_eq!(config.review.thorough_priorities, ["p0"]);
    assert_eq!(migration.changes[0], "Deleted labels.priority_3, because [labels] priority already sets the list.");
}

#[test]
fn a_priority_key_that_is_not_a_string_cannot_migrate() {
    // Execute
    let refused = migrate(ConfigFile::Manifest, "[labels]\npriority_2 = 2\n").expect_err("a number").to_string();

    // Assert
    assert!(refused.contains("labels.priority_2 is not a string"), "{refused}");
}

#[test]
fn priorities_moved_from_the_machine_config_take_the_names_of_each_manifest() {
    // Setup
    let machine = "[demiurge]\nharness = \"claude\"\nthorough_priorities = [\"p1\", \"security\"]\n\n\
                   [harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"opus\"\n";
    let manifests = [
        "[labels]\npriority_1 = \"soon\"\n",
        "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n",
        "default_branch = \"trunk\"\n",
    ];
    let files: Vec<ConfigText<'_>> =
        std::iter::once(ConfigText { file: ConfigFile::Machine, name: "machine", text: machine })
            .chain(manifests.map(|text| ConfigText { file: ConfigFile::Manifest, name: "manifest", text }))
            .collect();

    // Execute
    let migrations = super::migrate(&files, &[], &no_archon_files()).expect("migrates");

    // Assert
    let thorough: Vec<Vec<String>> = migrations[1..]
        .iter()
        .map(|migration| ProjectConfig::parse(&migration.text).expect("manifest").review.thorough_priorities)
        .collect();
    assert_eq!(thorough, [["soon", "security"], ["High", "security"], ["p1", "security"]]);
}

proptest::proptest! {
    #[test]
    fn priority_keys_migrate_once_from_any_table_form_and_keep_their_positions(
        // The prefix keeps the names of the four keys and `p0` to `p3` different, as the old manifest required.
        set in proptest::array::uniform4(proptest::option::of("[a-z ]{0,5}[a-z]")),
        on_linear in proptest::sample::select(vec![true, false]),
        form in 0_usize..3,
        picked in proptest::sample::subsequence(vec![0_usize, 1, 2, 3], 1..=4),
        thorough in proptest::sample::subsequence(vec![0_usize, 1, 2, 3], 0..=4),
    ) {
        // Setup
        let own: Vec<String> = set
            .iter()
            .enumerate()
            .map(|(position, name)| name.as_ref().map_or_else(|| format!("p{position}"), |name| format!("{position}{name}")))
            .collect();
        let keys: Vec<String> = set
            .iter()
            .zip(&own)
            .enumerate()
            .filter(|(_, (set, _))| set.is_some())
            .map(|(position, (_, name))| format!("priority_{position} = {name:?}"))
            .collect();
        let labels = match form {
            0 => format!("[labels]\n{}\n", keys.join("\n")),
            1 => keys.iter().map(|key| format!("labels.{key}\n")).collect(),
            _ => format!("labels = {{ {} }}\n", keys.join(", ")),
        };
        let tracker = if on_linear { "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n" } else { "" };
        let named = |positions: &[usize], names: &[String]| -> Vec<String> {
            positions.iter().map(|position| names[*position].clone()).collect()
        };
        let canonical: Vec<String> = (0..4).map(|position| format!("p{position}")).collect();
        let old = format!(
            "{labels}{tracker}[queue]\npriority = {:?}\n[review]\nthorough_priorities = {:?}\n",
            named(&picked, &own),
            named(&thorough, &canonical),
        );

        // Execute
        let first = migrate(ConfigFile::Manifest, &old).expect("first migration");
        let second = migrate(ConfigFile::Manifest, &first.text).expect("second migration");

        // Assert
        let config = ProjectConfig::parse(&first.text).expect("manifest");
        let expected: Vec<String> =
            if on_linear { ["Urgent", "High", "Medium", "Low"].map(str::to_owned).to_vec() } else { own };
        proptest::prop_assert_eq!(config.labels.priorities(), &expected[..]);
        let picked: Vec<Priority> = picked.into_iter().map(Priority::Position).collect();
        let filter = config.queue_filter();
        proptest::prop_assert_eq!(filter.priorities(), &picked[..]);
        proptest::prop_assert_eq!(config.review.thorough_priorities, named(&thorough, &expected));
        proptest::prop_assert_eq!(second.text, first.text);
        proptest::prop_assert!(second.changes.is_empty(), "{:?}", second.changes);
    }
}

#[test]
fn a_review_min_probability_is_refused_with_what_to_write_and_config_migrate_leaves_it() {
    for (file, old, named) in [
        (ConfigFile::Manifest, "[review]\nmin_probability = 0.9\n", "review.min_probability"),
        (ConfigFile::Machine, "[defaults.review]\nmin_probability = 0.9\n", "defaults.review.min_probability"),
    ] {
        // Execute
        let loaded = crate::edit::check(file, old, &no_archon_files());
        let refused = loaded.expect_err("removed key").to_string();
        let migrated = migrate(file, old).expect_err("no rewrite").to_string();

        // Assert
        for part in [named, "[review] thresholds", "[triage] thresholds"] {
            assert!(refused.contains(part) && migrated.contains(part), "{refused}\n{migrated}");
        }
        assert!(!refused.contains("config migrate"), "{refused}");
    }
}
