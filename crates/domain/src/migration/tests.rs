use super::{ConfigFile, ConfigText, Migration};
use crate::config::ProjectConfig;
use crate::daemon::DaemonConfig;
use crate::daemon::roles::Role;
use crate::error::Result;

/// Migrates `text` alone.
fn migrate(file: ConfigFile, text: &str) -> Result<Migration> {
    let mut migrations = super::migrate(&[ConfigText { file, name: "the file", text }])?;
    Ok(migrations.remove(0))
}

/// The TECHNICOLOR machine config of 2026-12-11, with private values replaced.
const TECHNICOLOR: &str = r#"# Multi-project configuration for `egregore run`.

poll_interval_secs = 300
digest_hour = 6

[digest]
enabled = true
hour = 7
to = "maintainer@example.com"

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
    assert_eq!(config.digest.hour, Some(7), "[digest].hour wins over digest_hour, as it did");
    let chain: Vec<String> = config.demiurge_chain().iter().map(|c| format!("{}/{}", c.harness, c.model)).collect();
    assert_eq!(chain, ["antigravity/gemini-4-neon-low"]);
    assert!(migration.text.contains("# Claude by day and night.\n[harnesses.claude]"), "{}", migration.text);
    assert!(migration.text.contains("[projects.\"xarillian/egregore\"]"), "{}", migration.text);
    assert!(migration.text.contains("# [[routing]]\n# issue_type = \"Docs\""), "{}", migration.text);
    assert_eq!(migration.changes.len(), 8, "{:?}", migration.changes);
}

#[test]
fn a_config_with_nothing_removed_comes_back_unchanged() {
    // Setup
    let current = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";

    // Execute
    let migration = migrate(ConfigFile::Machine, current).expect("migration");

    // Assert
    assert_eq!(migration.text, current);
    assert!(migration.changes.is_empty());
}

#[test]
fn every_removed_machine_key_fails_to_load_and_names_the_command() {
    // Setup
    let removed = [
        "[[projects]]\nrepo = \"a/b\"\npath = \"/r\"\n",
        "[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
        "[[strata]]\nmodel = \"llama.cpp/q\"\nserve = [\"s\"]\n",
        "[[routing]]\nharness = \"claude\"\n",
        "digest_hour = 7\n",
        "worktree_base_dir = \"/w\"\n",
        "[demiurge]\nharness = \"claude\"\n",
        "[demiurge.models]\nclaude = [\"opus\"]\n",
    ];

    // Execute
    let errors: Vec<String> =
        removed.iter().map(|text| DaemonConfig::parse(text).expect_err(text).to_string()).collect();

    // Assert
    for error in &errors {
        assert!(error.contains("no longer reads") && error.contains("egregore config migrate"), "{error}");
    }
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
        "digest_hour = 7\n".to_owned(),
        "worktree_base_dir = \"/w\"\n".to_owned(),
        format!("{harness}[demiurge]\nharness = \"claude\"\n"),
        format!("{harness}[demiurge.models]\nclaude = [\"opus\"]\n"),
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
    assert_eq!(migration.text, "# work laptop checkout\n[projects.\"a/b\"]  # main\npath = \"/r\"\n");
}

#[test]
fn digest_hour_moves_into_the_digest_table_when_it_sets_no_hour() {
    // Execute
    let migration = migrate(ConfigFile::Machine, "digest_hour = 6\n").expect("migration");

    // Assert
    assert_eq!(DaemonConfig::parse(&migration.text).expect("config").digest.hour, Some(6));
    assert_eq!(migration.changes, ["Moved digest_hour to [digest].hour."]);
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
        config.demiurge_chain().into_iter().map(|c| (c.harness, c.model, c.mode)).collect();
    assert_eq!(
        chain,
        [
            ("antigravity".to_owned(), "gemini-neon".to_owned(), Some("orchestrator".to_owned())),
            ("claude".to_owned(), "fable".to_owned(), None),
            ("claude".to_owned(), "opus".to_owned(), None),
        ]
    );
    assert_eq!(config.demiurge.as_ref().expect("[demiurge]").effort, "high");
    assert_eq!(config.role_pool(Role::Demiurge).len(), 3);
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
        .demiurge_chain()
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
    assert!(refused.contains("[[role_slots]] entries with role = \"demiurge\""), "{refused}");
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
    let chain = DaemonConfig::parse(&migration.text).expect("config").demiurge_chain();
    assert_eq!(chain.iter().map(|c| c.model.as_str()).collect::<Vec<_>>(), ["sonnet"]);
}

#[test]
fn removed_tracker_keys_move_to_pickup() {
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
    let pickup = ProjectConfig::parse(&migration.text).expect("manifest").pickup_filter();
    assert!(format!("{pickup:?}").contains("acme/3"), "{pickup:?}");
    assert!(migration.text.contains("assignee = [\"@daemon\"]"), "{}", migration.text);
}

#[test]
fn a_gitlab_tracker_project_has_nowhere_to_go() {
    // Setup
    let old = "[tracker]\nkind = \"gitlab\"\nproject = \"group/app\"\n";

    // Execute
    let refused = migrate(ConfigFile::Manifest, old).expect_err("gitlab").to_string();

    // Assert
    assert!(refused.contains("set [pickup] labels or raw by hand"), "{refused}");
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
    let migrations = super::migrate(&files).expect("migration");

    // Assert
    let machine = DaemonConfig::parse(&migrations[0].text).expect("machine config");
    let manifest = ProjectConfig::parse(&migrations[1].text).expect("manifest");
    assert_eq!(machine.agents[&Role::Spec].context_files, ["~/.agents/build/AGENTS.md"]);
    assert_eq!(machine.agents[&Role::Demiurge].context_files, ["~/.agents/build/AGENTS.md"]);
    let hooks = machine.agents[&Role::Implementation].antigravity.as_ref().and_then(|agy| agy.hooks.as_deref());
    assert_eq!(hooks, Some("/etc/agy/hooks.json"));
    assert_eq!(manifest.agents[&Role::Spec].skills, ["skills/truesight"]);
    assert!(manifest.agents[&Role::Spec].context_files.is_empty());
    assert!(!manifest.agents.contains_key(&Role::Demiurge), "an emptied role table goes");
    assert!(!manifest.agents.contains_key(&Role::Implementation), "an emptied harness table goes too");
    assert_eq!(
        migrations[0].changes,
        [
            "Added ~/.agents/build/AGENTS.md to [agents.demiurge] context_files, from egregore.toml.",
            "Added /etc/agy/hooks.json to [agents.implementation] antigravity.hooks, from egregore.toml.",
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
    let refused = super::migrate(&files).expect_err("nowhere to go").to_string();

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
    let migrations = super::migrate(&files).expect("migration");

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
    super::migrate(&files).expect_err("refused").to_string()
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
    assert!(refused.contains("config.toml: agents.demiurge in the machine config is not a table"), "{refused}");
}

#[test]
fn a_file_that_cannot_migrate_names_itself() {
    // Setup
    let files = [
        ConfigText { file: ConfigFile::Machine, name: "config.toml", text: "digest_hour = 6\n" },
        ConfigText { file: ConfigFile::Manifest, name: "egregore.toml", text: "[tracker\n" },
    ];

    // Execute
    let refused = super::migrate(&files).expect_err("broken manifest").to_string();

    // Assert
    assert!(refused.starts_with("Configuration error: egregore.toml: cannot migrate"), "{refused}");
}
