use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use egregore_domain::error::Error;
use egregore_domain::secrets::{Credential, Secret, SecretsFile};

use super::broker::{DaemonBuild, Startup, daemon_build, is_serving, request, serve, startup_warnings};
use super::{Found, Keyring, SecretTools, look_up, read_secrets_file, resolve_file};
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
    fs::write(&path, format!("#!/bin/sh\n{body}")).expect("write script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod script");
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

/// A fake `bw` whose vault opens with session `s3` and holds the password `pw-<item>` for every item.
fn fake_bw(dir: &Path) -> PathBuf {
    let locked = dir.join("locked");
    script(
        dir,
        "bw",
        &format!(
            "case \"$1\" in\n  unlock) echo s3 ;;\n  get) [ \"$BW_SESSION\" = s3 ] || exit 4; echo \"pw-$3\" ;;\n  \
             lock) touch '{}' ;;\nesac\n",
            locked.display()
        ),
    )
}

fn tools(dir: &Path) -> SecretTools {
    SecretTools { op: fake_op(dir), bw: fake_bw(dir), keyring: Keyring::Absent, session: None }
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
    let resolved = resolve_file(&file, &tools(&dir));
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
    let file = SecretsFile::parse("RESEND_API_KEY=bw://resend\nDISCORD_BOT_TOKEN=bw://discord").expect("parses");

    // Execute
    let resolved = resolve_file(&file, &tools(&dir));
    let values = &resolved.values;

    // Assert
    assert_eq!(values.get(Secret::ResendApiKey), Some("pw-resend"));
    assert_eq!(values.get(Secret::DiscordBotToken), Some("pw-discord"));
    assert!(dir.join("locked").exists(), "the session egregore opened is locked again");
}

#[test]
fn a_missing_password_manager_leaves_only_its_own_secrets_unset_and_says_so() {
    // Setup
    let dir = scratch("no-op");
    let file = SecretsFile::parse(
        "TYPESAFE_API_KEY=op://Private/Typesafe/credential\nRESEND_API_KEY=op://Private/Resend/key\nGITLAB_TOKEN=glpat-x",
    )
    .expect("parses");
    let tools = SecretTools { op: dir.join("op-not-installed"), ..tools(&dir) };

    // Execute
    let resolved = resolve_file(&file, &tools);

    // Assert
    assert_eq!(resolved.values.get(Secret::GitLabToken), Some("glpat-x"));
    assert_eq!(resolved.values.get(Secret::TypesafeApiKey), None);
    let [unread] = resolved.unread.as_slice() else { panic!("one manager failed: {:?}", resolved.unread) };
    assert!(unread.contains("op-not-installed` is not installed"), "{unread}");
    assert!(unread.ends_with("so TYPESAFE_API_KEY, RESEND_API_KEY are not set"), "{unread}");
}

#[test]
fn looking_one_secret_up_reads_only_that_secret() {
    // Setup
    let dir = scratch("one");
    let file =
        SecretsFile::parse("RESEND_API_KEY=op://Private/Resend/key\nDISCORD_BOT_TOKEN=bw://discord").expect("parses");

    // Execute
    let found = look_up(Secret::ResendApiKey, Some(&file), &tools(&dir)).expect("looks up");

    // Assert
    assert_eq!(found, Some(("value-key".to_owned(), Found::SecretsFile("1Password"))));
    assert!(!dir.join("locked").exists(), "Bitwarden was never opened for a secret nobody asked for");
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
    let warnings = ["DISCORD_BOT_TOKEN is not set".to_owned()];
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
    assert_eq!(startup_warnings(&path).expect("asks"), ["DISCORD_BOT_TOKEN is not set"]);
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
