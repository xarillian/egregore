use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use egregore_contracts::git::git_in;

use super::{
    COMMENT_SIGNATURE, PULL_REQUEST, SNAG, TEMPLATES, Template, TemplateScope, TemplateSource, machine_templates_dir,
};
use crate::config::ForgeKind;
use crate::machine::DaemonConfig;

/// A project checkout and a machine's template directory, deleted when dropped.
struct Places {
    root: PathBuf,
}

impl Places {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("egregore-templates-{label}-{}", std::process::id()));
        drop(fs::remove_dir_all(&root));
        fs::create_dir_all(root.join("project")).expect("project");
        fs::create_dir_all(root.join("machine")).expect("machine");
        Self { root }
    }

    fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    fn machine(&self) -> PathBuf {
        self.root.join("machine")
    }

    fn scope(&self, forge: ForgeKind) -> TemplateScope {
        TemplateScope {
            checkout: self.project(),
            main_checkout: self.project(),
            forge,
            machine_dir: Some(self.machine()),
        }
    }

    /// Writes `text` to `file` in the project and returns its path.
    fn write(&self, file: &str, text: &str) -> PathBuf {
        let path = self.project().join(file);
        fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        fs::write(&path, text).expect("template");
        path
    }

    /// Makes the project a git checkout that tracks `file`, and no other file.
    fn track(&self, file: &str) {
        for args in [&["init", "--quiet"][..], &["add", "--", file]] {
            let status = git_in(&self.project()).args(args).status().expect("git");
            assert!(status.success(), "git {args:?}");
        }
    }

    /// Links `path` in the project to `target`.
    fn link(&self, path: &str, target: &Path) {
        let path = self.project().join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        symlink(target, path).expect("link");
    }

    fn find(&self, template: &Template, forge: ForgeKind) -> (String, TemplateSource) {
        let found = template.find(&self.scope(forge)).expect("template");
        (found.text().to_owned(), found.source().clone())
    }
}

impl Drop for Places {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.root));
    }
}

#[test]
fn the_projects_file_wins_over_the_machines_which_wins_over_the_shipped_one_and_each_is_used_whole() {
    let cases = [
        (PULL_REQUEST, ForgeKind::GitHub, ".github/PULL_REQUEST_TEMPLATE.md"),
        (PULL_REQUEST, ForgeKind::GitLab, ".gitlab/merge_request_templates/Default.md"),
        (PULL_REQUEST, ForgeKind::Forgejo, ".forgejo/pull_request_template.md"),
        (SNAG, ForgeKind::GitHub, ".agents/templates/snag.md"),
        (COMMENT_SIGNATURE, ForgeKind::GitHub, ".agents/templates/comment-signature.md"),
    ];
    for (template, forge, file) in cases {
        // Setup
        let places = Places::new("order");
        let shipped = places.find(&template, forge);
        let machine_path = places.machine().join(format!("{}.md", template.name()));
        fs::write(&machine_path, "the machine's\n").expect("machine template");

        // Execute
        let machine = places.find(&template, forge);
        let project_path = places.write(file, "the project's\n");
        let project = places.find(&template, forge);

        // Assert
        assert_eq!(shipped, (template.shipped().to_owned(), TemplateSource::Shipped));
        assert_eq!(machine, ("the machine's\n".to_owned(), TemplateSource::Machine(machine_path)));
        assert_eq!(project, ("the project's\n".to_owned(), TemplateSource::Project(project_path)));
    }
}

#[test]
fn github_and_gitlab_match_a_template_name_in_any_letter_case_and_forgejo_does_not() {
    let cases = [
        (ForgeKind::GitHub, "docs/Pull_Request_Template.TXT", true),
        (ForgeKind::GitHub, "PULL_REQUEST_TEMPLATE", true),
        (ForgeKind::GitLab, ".gitlab/merge_request_templates/dEFAULT.md", true),
        (ForgeKind::GitLab, ".gitlab/merge_request_templates/Release.md", false),
        (ForgeKind::Forgejo, ".gitea/Pull_Request_Template.md", false),
    ];
    for (forge, file, is_read) in cases {
        // Setup
        let places = Places::new("case");
        let path = places.write(file, "ours");

        // Execute
        let (_, source) = places.find(&PULL_REQUEST, forge);

        // Assert
        let expected = if is_read { TemplateSource::Project(path) } else { TemplateSource::Shipped };
        assert_eq!(source, expected, "{file}");
    }
}

#[test]
fn a_template_in_an_earlier_directory_wins() {
    let cases = [
        (ForgeKind::GitHub, [".github/pull_request_template.md", "pull_request_template.md"]),
        (ForgeKind::GitHub, ["pull_request_template.md", "docs/pull_request_template.md"]),
        (ForgeKind::Forgejo, ["PULL_REQUEST_TEMPLATE.md", ".forgejo/PULL_REQUEST_TEMPLATE.md"]),
        (ForgeKind::Forgejo, [".gitea/PULL_REQUEST_TEMPLATE.md", ".github/PULL_REQUEST_TEMPLATE.md"]),
    ];
    for (forge, [first, second]) in cases {
        // Setup
        let places = Places::new("directories");
        places.write(second, "second");
        places.write(first, "first");

        // Execute
        let (text, _) = places.find(&PULL_REQUEST, forge);

        // Assert
        assert_eq!(text, "first", "{first} before {second}");
    }
}

