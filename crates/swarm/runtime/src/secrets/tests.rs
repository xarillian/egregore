use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use egregore_config::secrets::{Credential, PasswordManager, Secret, SecretsFile};
use egregore_contracts::error::Error;
use egregore_contracts::keys::Password;
use egregore_test_support::write_executable;

use super::broker::{DaemonBuild, Startup, daemon_build, is_serving, request, serve, startup_warnings};
use super::{
    Found, Keyring, LockedManager, OpSignIn, Resolved, SecretTools, SecretValues, Terminal, UnlockFailure, Unread,
    WhyUnread, locked_managers, look_up, look_up_together, read_secrets_file, resolve_file, unlock,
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

/// A fake `bw` that opens its vault for the text `sesame`, and records what each call was handed: its arguments, its
/// environment, and what `unlock` read from standard input.
fn asking_bw(dir: &Path) -> PathBuf {
    let body = r#"
cd 'DIR'
echo "$*" >> bw-calls
env >> bw-environment
case "$1" in
  unlock)
    cat > bw-typed
    [ "$(cat bw-typed)" = sesame ] || { echo 'The decryption operation failed' >&2; exit 1; }
    echo s3 ;;
  get) [ "$BW_SESSION" = s3 ] || exit 4; echo "pw-$3" ;;
esac
"#;
    script(dir, "bw-asking", &body.replace("DIR", &dir.display().to_string()))
}

fn forgejo_in_bitwarden() -> SecretsFile {
    SecretsFile::parse("FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=bw://gitlab").expect("parses")
}

/// Unlocks Bitwarden with `typed` and reads the Forgejo token from it.
fn unlock_forgejo(file: &SecretsFile, bw: PathBuf, dir: &Path, typed: &str) -> Result<Option<String>, UnlockFailure> {
    let tools = SecretTools { bw, ..tools(dir) };
    let typed = Password::new(typed.to_owned());
    unlock(file, PasswordManager::Bitwarden, &[Secret::ForgejoToken], &typed, &tools)
        .map(|read| read.values.get(Secret::ForgejoToken).map(str::to_owned))
}

#[test]
fn what_the_operator_types_reaches_bitwarden_on_standard_input_and_in_no_argument_or_variable() {
    // Setup
    let dir = scratch("typed");

    // Execute
    let read = unlock_forgejo(&forgejo_in_bitwarden(), asking_bw(&dir), &dir, "sesame");

    // Assert
    assert_eq!(read, Ok(Some("pw-forgejo".to_owned())));
    assert_eq!(fs::read_to_string(dir.join("bw-typed")).expect("typed"), "sesame\n");
    assert_eq!(bw_calls(&dir).as_deref(), Some("unlock --raw\nget password forgejo\nlock\n"));
    let environment = fs::read_to_string(dir.join("bw-environment")).expect("environment");
    assert!(!environment.contains("sesame"), "{environment}");
}

#[test]
fn a_refused_unlock_is_told_apart_from_a_bitwarden_that_fails_and_neither_quotes_it() {
    // Setup
    let dir = scratch("refused");
    let logged_out = script(&dir, "bw-logged-out", "echo 'You are not logged in.' >&2\nexit 1\n");
    let repeating = script(&dir, "bw-repeating", "echo \"cannot use $(cat)\" >&2\nexit 1\n");

    // Execute
    let refused = unlock_forgejo(&forgejo_in_bitwarden(), asking_bw(&dir), &dir, "guess");
    let logged_out = unlock_forgejo(&forgejo_in_bitwarden(), logged_out, &dir, "sesame");
    let repeated = unlock_forgejo(&forgejo_in_bitwarden(), repeating, &dir, "sesame");
    let missing = unlock_forgejo(&forgejo_in_bitwarden(), dir.join("no-bw"), &dir, "sesame");

    // Assert
    let failed = |reason: &str| Err(UnlockFailure::Failed(reason.to_owned()));
    assert_eq!(refused, Err(UnlockFailure::Refused));
    assert_eq!(logged_out, failed("Bitwarden is not logged in; run `bw login` in a terminal"));
    assert_eq!(repeated, failed("Bitwarden did not unlock; run `bw unlock` in a terminal to see why"));
    assert!(matches!(missing, Err(UnlockFailure::Failed(reason)) if reason.contains("is not installed")));
}

#[test]
fn a_bitwarden_that_opens_no_session_did_not_unlock_whatever_its_status_says() {
    for (name, unlocking) in [("bw-silent", "exit 0"), ("bw-failing", "echo s3; exit 1")] {
        // Setup
        let dir = scratch(name);
        let body = format!("cat > /dev/null\ncase \"$1\" in unlock) {unlocking} ;; get) echo pw ;; esac\n");
        let bw = script(&dir, name, &body);

        // Execute
        let read = unlock_forgejo(&forgejo_in_bitwarden(), bw, &dir, "sesame");

        // Assert
        let reason = "Bitwarden did not unlock; run `bw unlock` in a terminal to see why".to_owned();
        assert_eq!(read, Err(UnlockFailure::Failed(reason)), "{name}");
    }
}

