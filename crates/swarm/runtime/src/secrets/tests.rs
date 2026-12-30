use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use egregore_config::secrets::{Credential, PasswordManager, Secret, SecretsFile};
use egregore_contracts::error::Error;
use egregore_test_support::write_executable;

use super::broker::{DaemonBuild, Startup, daemon_build, is_serving, request, serve, startup_warnings};
use super::{
    Found, Keyring, LockedManager, OpSignIn, Resolved, SecretTools, Terminal, Unread, WhyUnread, locked_managers,
    look_up, look_up_together, read_secrets_file, resolve_file,
};
use crate::build_stamp::BuildStamp;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "egregore-secrets-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn quiet(build: &BuildStamp) -> Startup<'_> {
    Startup { warnings: &[], build }
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    write_executable(&path, &format!("#!/bin/sh\n{body}")).expect("write script");
    path
}

/// A fake `op` that fills each `{{ op://vault/item/field }}` with `value-<field>` and counts its runs.
fn fake_op(dir: &Path) -> PathBuf {
    let runs = dir.join("op-runs");
    script(
        dir,
        "op",
        &format!(
            "echo run >> '{}'\n[ \"$1\" = inject ] || exit 3\nsed -E 's#\\{{\\{{ op://[^ ]*/([^ /]*) \\}}\\}}#value-\\1#'\n",
            runs.display()
        ),
    )
}

/// A fake `bw` that records each call, and whose vault opens with session `s3` and holds the password `pw-<item>` for
/// every item.
fn fake_bw(dir: &Path) -> PathBuf {
    let calls = dir.join("bw-calls");
    script(
        dir,
        "bw",
        &format!(
            "echo \"$*\" >> '{}'\ncase \"$1\" in\n  unlock) echo s3 ;;\n  get) [ \"$BW_SESSION\" = s3 ] || exit 4; \
             echo \"pw-$3\" ;;\nesac\n",
            calls.display()
        ),
    )
}

/// Returns the arguments of each call to the fake `bw`, or `None` when it never ran.
fn bw_calls(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join("bw-calls")).ok()
}

/// The fake password managers, with an operator who agrees to unlock both.
fn tools(dir: &Path) -> SecretTools {
    SecretTools {
        op: fake_op(dir),
        bw: fake_bw(dir),
        keyring: Keyring::Absent,
        session: None,
        op_sign_in: OpSignIn::Operator,
        terminal: Terminal::Scripted("y\n"),
    }
}

/// Resolves every secret `file` names.
fn resolve_all(file: &SecretsFile, tools: &SecretTools) -> Resolved {
    let wanted: Vec<Secret> = file.entries().map(|(secret, _)| secret).collect();
    resolve_file(file, &wanted, tools, |manager: &LockedManager| format!("Unlock {}?", manager.manager))
}

#[test]
fn every_1password_reference_is_read_in_one_op_run() {
    // Setup
    let dir = scratch("op");
    let file = SecretsFile::parse(
        "TYPESAFE_API_KEY=op://Private/Typesafe/credential\nLINEAR_CLIENT_SECRET=op://Private/Linear/secret\n\
         GITLAB_TOKEN=glpat-literal",
    )
    .expect("parses");

    // Execute
    let resolved = resolve_all(&file, &tools(&dir));
    let values = &resolved.values;

    // Assert
    assert_eq!(values.get(Secret::TypesafeApiKey), Some("value-credential"));
    assert_eq!(values.get(Secret::LinearClientSecret), Some("value-secret"));
    assert_eq!(values.get(Secret::GitLabToken), Some("glpat-literal"));
    assert_eq!(fs::read_to_string(dir.join("op-runs")).expect("op ran"), "run\n");
    assert!(resolved.unread.is_empty(), "{:?}", resolved.unread);
}

