//! Runs `egregore template show` as a subprocess against a project, a worktree of it, and a machine.

use crate::isolated;
use crate::support::{stderr, stdout};

use std::io;
use std::path::{Path, PathBuf};
use std::process::Output;

use egregore_factory_rules::templates::{PULL_REQUEST, SNAG};
use egregore_test_support::git::TempRepo;

/// Prints the template `name` of the checkout at `repo_path`, on a machine whose home is `home`.
fn show(home: &Path, repo_path: &Path, name: &str) -> io::Result<Output> {
    isolated::egregore(home).args(["template", "show", name, "--repo-path"]).arg(repo_path).output()
}

fn home_of(project: &TempRepo) -> PathBuf {
    project.path.join("home")
}

#[test]
fn show_prints_the_template_alone_on_stdout_and_its_source_on_stderr() {
    // Setup
    let project = TempRepo::new("template-show").expect("project");
    project.git(&["init", "--quiet"]).expect("repository");
    let home = home_of(&project);

    // Execute
    let shipped = show(&home, &project.path, "snag").expect("run egregore");
    project.write("home/.config/egregore/templates/snag.md", "{{summary}}\n").expect("machine template");
    let machine = show(&home, &project.path, "snag").expect("run egregore");

    // Assert
    assert_eq!(stdout(&shipped), SNAG.shipped());
    assert_eq!(stderr(&shipped), "From the template that egregore ships\n");
    assert_eq!(stdout(&machine), "{{summary}}\n");
    assert!(stderr(&machine).ends_with("egregore/templates/snag.md\n"), "{machine:?}");
}

#[test]
fn show_fills_in_a_persons_placeholders_and_leaves_egregores_as_written() {
    // Setup
    let project = TempRepo::new("template-placeholders").expect("project");
    project.git(&["init", "--quiet"]).expect("repository");
    let home = home_of(&project);
    project
        .write("home/.config/egregore/templates/placeholders.ftl", "team = Everyone\nsite = Home\n")
        .expect("machine");
    project.write(".agents/templates/placeholders.ftl", "team = Platform\n").expect("project placeholders");
    project.write(".agents/templates/snag.md", "{{team}} at {{site}}: {{summary}}\n").expect("template");

    // Execute
    let shown = show(&home, &project.path, "snag").expect("run egregore");

    // Assert
    assert_eq!(stdout(&shown), "Platform at Home: {{summary}}\n", "{shown:?}");
}

#[test]
fn a_worktree_gives_its_own_pull_request_template_and_the_main_checkouts_snag_template() {
    // Setup
    let project = TempRepo::new("template-worktree").expect("project");
    project.write("README.md", "app").expect("file");
    project.init_git_with_base("main").expect("repository");
    project.git(&["worktree", "add", "--quiet", "-b", "feature", "wt"]).expect("worktree");
    for (checkout, text) in [("", "main"), ("wt/", "branch")] {
        project.write(&format!("{checkout}.agents/templates/snag.md"), text).expect("snag");
        project.write(&format!("{checkout}.github/pull_request_template.md"), text).expect("pull request");
    }

    let unreadable_manifest = "[lint]\nmin_probability = 0.9\n";
    project.write(".agents/egregore.toml", unreadable_manifest).expect("manifest of the main checkout");
    project.write("wt/.agents/egregore.toml", "").expect("manifest of the worktree");

    // Execute
    let shown = ["pull-request", "snag"]
        .map(|name| show(&home_of(&project), &project.path.join("wt"), name).expect("run egregore"));

    // Assert
    assert_eq!(shown.map(|output| stdout(&output)), ["branch", "main"]);
}

#[test]
fn a_subdirectory_gives_the_template_of_its_checkout() {
    // Setup
    let project = TempRepo::new("template-subdirectory").expect("project");
    project.git(&["init", "--quiet"]).expect("repository");
    project.write(".agents/egregore.toml", "[forge]\nkind = \"gitlab\"\n").expect("manifest");
    project.write(".gitlab/merge_request_templates/Default.md", "# Ours\n").expect("template");
    project.write("src/lib.rs", "").expect("subdirectory");

    // Execute
    let shown = show(&home_of(&project), &project.path.join("src"), "pull-request").expect("run egregore");

    // Assert
    assert_eq!(stdout(&shown), "# Ours\n", "{shown:?}");
}

#[test]
fn a_worktree_without_the_manifest_reads_the_template_of_the_forge_that_the_main_checkout_names() {
    // Setup
    let project = TempRepo::new("template-untracked").expect("project");
    project.write(".gitlab/merge_request_templates/Default.md", "# Ours\n").expect("template");
    project.init_git_with_base("main").expect("repository");
    project.write(".agents/egregore.toml", "[forge]\nkind = \"gitlab\"\n").expect("untracked manifest");
    project.git(&["worktree", "add", "--quiet", "-b", "feature", "wt"]).expect("worktree");

    // Execute
    let shown = show(&home_of(&project), &project.path.join("wt"), "pull-request").expect("run egregore");

    // Assert
    assert_eq!(stdout(&shown), "# Ours\n", "{shown:?}");
}

#[test]
fn diagnose_names_the_file_that_each_template_comes_from() {
    // Setup
    let project = TempRepo::new("template-diagnose").expect("project");
    project.write(".agents/egregore.toml", "").expect("manifest");
    project.write(".agents/templates/snag.md", "{{summary}} {{nobody}}\n").expect("template");
    project.init_git_with_base("main").expect("repository");

    // Execute
    let diagnosed = isolated::egregore(&home_of(&project))
        .args(["diagnose", "--repo-path"])
        .arg(&project.path)
        .output()
        .expect("run egregore");

    // Assert
    let printed = stdout(&diagnosed);
    let line = |check: &str| printed.lines().find(|line| line.contains(check)).unwrap_or_default().to_owned();
    assert!(line("template:pull-request").contains("the template that egregore ships"), "{printed}");
    assert!(line("template:comment-signature").contains("the template that egregore ships"), "{printed}");
    let snag = line("template:snag");
    assert!(snag.contains("WARN") && snag.contains("`{{nobody}}`") && snag.contains("templates/snag.md"), "{printed}");
}

#[test]
fn an_unknown_name_is_refused_with_the_names_there_are() {
    // Setup
    let project = TempRepo::new("template-unknown").expect("project");

    // Execute
    let refused = show(&home_of(&project), &project.path, "issue").expect("run egregore");

    // Assert
    assert!(!refused.status.success());
    assert!(stderr(&refused).contains("pull-request, snag, comment-signature"), "{refused:?}");
    assert!(PULL_REQUEST.name() == "pull-request" && refused.stdout.is_empty(), "{refused:?}");
}
