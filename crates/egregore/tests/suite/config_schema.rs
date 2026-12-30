use crate::isolated;
use std::io;
use std::path::Path;
use std::process::Output;

fn config(args: &[&str]) -> io::Result<Output> {
    isolated::egregore(Path::new(env!("CARGO_TARGET_TMPDIR"))).arg("config").args(args).output()
}

#[test]
fn explain_prints_a_key_from_each_file_that_has_it() {
    // Execute
    let skills = config(&["explain", "agents.spec.skills"]).expect("egregore");
    let auto_merge = config(&["explain", "review.auto_merge"]).expect("egregore");

    // Assert
    let skills_out = String::from_utf8_lossy(&skills.stdout);
    assert!(skills.status.success(), "{skills_out}");
    assert!(skills_out.contains("agents.<name>.skills (machine config, list of strings)"), "{skills_out}");
    assert!(skills_out.contains("agents.<name>.skills (project manifest, list of strings)"), "{skills_out}");
    let auto_merge_out = String::from_utf8_lossy(&auto_merge.stdout);
    assert!(auto_merge_out.contains("Default: \"off\"\n  Allowed:\n    off\n    merge"), "{auto_merge_out}");
}

#[test]
fn explain_fails_on_a_key_neither_file_has() {
    // Execute
    let unknown = config(&["explain", "demiurge.review_passes"]).expect("egregore");

    // Assert
    let out = String::from_utf8_lossy(&unknown.stdout);
    assert!(!unknown.status.success(), "{out}");
    assert!(
        out.contains("Neither the machine config nor the project manifest has a key demiurge.review_passes."),
        "{out}"
    );
}

#[test]
fn schema_prints_the_committed_schema() {
    // Setup
    let committed = [
        ("manifest", include_str!("../../../../schemas/manifest.schema.json")),
        ("archon", include_str!("../../../../schemas/archon.schema.json")),
    ];

    for (file, committed) in committed {
        // Execute
        let printed = config(&["schema", file]).expect("egregore");

        // Assert
        assert!(printed.status.success());
        assert_eq!(String::from_utf8_lossy(&printed.stdout), committed);
    }
}