#[test]
fn bitwarden_items_are_read_in_one_session_that_is_locked_afterwards() {
    // Setup
    let dir = scratch("bw");
    let file = SecretsFile::parse("LINEAR_API_KEY=bw://linear\nTYPESAFE_API_KEY=bw://typesafe").expect("parses");

    // Execute
    let resolved = resolve_all(&file, &tools(&dir));
    let values = &resolved.values;

    // Assert
    assert_eq!(values.get(Secret::LinearApiKey), Some("pw-linear"));
    assert_eq!(values.get(Secret::TypesafeApiKey), Some("pw-typesafe"));
    assert_eq!(
        bw_calls(&dir).as_deref(),
        Some("unlock --raw\nget password linear\nget password typesafe\nlock\n"),
        "the session egregore opened is locked again"
    );
}

#[test]
fn a_missing_password_manager_leaves_only_its_own_secrets_unset_and_says_so() {
    // Setup
    let dir = scratch("no-op");
    let file = SecretsFile::parse(
        "TYPESAFE_API_KEY=op://Private/Typesafe/credential\nLINEAR_API_KEY=op://Private/Linear/key\nGITLAB_TOKEN=glpat-x",
    )
    .expect("parses");
    let tools = SecretTools { op: dir.join("op-not-installed"), ..tools(&dir) };

    // Execute
    let resolved = resolve_all(&file, &tools);

    // Assert
    assert_eq!(resolved.values.get(Secret::GitLabToken), Some("glpat-x"));
    assert_eq!(resolved.values.get(Secret::TypesafeApiKey), None);
    let [unread] = resolved.unread.as_slice() else { panic!("one manager failed: {:?}", resolved.unread) };
    let unread = unread.failure().expect("a missing manager is a failure");
    assert!(unread.contains("op-not-installed` is not installed"), "{unread}");
    assert!(unread.ends_with("so TYPESAFE_API_KEY, LINEAR_API_KEY are not set"), "{unread}");
}

#[test]
fn any_answer_but_y_skips_bitwarden_without_starting_it() {
    for answer in ["\n", "n\n", "yes please\n", ""] {
        // Setup
        let dir = scratch("skip-bw");
        let file = SecretsFile::parse("LINEAR_API_KEY=bw://linear\nGITLAB_TOKEN=glpat-x").expect("parses");
        let tools = SecretTools { terminal: Terminal::Scripted(answer), ..tools(&dir) };

        // Execute
        let resolved = resolve_all(&file, &tools);

        // Assert
        let skipped = Unread { secrets: vec![Secret::LinearApiKey], why: WhyUnread::Skipped };
        assert_eq!(resolved.unread, [skipped], "{answer:?}");
        assert_eq!(resolved.unread[0].failure(), None, "{answer:?}");
        assert_eq!(resolved.values.get(Secret::GitLabToken), Some("glpat-x"), "{answer:?}");
        assert_eq!(bw_calls(&dir), None, "{answer:?}");
    }
}

#[test]
fn skipping_1password_never_starts_op_and_leaves_only_its_secrets_unset() {
    // Setup
    let dir = scratch("skip-op");
    let file = SecretsFile::parse("LINEAR_API_KEY=bw://linear\nTYPESAFE_API_KEY=op://Private/Typesafe/credential")
        .expect("parses");
    // An open session reads Bitwarden without a question, so the answer reaches 1Password alone.
    let tools = SecretTools { terminal: Terminal::Scripted("\n"), session: Some("s3".to_owned()), ..tools(&dir) };

    // Execute
    let resolved = resolve_all(&file, &tools);

    // Assert
    let skipped = Unread { secrets: vec![Secret::TypesafeApiKey], why: WhyUnread::Skipped };
    assert_eq!(resolved.unread, [skipped]);
    assert_eq!(resolved.values.get(Secret::LinearApiKey), Some("pw-linear"));
    assert!(!dir.join("op-runs").exists(), "op never started");
}