#[test]
fn a_worktree_supplies_the_pull_request_template_and_the_main_checkout_supplies_the_others() {
    // Setup
    let (main, worktree) = (Places::new("main"), Places::new("worktree"));
    for (places, text) in [(&main, "main"), (&worktree, "branch")] {
        for file in ["pull_request_template.md", ".agents/templates/snag.md", ".agents/templates/comment-signature.md"]
        {
            places.write(file, text);
        }
    }
    let scope = TemplateScope { main_checkout: main.project(), ..worktree.scope(ForgeKind::GitHub) };

    // Execute
    let texts = TEMPLATES.map(|template| template.find(&scope).expect("template").text().to_owned());

    // Assert
    assert_eq!(texts, ["branch", "main", "main"]);
}

#[test]
fn a_github_directory_of_named_templates_is_ignored() {
    // Setup
    let places = Places::new("named");
    places.write(".github/PULL_REQUEST_TEMPLATE/feature.md", "a feature");

    // Execute
    let (_, source) = places.find(&PULL_REQUEST, ForgeKind::GitHub);

    // Assert
    assert_eq!(source, TemplateSource::Shipped);
}

#[test]
fn a_dangling_symlink_is_an_error_that_names_the_template_and_never_the_next_place() {
    // Setup
    let places = Places::new("dangling");
    let link = |path: &Path| {
        fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        symlink("/nonexistent/template.md", path).expect("link");
        path.display().to_string()
    };
    let pull_request = link(&places.project().join(".github/pull_request_template.md"));
    let snag = link(&places.project().join(".agents/templates/snag.md"));
    let signature = link(&places.machine().join("comment-signature.md"));

    // Execute
    let failures =
        [PULL_REQUEST, SNAG, COMMENT_SIGNATURE].map(|template| template.find(&places.scope(ForgeKind::GitHub)));

    // Assert
    for (failure, path) in failures.into_iter().zip([pull_request, snag, signature]) {
        let message = failure.expect_err("dangling").to_string();
        assert!(message.contains(&path), "{message}");
    }
}

#[test]
fn a_projects_template_may_link_to_a_tracked_file_of_its_checkout_only_and_a_machines_anywhere() {
    // Setup
    let places = Places::new("links");
    let outside = places.root.join("secrets.env");
    fs::write(&outside, "TOKEN=1").expect("file outside");
    let inside = places.write("docs/signature.md", "ours");
    places.track("docs/signature.md");
    places.link(".agents/templates/snag.md", &outside);
    places.link(".agents/templates/comment-signature.md", &inside);
    symlink(&outside, places.machine().join("pull-request.md")).expect("link");

    // Execute
    let found = [SNAG, COMMENT_SIGNATURE, PULL_REQUEST]
        .map(|template| template.find(&places.scope(ForgeKind::GitHub)).map(|found| found.text().to_owned()));

    // Assert
    let [snag, signature, pull_request] = found;
    let refused = snag.expect_err("links out of the checkout").to_string();
    assert!(refused.contains(".agents/templates/snag.md") && !refused.contains("TOKEN"), "{refused}");
    assert_eq!(
        (signature.expect("linked inside"), pull_request.expect("machine's")),
        ("ours".into(), "TOKEN=1".into())
    );
}

#[test]
fn a_projects_template_that_links_to_an_untracked_file_of_its_checkout_is_refused_without_the_files_text() {
    for target in [".env", ".git/config"] {
        // Setup
        let places = Places::new("untracked");
        places.write("README.md", "ours");
        places.track("README.md");
        let untracked = places.write(target, "[core]\n\ttoken = TOKEN\n");
        places.link(".agents/templates/comment-signature.md", &untracked);

        // Execute
        let failure = COMMENT_SIGNATURE.find(&places.scope(ForgeKind::GitHub));

        // Assert
        let refused = failure.expect_err(target).to_string();
        assert!(refused.contains(".agents/templates/comment-signature.md") && !refused.contains("TOKEN"), "{refused}");
    }
}

#[test]
fn a_projects_template_in_a_directory_that_links_out_of_the_checkout_is_refused() {
    let cases = [(SNAG, ".agents/templates", "snag.md"), (PULL_REQUEST, ".github", "pull_request_template.md")];
    for (template, directory, file) in cases {
        // Setup
        let places = Places::new("linked-directory");
        fs::write(places.root.join(file), "elsewhere").expect("file outside");
        places.link(directory, &places.root);

        // Execute
        let failure = template.find(&places.scope(ForgeKind::GitHub));

        // Assert
        let refused = failure.expect_err(directory).to_string();
        assert!(refused.contains("outside the project") && refused.contains(file), "{refused}");
    }
}

