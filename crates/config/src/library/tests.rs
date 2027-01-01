use std::fs;
use std::path::{Path, PathBuf};

use super::{Shelf, user_servers};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("egregore-library-{name}-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).expect("scratch directory");
    fs::canonicalize(dir).expect("canonical scratch directory")
}

fn skill(dir: &Path, description: &str) {
    fs::create_dir_all(dir).expect("skill directory");
    fs::write(dir.join("SKILL.md"), format!("---\nname: x\ndescription: {description}\n---\n# X\n")).expect("skill");
}

#[test]
fn a_skill_keeps_the_path_that_the_config_gives_it_and_is_listed_once() {
    // Setup
    let home = scratch("skills");
    skill(&home.join(".claude/skills/prose"), "Cuts filler.");
    skill(&home.join(".claude/skills/tests"), "Writes tests.");
    let declared = [home.join(".claude/skills/prose").display().to_string()];

    // Execute
    let skills = Shelf::Home(&home).skills(&declared);
    let names = Shelf::Home(&home).skill_names(&declared);

    // Assert
    let listed: Vec<_> =
        skills.iter().map(|skill| (skill.name.as_str(), skill.description.as_str(), skill.path.as_str())).collect();
    assert_eq!(
        listed,
        [("prose", "Cuts filler.", declared[0].as_str()), ("tests", "Writes tests.", "~/.claude/skills/tests")]
    );
    assert_eq!(names, ["prose", "tests"]);
}

#[test]
fn a_command_is_a_markdown_file_named_from_the_repository_root() {
    // Setup
    let root = scratch("commands");
    fs::create_dir_all(root.join(".agents/commands")).expect("commands");
    fs::write(root.join(".agents/commands/ship.md"), "Ship it.\n").expect("command");
    fs::write(root.join(".agents/commands/notes.txt"), "no command\n").expect("file");

    // Execute
    let commands = Shelf::Project { root: &root, home: &root }.commands(&[]);

    // Assert
    let listed: Vec<_> = commands.iter().map(|command| (command.name.as_str(), command.path.as_str())).collect();
    assert_eq!(listed, [("ship", ".agents/commands/ship.md")]);
}

#[test]
fn only_the_names_of_the_operators_servers_are_read() {
    // Setup
    let home = scratch("servers");
    let setup = r#"{"mcpServers": {"tracker": {"env": {"TOKEN": "hush"}}, "docs": {}}, "other": 1}"#;
    fs::write(home.join(".claude.json"), setup).expect("setup");

    // Execute
    let servers = user_servers(&home);

    // Assert
    assert_eq!(servers, ["docs", "tracker"]);
}