#[test]
fn a_manager_is_locked_only_for_wanted_secrets_and_bitwarden_only_without_an_open_session() {
    // Setup
    let dir = scratch("locked");
    let file = SecretsFile::parse(
        "LINEAR_API_KEY=bw://linear\nFORGEJO_TOKEN=bw://forgejo\nTYPESAFE_API_KEY=op://Private/Typesafe/credential",
    )
    .expect("parses");
    let wanted = [Secret::LinearApiKey, Secret::TypesafeApiKey];
    let closed = tools(&dir);
    let open = SecretTools { session: Some("s3".to_owned()), ..tools(&dir) };

    // Execute
    let [without_session, with_session] = [closed, open].map(|tools| locked_managers(&file, &wanted, &tools));

    // Assert
    let one_password = LockedManager { manager: PasswordManager::OnePassword, secrets: vec![Secret::TypesafeApiKey] };
    let bitwarden = LockedManager { manager: PasswordManager::Bitwarden, secrets: vec![Secret::LinearApiKey] };
    assert_eq!(without_session, [one_password.clone(), bitwarden]);
    assert_eq!(with_session, [one_password]);
}

#[test]
fn op_signs_in_unattended_only_with_a_service_account_or_connect_variable_that_holds_a_value() {
    // Setup
    let set = |name: &'static str, value: &'static str| {
        OpSignIn::from_variables(move |asked| (asked == name).then(|| value.into()))
    };

    // Execute
    let signed_in = [
        set("OP_SERVICE_ACCOUNT_TOKEN", "x"),
        set("OP_CONNECT_TOKEN", "x"),
        set("OP_SERVICE_ACCOUNT_TOKEN", ""),
        set("PATH", "/bin"),
    ];

    // Assert
    let expected = [OpSignIn::Unattended, OpSignIn::Unattended, OpSignIn::Operator, OpSignIn::Operator];
    assert_eq!(signed_in, expected);
}

#[test]
fn a_1password_service_account_is_read_without_a_terminal() {
    // Setup
    let dir = scratch("service-account");
    let file = SecretsFile::parse("TYPESAFE_API_KEY=op://Private/Typesafe/credential").expect("parses");
    let tools = SecretTools { op_sign_in: OpSignIn::Unattended, terminal: Terminal::Absent, ..tools(&dir) };

    // Execute
    let resolved = resolve_all(&file, &tools);

    // Assert
    assert_eq!(resolved.values.get(Secret::TypesafeApiKey), Some("value-credential"));
    assert!(resolved.unread.is_empty(), "{:?}", resolved.unread);
}

#[test]
fn a_failed_unlock_gives_its_reason_and_leaves_only_bitwardens_secrets_unset() {
    // Setup
    let dir = scratch("wrong-password");
    let file = SecretsFile::parse("LINEAR_API_KEY=bw://linear\nTYPESAFE_API_KEY=op://Private/Typesafe/credential")
        .expect("parses");
    let tools = SecretTools { bw: script(&dir, "bw-refusing", "exit 1\n"), ..tools(&dir) };

    // Execute
    let resolved = resolve_all(&file, &tools);

    // Assert
    let failures: Vec<String> = resolved.unread.iter().filter_map(Unread::failure).collect();
    assert_eq!(failures, ["Bitwarden did not unlock (`bw unlock` failed), so LINEAR_API_KEY is not set"]);
    assert_eq!(resolved.values.get(Secret::TypesafeApiKey), Some("value-credential"));
}

#[test]
fn without_a_terminal_no_password_manager_starts_and_each_is_a_failure() {
    // Setup
    let dir = scratch("no-terminal");
    let file = SecretsFile::parse("LINEAR_API_KEY=bw://linear\nTYPESAFE_API_KEY=op://Private/Typesafe/credential")
        .expect("parses");
    let tools = SecretTools { terminal: Terminal::Absent, ..tools(&dir) };

    // Execute
    let resolved = resolve_all(&file, &tools);

    // Assert
    let failures: Vec<String> = resolved.unread.iter().filter_map(Unread::failure).collect();
    assert_eq!(
        failures,
        [
            "there is no terminal to ask on whether to unlock 1Password, so TYPESAFE_API_KEY is not set",
            "there is no terminal to ask on whether to unlock Bitwarden, so LINEAR_API_KEY is not set",
        ]
    );
    assert_eq!(bw_calls(&dir), None);
    assert!(!dir.join("op-runs").exists(), "op never started");
}