#[test]
fn values_read_later_replace_the_held_ones_and_only_the_wanted_ones_are_kept() {
    // Setup
    let dir = scratch("absorb");
    let read = |text: &str| resolve_all(&SecretsFile::parse(text).expect("parses"), &tools(&dir)).values;
    let mut held = read("FORGEJO_TOKEN=earlier\nGITLAB_TOKEN=stays");

    // Execute
    held.absorb(read("FORGEJO_TOKEN=later"));
    let only = held.only(|secret| secret == Secret::ForgejoToken);

    // Assert
    let values = |values: &SecretValues| {
        [Secret::ForgejoToken, Secret::GitLabToken].map(|secret| values.get(secret).map(str::to_owned))
    };
    assert_eq!(values(&held), [Some("later".to_owned()), Some("stays".to_owned())]);
    assert_eq!(values(&only), [Some("later".to_owned()), None]);
}

#[test]
fn an_entry_that_a_password_manager_does_not_give_leaves_only_its_own_secret_unset() {
    // Setup
    let dir = scratch("one-missing");
    let bw = "case \"$1\" in unlock) echo s3 ;; get) [ \"$3\" = forgejo ] || { echo 'Not found.' >&2; exit 1; }; \
              echo pw ;; esac\n";
    let op = "sed -e 's#{{ op://vault/good/key }}#pw#' -e 's#{{ op://vault/empty/key }}##'\n";
    let tools = SecretTools { bw: script(&dir, "bw-one", bw), op: script(&dir, "op-one", op), ..tools(&dir) };
    let file = SecretsFile::parse(
        "FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=bw://gone\nLINEAR_API_KEY=bw://gone-too\n\
         TYPESAFE_API_KEY=op://vault/good/key\nGITHUB_TOKEN=op://vault/empty/key",
    )
    .expect("parses");
    let typed = Password::new("sesame".to_owned());

    // Execute
    let at_start = resolve_all(&file, &tools);
    let unlocked =
        unlock(&file, PasswordManager::Bitwarden, &[Secret::ForgejoToken, Secret::GitLabToken], &typed, &tools);

    // Assert
    let unlocked = unlocked.expect("unlocks");
    let failures = |resolved: &Resolved| -> Vec<Vec<Secret>> {
        resolved.unread.iter().map(|unread| unread.secrets.clone()).collect()
    };
    for resolved in [&at_start, &unlocked] {
        assert_eq!(resolved.values.get(Secret::ForgejoToken), Some("pw"));
    }
    assert_eq!(at_start.values.get(Secret::TypesafeApiKey), Some("pw"));
    assert_eq!(failures(&at_start), [vec![Secret::GitHubToken], vec![Secret::GitLabToken, Secret::LinearApiKey]]);
    assert_eq!(failures(&unlocked), [[Secret::GitLabToken]]);
}

#[test]
fn a_bitwarden_that_no_longer_starts_ends_the_read_and_keeps_what_it_gave_before() {
    for session in [Some("s3".to_owned()), None] {
        // Setup
        let dir = scratch("bw-gone");
        let once = "case \"$1\" in unlock) echo s3 ;; get) rm \"$0\"; echo pw ;; esac\n";
        let tools = SecretTools { bw: script(&dir, "bw-once", once), session: session.clone(), ..tools(&dir) };
        let file =
            SecretsFile::parse("FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=bw://gitlab\nLINEAR_API_KEY=bw://linear")
                .expect("parses");

        // Execute
        let resolved = resolve_all(&file, &tools);

        // Assert
        assert_eq!(resolved.values.get(Secret::ForgejoToken), Some("pw"), "{session:?}");
        let failures: Vec<_> = resolved.unread.iter().map(|unread| unread.secrets.as_slice()).collect();
        assert_eq!(failures, [[Secret::GitLabToken, Secret::LinearApiKey]], "{session:?}");
    }
}

#[test]
fn unlocking_1password_reads_only_its_own_secrets_and_starts_no_bitwarden() {
    // Setup
    let dir = scratch("approve");
    let file = SecretsFile::parse("TYPESAFE_API_KEY=op://Private/Typesafe/credential\nFORGEJO_TOKEN=bw://forgejo")
        .expect("parses");
    let wanted = [Secret::TypesafeApiKey, Secret::ForgejoToken];
    let nothing = Password::new(String::new());

    // Execute
    let read = unlock(&file, PasswordManager::OnePassword, &wanted, &nothing, &tools(&dir)).expect("reads");

    // Assert
    assert_eq!(read.values.get(Secret::TypesafeApiKey), Some("value-credential"));
    assert_eq!(read.values.get(Secret::ForgejoToken), None);
    assert_eq!(bw_calls(&dir), None);
}