#[test]
fn a_directory_that_cannot_be_listed_is_an_error_that_names_it() {
    // Setup
    let places = Places::new("unlistable");
    let directory = places.project().join(".github");
    symlink(&directory, &directory).expect("link to itself");
    places.write("docs/pull_request_template.md", "the next place");

    // Execute
    let failure = PULL_REQUEST.find(&places.scope(ForgeKind::GitHub));

    // Assert
    let message = failure.expect_err("a link to itself").to_string();
    assert!(message.contains(&directory.display().to_string()), "{message}");
}

#[test]
fn a_person_finds_each_template_by_its_name_and_no_other() {
    // Execute
    let found = ["pull-request", "snag", "comment-signature", "issue"].map(Template::named);

    // Assert
    assert_eq!(found, [Some(PULL_REQUEST), Some(SNAG), Some(COMMENT_SIGNATURE), None]);
}

#[test]
fn a_source_reads_as_the_path_of_its_file_or_says_that_egregore_ships_it() {
    // Setup
    let places = Places::new("source");
    let shipped = places.find(&SNAG, ForgeKind::GitHub).1;
    let path = places.write(".agents/templates/snag.md", "ours");

    // Execute
    let project = places.find(&SNAG, ForgeKind::GitHub).1;

    // Assert
    assert_eq!(shipped.to_string(), "the template that egregore ships");
    assert_eq!(project.to_string(), path.display().to_string());
}

#[test]
fn the_machines_templates_sit_beside_its_config_file() {
    // Setup
    let config = DaemonConfig::default_path().expect("config path");

    // Execute
    let templates = machine_templates_dir().expect("templates directory");

    // Assert
    assert_eq!(templates, config.with_file_name("templates"));
}

#[test]
fn only_placeholders_that_egregore_does_not_fill_in_are_unfilled() {
    // Setup
    let places = Places::new("unfilled");
    places.write(".agents/templates/snag.md", "{{summary}} for {{nobody}} on {{ kind }}\n");
    places.write(".github/pull_request_template.md", "# {{anything}}\n");
    let find = |template: Template| template.find(&places.scope(ForgeKind::GitHub)).expect("template");

    // Execute
    let (snag, pull_request) = (find(SNAG), find(PULL_REQUEST));

    // Assert
    assert_eq!(snag.unfilled_placeholders(), ["nobody", " kind "]);
    assert_eq!(pull_request.unfilled_placeholders(), Vec::<&str>::new());
}

#[test]
fn each_shipped_template_uses_only_placeholders_that_it_declares() {
    for template in TEMPLATES {
        // Execute
        let found = template.as_shipped();

        // Assert
        assert_eq!(found.unfilled_placeholders(), Vec::<&str>::new(), "{}", template.name());
    }
}

#[test]
fn a_template_has_the_persons_placeholders_filled_in_with_the_projects_over_the_machines() {
    // Setup
    let places = Places::new("own-placeholders");
    places.write(".agents/templates/placeholders.ftl", "team = Platform\n");
    fs::write(places.machine().join("placeholders.ftl"), "team = Everyone\nsite = Home\n").expect("placeholders");
    places.write(".agents/templates/snag.md", "{{team}} at {{site}}: {{summary}}{{nobody}}\n");
    places.write(".github/pull_request_template.md", "# For {{team}}\n");
    let find = |template: Template| template.find(&places.scope(ForgeKind::GitHub)).expect("template");

    // Execute
    let (snag, pull_request) = (find(SNAG), find(PULL_REQUEST));

    // Assert
    assert_eq!(snag.text(), "Platform at Home: {{summary}}{{nobody}}\n");
    assert_eq!(snag.unfilled_placeholders(), ["nobody"]);
    assert_eq!(pull_request.text(), "# For Platform\n");
}

#[test]
fn a_placeholders_file_that_cannot_be_used_fails_each_template_and_names_the_file() {
    for (label, text) in [("invalid", "not fluent\n"), ("taken", "model = opus\n")] {
        // Setup
        let places = Places::new(label);
        let path = places.write(".agents/templates/placeholders.ftl", text);

        // Execute
        let failure = SNAG.find(&places.scope(ForgeKind::GitHub)).expect_err("failure").to_string();

        // Assert
        assert!(failure.contains(&path.display().to_string()), "{failure}");
    }
}

#[test]
fn a_projects_placeholders_cannot_link_out_of_its_checkout() {
    // Setup
    let places = Places::new("linked-placeholders");
    let secret = places.machine().join("secret.ftl");
    fs::write(&secret, "token = abc\n").expect("secret");
    places.link(".agents/templates/placeholders.ftl", &secret);

    // Execute
    let failure = SNAG.find(&places.scope(ForgeKind::GitHub)).expect_err("failure").to_string();

    // Assert
    assert!(failure.contains("outside the project"), "{failure}");
}