#[test]
fn a_password_manager_whose_secrets_were_not_asked_for_never_starts() {
    // Setup
    let dir = scratch("not-wanted");
    let file = SecretsFile::parse("FORGEJO_TOKEN=bw://forgejo\nTYPESAFE_API_KEY=op://Private/Typesafe/credential")
        .expect("parses");

    // Execute
    let resolved = resolve_file(&file, &[Secret::TypesafeApiKey], &tools(&dir), |locked| locked.manager.to_string());

    // Assert
    assert_eq!(resolved.values.get(Secret::TypesafeApiKey), Some("value-credential"));
    assert!(resolved.unread.is_empty(), "{:?}", resolved.unread);
    assert_eq!(bw_calls(&dir), None);
}

#[test]
fn looking_one_secret_up_reads_only_that_secret() {
    // Setup
    let dir = scratch("one");
    let file =
        SecretsFile::parse("LINEAR_API_KEY=op://Private/Linear/key\nTYPESAFE_API_KEY=bw://typesafe").expect("parses");

    // Execute
    let found = look_up(Secret::LinearApiKey, Some(&file), &tools(&dir)).expect("looks up");

    // Assert
    assert_eq!(found, Some(("value-key".to_owned(), Found::SecretsFile("1Password"))));
    assert_eq!(bw_calls(&dir), None, "Bitwarden was never opened for a secret nobody asked for");
}

#[test]
fn looking_two_bitwarden_secrets_up_together_unlocks_the_vault_once() {
    // Setup
    let dir = scratch("pair");
    let file = SecretsFile::parse("LINEAR_API_KEY=bw://linear\nTYPESAFE_API_KEY=bw://typesafe").expect("parses");

    // Execute
    let found =
        look_up_together(&[Secret::LinearApiKey, Secret::TypesafeApiKey], Some(&file), &tools(&dir)).expect("looks up");

    // Assert
    assert_eq!(found.into_keys().collect::<Vec<_>>(), [Secret::LinearApiKey, Secret::TypesafeApiKey]);
    let calls = bw_calls(&dir).expect("bw ran");
    assert_eq!(calls.matches("unlock --raw").count(), 1, "{calls}");
}

#[test]
fn a_secret_the_file_does_not_name_is_not_found_without_a_keyring() {
    // Setup
    let dir = scratch("absent");
    let file = SecretsFile::parse("GITLAB_TOKEN=glpat-x").expect("parses");

    // Execute
    let found = look_up(Secret::LinearClientSecret, Some(&file), &tools(&dir)).expect("looks up");

    // Assert
    assert_eq!(found, None);
}

#[test]
fn a_secrets_file_others_can_read_is_refused() {
    // Setup
    let dir = scratch("perms");
    let path = dir.join("secrets.env");
    fs::write(&path, "GITLAB_TOKEN=glpat-x\n").expect("write");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");

    // Execute
    let err = read_secrets_file(&path).expect_err("group readable").to_string();

    // Assert
    assert!(err.contains("can be read by other users; run `chmod 600"), "{err}");
}

#[test]
fn a_private_secrets_file_is_read_and_a_missing_one_is_none() {
    // Setup
    let dir = scratch("private");
    let path = dir.join("secrets.env");
    fs::write(&path, "GITLAB_TOKEN=glpat-x\n").expect("write");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");

    // Execute
    let present = read_secrets_file(&path).expect("reads");
    let missing = read_secrets_file(&dir.join("absent.env")).expect("reads");

    // Assert
    assert!(present.is_some_and(|file| file.source(Secret::GitLabToken).is_some()));
    assert!(missing.is_none());
}