/// Fakes of `secret-tool`, whose arguments the macOS keyring program does not take.
#[cfg(not(target_os = "macos"))]
mod keyring {
    use super::*;

    /// A fake that keeps each entry in a file, and records its arguments.
    fn fake(dir: &Path) -> Keyring {
        let body = r#"
cd 'DIR'
echo "$*" >> keyring-calls
for name; do :; done
case "$1" in
  store) cat > "entry-$name" ;;
  lookup) [ -e "entry-$name" ] && cat "entry-$name" ;;
  clear) rm -f "entry-$name" ;;
esac
"#;
        Keyring::Program(script(dir, "secret-tool", &body.replace("DIR", &dir.display().to_string())))
    }

    #[test]
    fn a_stored_entry_reaches_the_keyring_on_standard_input_and_in_no_argument() {
        // Setup
        let dir = scratch("keyring");
        let keyring = fake(&dir);

        // Execute
        keyring.store("ENTRY", "kept-text").expect("stores");
        let stored = keyring.lookup("ENTRY");
        keyring.remove("ENTRY").expect("removes");
        let removed = keyring.lookup("ENTRY");

        // Assert
        assert_eq!((stored.as_deref(), removed), (Some("kept-text"), None));
        let calls = fs::read_to_string(dir.join("keyring-calls")).expect("calls");
        assert!(calls.contains("store --label=egregore ENTRY service egregore key ENTRY\n"), "{calls}");
        assert!(!calls.contains("kept-text"), "{calls}");
    }

    #[test]
    fn a_keyring_that_cannot_look_is_an_error_and_not_a_missing_entry() {
        // Setup
        let dir = scratch("keyring-locked");
        let locked = Keyring::Program(script(&dir, "locked", "echo 'the keyring is locked' >&2\nexit 1\n"));
        let empty = Keyring::Program(script(&dir, "empty", "exit 1\n"));

        // Execute
        let refused = [locked.entry("ENTRY").map(drop), locked.remove("ENTRY")]
            .map(|outcome| outcome.expect_err("refused").into_reason());
        let missing = [&empty, &Keyring::Program(dir.join("not-installed"))].map(|keyring| keyring.entry("ENTRY"));

        // Assert
        assert_eq!(refused, ["the system keyring cannot look for ENTRY: the keyring is locked"; 2]);
        assert!(missing.iter().all(|entry| matches!(entry, Ok(None))), "{missing:?}");
    }

    #[test]
    fn a_keyring_program_is_found_by_its_bare_name_or_by_a_relative_path() {
        // Setup
        // `sh` cannot run `lookup`, and the kernel does not run a source file, so both are found and then fail.
        let found = ["sh", "src/lib.rs"].map(|program| Keyring::Program(PathBuf::from(program)));
        let missing = ["egregore-no-such-keyring", "src/no-such-keyring"];

        // Execute
        let found = found.map(|keyring| keyring.entry("ENTRY"));
        let missing = missing.map(|program| Keyring::Program(PathBuf::from(program)).entry("ENTRY"));

        // Assert
        assert!(found.iter().all(Result::is_err), "{found:?}");
        assert!(missing.iter().all(|entry| matches!(entry, Ok(None))), "{missing:?}");
    }

    #[test]
    fn a_keyring_that_ends_without_reading_its_input_still_says_why() {
        // Setup
        let dir = scratch("keyring-deaf");
        let deaf = Keyring::Program(script(&dir, "deaf", "echo 'no collection' >&2\nexit 1\n"));
        // More than a pipe holds, so that the write fails however fast the program is.
        let value = "x".repeat(1 << 20);

        // Execute
        let refused = deaf.store("ENTRY", &value).expect_err("not kept").into_reason();

        // Assert
        assert_eq!(refused, "the system keyring did not keep ENTRY: no collection");
    }

    #[test]
    fn a_keyring_that_does_not_keep_an_entry_is_an_error_that_never_repeats_it() {
        // Setup
        let dir = scratch("keyring-refusing");
        let locked = "[ \"$1\" = store ] && echo \"no: $(cat)\" >&2\nexit 1\n";
        let locked = Keyring::Program(script(&dir, "locked", locked));
        let forgetful = Keyring::Program(script(&dir, "forgetful", "cat > /dev/null\n"));

        // Execute
        let errors = [&locked, &forgetful, &Keyring::Absent]
            .map(|keyring| keyring.store("ENTRY", "kept-text").expect_err("not kept").into_reason());

        // Assert
        assert_eq!(
            errors,
            [
                "the system keyring did not keep ENTRY: no: [REDACTED]",
                "the system keyring did not keep ENTRY",
                "this machine has no keyring",
            ]
        );
    }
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