#[test]
fn the_daemon_answers_each_credential_and_says_why_it_cannot() {
    // Setup
    let dir = scratch("broker");
    let path = dir.join("run/broker.sock");
    let build = BuildStamp::current().expect("stamp");
    let warnings = ["TYPESAFE_API_KEY is not set".to_owned()];
    let serving = serve(
        &path,
        Box::new(|credential| match credential {
            Credential::GitHub => Ok("ghs_minted".to_owned()),
            Credential::Linear | Credential::GitLab | Credential::Forgejo => {
                Err(Error::Config("no GitLab token\nis configured".to_owned()))
            }
        }),
        &Startup { warnings: &warnings, build: &build },
    )
    .expect("serves");

    // Execute
    let github = request(&path, Credential::GitHub).expect("asks");
    let gitlab = request(&path, Credential::GitLab).expect_err("cannot make it").to_string();

    // Assert
    assert_eq!(github.as_deref(), Some("ghs_minted"));
    assert!(
        gitlab.contains("could not make the gitlab credential: Configuration error: no GitLab token is"),
        "{gitlab}"
    );
    assert!(is_serving(&path));
    assert_eq!(startup_warnings(&path).expect("asks"), ["TYPESAFE_API_KEY is not set"]);
    let mode = fs::metadata(path.parent().expect("dir")).expect("dir").permissions().mode();
    assert_eq!(mode & 0o777, 0o700, "only the owner can reach the socket");
    drop(serving);
}

#[test]
fn without_a_daemon_a_request_finds_nobody_serving() {
    // Setup
    let dir = scratch("nobody");
    let path = dir.join("broker.sock");
    let build = BuildStamp::current().expect("stamp");
    drop(serve(&path, Box::new(|_| Ok("x".to_owned())), &quiet(&build)).expect("serves"));

    // Execute
    let answer = request(&path, Credential::GitHub).expect("asks");

    // Assert
    assert_eq!(answer, None);
    assert!(!is_serving(&path));
    assert!(startup_warnings(&path).expect("asks").is_empty());
    assert_eq!(daemon_build(&path).expect("asks"), None);
}

#[test]
fn a_second_daemon_cannot_take_over_a_live_socket() {
    // Setup
    let dir = scratch("twice");
    let path = dir.join("broker.sock");
    let build = BuildStamp::current().expect("stamp");
    let _first = serve(&path, Box::new(|_| Ok("first".to_owned())), &quiet(&build)).expect("serves");

    // Execute
    let err =
        serve(&path, Box::new(|_| Ok("second".to_owned())), &quiet(&build)).expect_err("already served").to_string();

    // Assert
    assert!(err.contains("another egregore daemon already serves credentials"), "{err}");
    assert_eq!(request(&path, Credential::GitHub).expect("asks").as_deref(), Some("first"));
}

#[test]
fn the_daemon_says_which_build_it_started_from() {
    // Setup
    let dir = scratch("build");
    let path = dir.join("broker.sock");
    let binary = dir.join("my egregore");
    fs::write(&binary, "build one").expect("binary");
    let build = BuildStamp::of(&binary).expect("stamp");
    let _serving = serve(&path, Box::new(|_| Ok("x".to_owned())), &quiet(&build)).expect("serves");

    // Execute
    let answer = daemon_build(&path).expect("asks");

    // Assert
    assert_eq!(answer, Some(DaemonBuild::Stamped(build)));
}

#[test]
fn a_daemon_that_refuses_the_build_question_runs_a_build_older_than_the_one_asking() {
    // Setup
    let dir = scratch("old-daemon");
    let path = dir.join("broker.sock");
    let listener = UnixListener::bind(&path).expect("binds");
    let old_daemon = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accepts");
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).expect("reads");
        writeln!(&stream, "err `build` is not a credential the daemon serves").expect("answers");
    });

    // Execute
    let answer = daemon_build(&path).expect("asks");

    // Assert
    old_daemon.join().expect("old daemon answered");
    assert_eq!(answer, Some(DaemonBuild::Predates));
    let current = std::env::current_exe().expect("current exe");
    assert_eq!(DaemonBuild::Predates.newer_binary().expect("reads"), Some(current));
}
