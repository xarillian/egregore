//! The secrets Egregore reads, the secrets file that says where each one comes from, and the credentials agents may
//! ask the daemon for.
//!
//! The secrets file, `~/.config/egregore/secrets.env`, holds one `NAME=source` line per secret. A source is the value
//! itself, a 1Password reference (`op://vault/item/field`), or a Bitwarden item (`bw://item`, its password).

use std::fmt;

use crate::error::{Error, Result};

/// A secret Egregore reads, known by the environment variable that can also hold it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Secret {
    GitHubToken,
    LinearApiKey,
    LinearClientId,
    LinearClientSecret,
    GitLabToken,
    ForgejoToken,
    TypesafeApiKey,
    ResendApiKey,
}

impl Secret {
    /// Every secret, in the order `egregore diagnose` lists them.
    pub const ALL: [Self; 8] = [
        Self::GitHubToken,
        Self::LinearApiKey,
        Self::LinearClientId,
        Self::LinearClientSecret,
        Self::GitLabToken,
        Self::ForgejoToken,
        Self::TypesafeApiKey,
        Self::ResendApiKey,
    ];

    /// Returns the name the secret goes by in the secrets file, the environment, and the keyring.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::GitHubToken => "GH_TOKEN",
            Self::LinearApiKey => "LINEAR_API_KEY",
            Self::LinearClientId => "LINEAR_CLIENT_ID",
            Self::LinearClientSecret => "LINEAR_CLIENT_SECRET",
            Self::GitLabToken => "GITLAB_TOKEN",
            Self::ForgejoToken => "FORGEJO_TOKEN",
            Self::TypesafeApiKey => "TYPESAFE_API_KEY",
            Self::ResendApiKey => "RESEND_API_KEY",
        }
    }

    /// Returns the other environment variables the secret's own tools read it from.
    #[must_use]
    pub const fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::GitHubToken => &["GITHUB_TOKEN"],
            Self::GitLabToken => &["GL_TOKEN"],
            Self::ForgejoToken
            | Self::LinearApiKey
            | Self::LinearClientId
            | Self::LinearClientSecret
            | Self::TypesafeApiKey
            | Self::ResendApiKey => &[],
        }
    }

    /// Returns the secret `name` names, matching aliases too.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|secret| secret.name() == name || secret.aliases().contains(&name))
    }

    /// Returns every environment variable name that can hold a secret, which agent terminals unset.
    pub fn variable_names() -> impl Iterator<Item = &'static str> {
        Self::ALL.into_iter().flat_map(|secret| std::iter::once(secret.name()).chain(secret.aliases().iter().copied()))
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A program that keeps secrets and asks the operator before it gives one out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordManager {
    OnePassword,
    Bitwarden,
}

impl PasswordManager {
    const ONE_PASSWORD: &str = "1Password";
    const BITWARDEN: &str = "Bitwarden";

    /// Returns the name the operator knows the password manager by.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OnePassword => Self::ONE_PASSWORD,
            Self::Bitwarden => Self::BITWARDEN,
        }
    }
}

impl fmt::Display for PasswordManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where the secrets file says a secret comes from.
#[derive(Clone, PartialEq, Eq)]
pub enum SecretSource {
    /// The value, written in the file.
    Literal(String),
    /// A 1Password secret reference, `op://vault/item/field`, kept whole.
    OnePassword(String),
    /// The name or id of a Bitwarden item whose password is the value.
    Bitwarden(String),
}

impl SecretSource {
    /// Reads a value from the secrets file as the source it names.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        if value.starts_with("op://") {
            return Self::OnePassword(value.to_owned());
        }
        match value.strip_prefix("bw://") {
            Some(item) => Self::Bitwarden(item.to_owned()),
            None => Self::Literal(value.to_owned()),
        }
    }

    /// Returns the password manager reference as the secrets file spells it, or `None` for a value written in the file.
    #[must_use]
    pub fn reference(&self) -> Option<String> {
        match self {
            Self::Literal(_) => None,
            Self::OnePassword(reference) => Some(reference.clone()),
            Self::Bitwarden(item) => Some(format!("bw://{item}")),
        }
    }

    /// Returns what kind of source this is, safe to print.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self.manager() {
            Some(manager) => manager.as_str(),
            None => "the secrets file",
        }
    }

    /// Returns the password manager that keeps the value, or `None` for a value written in the file.
    #[must_use]
    pub const fn manager(&self) -> Option<PasswordManager> {
        match self {
            Self::Literal(_) => None,
            Self::OnePassword(_) => Some(PasswordManager::OnePassword),
            Self::Bitwarden(_) => Some(PasswordManager::Bitwarden),
        }
    }
}

impl fmt::Debug for SecretSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Literal(_) => f.write_str("Literal([REDACTED])"),
            Self::OnePassword(reference) => f.debug_tuple("OnePassword").field(reference).finish(),
            Self::Bitwarden(item) => f.debug_tuple("Bitwarden").field(item).finish(),
        }
    }
}

/// The parsed secrets file: each secret it names and where that secret comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretsFile {
    entries: Vec<(Secret, SecretSource)>,
}

impl SecretsFile {
    /// Parses the secrets file's text.
    ///
    /// Lines are `NAME=source`, optionally prefixed with `export`, with blank lines and `#` comments skipped. A value
    /// may be wrapped in one pair of matching quotes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] naming the line when a line has no `=`, names a secret Egregore does not read,
    /// repeats a secret, or gives it no value. The message never holds a value.
    pub fn parse(text: &str) -> Result<Self> {
        let mut entries: Vec<(Secret, SecretSource)> = Vec::new();
        for (index, raw) in text.lines().enumerate() {
            let Some(line) = entry_line(raw) else {
                continue;
            };
            let number = index + 1;
            let (name, value) = line.split_once('=').ok_or_else(|| invalid_line(number, "it is not NAME=value"))?;
            let name = name.trim();
            let secret = Secret::named(name).ok_or_else(|| invalid_line(number, &unknown_secret(name)))?;
            if entries.iter().any(|(seen, _)| *seen == secret) {
                return Err(invalid_line(number, &format!("{secret} is already set above")));
            }
            let value = unquote(value.trim());
            if value.is_empty() {
                return Err(invalid_line(number, &format!("{secret} has no value")));
            }
            entries.push((secret, SecretSource::parse(value)));
        }
        Ok(Self { entries })
    }

    /// Returns where the file says `secret` comes from.
    #[must_use]
    pub fn source(&self, secret: Secret) -> Option<&SecretSource> {
        self.entries.iter().find(|(named, _)| *named == secret).map(|(_, source)| source)
    }

    /// Returns each secret the file names, in file order.
    pub fn entries(&self) -> impl Iterator<Item = (Secret, &SecretSource)> {
        self.entries.iter().map(|(secret, source)| (*secret, source))
    }
}

/// Returns `raw` without its surrounding space and `export`, or `None` for a blank line or a comment.
fn entry_line(raw: &str) -> Option<&str> {
    let line = raw.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    Some(line.strip_prefix("export ").map_or(line, str::trim_start))
}

/// Returns the name that `raw` spells `secret` with, or `None` when the line is about something else.
fn name_in(raw: &str, secret: Secret) -> Option<&str> {
    let (name, _) = entry_line(raw)?.split_once('=')?;
    let name = name.trim();
    (Secret::named(name) == Some(secret)).then_some(name)
}

/// Returns the secrets file's `text` with `secret` coming from the password manager reference in `source`, and every
/// other line as it was.
///
/// # Errors
///
/// Returns [`Error::Config`] when `text` does not parse, or when the file would not read back as `source`: for a value
/// that is not a reference, for one that names no item, and for one with a line break.
pub fn with_reference(text: &str, secret: Secret, source: &SecretSource) -> Result<String> {
    SecretsFile::parse(text)?;
    let refused = || Error::Config(format!("the reference for {secret} is not one that secrets.env can hold"));
    let reference = source.reference().ok_or_else(refused)?;
    if matches!(reference.as_str(), "op://" | "bw://") {
        return Err(refused());
    }
    let mut written = String::new();
    let mut is_set = false;
    for raw in text.split_inclusive('\n') {
        let Some(name) = name_in(raw, secret) else {
            written.push_str(raw);
            continue;
        };
        let export = if raw.trim_start().starts_with("export ") { "export " } else { "" };
        let line_end = raw.strip_prefix(raw.trim_end_matches(['\r', '\n'])).unwrap_or("\n");
        written.extend([export, name, "=", &reference, line_end]);
        is_set = true;
    }
    if !is_set {
        if !written.is_empty() && !written.ends_with('\n') {
            written.push('\n');
        }
        written.extend([secret.name(), "=", &reference, "\n"]);
    }
    match SecretsFile::parse(&written) {
        Ok(file) if file.source(secret) == Some(source) => Ok(written),
        Ok(_) | Err(_) => Err(refused()),
    }
}

/// Returns the secrets file's `text` without the line that sets `secret`, also under an alias, and every other line as
/// it was.
#[must_use]
pub fn without_secret(text: &str, secret: Secret) -> String {
    text.split_inclusive('\n').filter(|raw| name_in(raw, secret).is_none()).collect()
}

fn invalid_line(number: usize, reason: &str) -> Error {
    Error::Config(format!("secrets file line {number}: {reason}"))
}

fn unknown_secret(name: &str) -> String {
    let known: Vec<&str> = Secret::ALL.iter().map(|secret| secret.name()).collect();
    format!("`{name}` is not a secret Egregore reads; it reads {}", known.join(", "))
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value.strip_prefix(quote).and_then(|rest| rest.strip_suffix(quote)) {
            return inner;
        }
    }
    value
}

/// A credential an agent's tools ask the daemon for, made from the secrets the daemon holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Credential {
    /// A GitHub token for `gh`, `git`, and `egregore` commands.
    GitHub,
    /// The `Authorization` header value for Linear's API and MCP server.
    Linear,
    /// A GitLab token for `glab` and `egregore` commands.
    GitLab,
    /// A Forgejo token for `egregore` commands.
    Forgejo,
}

impl Credential {
    /// Every credential the daemon serves.
    pub const ALL: [Self; 4] = [Self::GitHub, Self::Linear, Self::GitLab, Self::Forgejo];

    /// Returns the word that names the credential on the command line and on the daemon's socket.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::Linear => "linear",
            Self::GitLab => "gitlab",
            Self::Forgejo => "forgejo",
        }
    }

    /// Returns the credential `word` names.
    #[must_use]
    pub fn named(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|credential| credential.as_str() == word)
    }
}

impl fmt::Display for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_line_names_a_secret_and_its_source() {
        // Setup
        let text = "# egregore\n\nexport TYPESAFE_API_KEY=op://Private/Typesafe/credential\nGITLAB_TOKEN = \"glpat-x\"\n\
                    LINEAR_CLIENT_SECRET=bw://linear-app\n";

        // Execute
        let file = SecretsFile::parse(text).expect("parses");

        // Assert
        assert_eq!(
            file.source(Secret::TypesafeApiKey),
            Some(&SecretSource::OnePassword("op://Private/Typesafe/credential".to_owned()))
        );
        assert_eq!(file.source(Secret::GitLabToken), Some(&SecretSource::Literal("glpat-x".to_owned())));
        assert_eq!(file.source(Secret::LinearClientSecret), Some(&SecretSource::Bitwarden("linear-app".to_owned())));
        assert_eq!(file.source(Secret::ResendApiKey), None);
    }

    #[test]
    fn each_source_names_its_password_manager_and_the_place_the_operator_knows() {
        // Setup
        let text = "GITLAB_TOKEN=glpat-x\nTYPESAFE_API_KEY=op://Private/Typesafe/credential\n\
                    LINEAR_CLIENT_SECRET=bw://linear-app\n";
        let file = SecretsFile::parse(text).expect("parses");

        // Execute
        let kept: Vec<_> = file.entries().map(|(_, source)| (source.manager(), source.kind())).collect();

        // Assert
        let (one_password, bitwarden) = (PasswordManager::OnePassword, PasswordManager::Bitwarden);
        assert_eq!(
            kept,
            [(None, "the secrets file"), (Some(one_password), "1Password"), (Some(bitwarden), "Bitwarden")]
        );
        assert_eq!([one_password, bitwarden].map(|manager| manager.to_string()), ["1Password", "Bitwarden"]);
    }

    #[test]
    fn an_alias_names_the_secret_it_stands_for() {
        // Setup
        let text = "GITHUB_TOKEN=ghp_x\nGL_TOKEN=glpat-y";

        // Execute
        let file = SecretsFile::parse(text).expect("parses");

        // Assert
        assert_eq!(file.source(Secret::GitHubToken), Some(&SecretSource::Literal("ghp_x".to_owned())));
        assert_eq!(file.source(Secret::GitLabToken), Some(&SecretSource::Literal("glpat-y".to_owned())));
    }

    #[test]
    fn a_misspelled_name_is_refused_with_the_names_egregore_reads() {
        // Setup
        let text = "TYPESAFE_KEY=sk-secret-value";

        // Execute
        let err = SecretsFile::parse(text).expect_err("unknown name").to_string();

        // Assert
        assert!(err.contains("line 1: `TYPESAFE_KEY` is not a secret Egregore reads"), "{err}");
        assert!(err.contains("TYPESAFE_API_KEY"), "{err}");
        assert!(!err.contains("sk-secret-value"), "{err}");
    }

    #[test]
    fn a_repeated_or_empty_secret_is_refused_by_line() {
        // Setup
        let repeated = "GH_TOKEN=a\nGITHUB_TOKEN=b";
        let empty = "\nRESEND_API_KEY=\"\"";

        // Execute
        let repeated_err = SecretsFile::parse(repeated).expect_err("repeated").to_string();
        let empty_err = SecretsFile::parse(empty).expect_err("empty").to_string();

        // Assert
        assert!(repeated_err.contains("line 2: GH_TOKEN is already set above"), "{repeated_err}");
        assert!(empty_err.contains("line 2: RESEND_API_KEY has no value"), "{empty_err}");
    }

    #[test]
    fn a_line_without_an_equals_sign_is_refused_without_echoing_it() {
        // Setup
        let text = "lin_api_pasted_by_mistake";

        // Execute
        let err = SecretsFile::parse(text).expect_err("no equals").to_string();

        // Assert
        assert_eq!(err, "Configuration error: secrets file line 1: it is not NAME=value");
    }

    #[test]
    fn a_literal_value_never_shows_in_debug_output() {
        // Setup
        let source = SecretSource::parse("ghp_live_token");

        // Execute
        let shown = format!("{source:?}");

        // Assert
        assert_eq!(shown, "Literal([REDACTED])");
    }

    #[test]
    fn agent_terminals_unset_every_name_a_secret_goes_by() {
        // Execute
        let names: Vec<&str> = Secret::variable_names().collect();

        // Assert
        assert!(names.contains(&"GH_TOKEN") && names.contains(&"GITHUB_TOKEN"), "{names:?}");
        assert!(names.contains(&"GL_TOKEN") && names.contains(&"LINEAR_CLIENT_SECRET"), "{names:?}");
        assert_eq!(names.len(), Secret::ALL.len() + 2);
    }

    #[test]
    fn a_credential_round_trips_through_its_word() {
        for credential in Credential::ALL {
            assert_eq!(Credential::named(credential.as_str()), Some(credential));
        }
        assert_eq!(Credential::named("typesafe"), None);
    }

    #[test]
    fn a_reference_that_the_file_would_not_read_back_is_refused() {
        for reference in ["bw://", "op://", "bw://a\nb", "bw://a\r\nb", "bw://trailing ", "not-a-reference"] {
            // Setup
            let source = SecretSource::parse(reference);

            // Execute
            let written = with_reference("# mine\n", Secret::ForgejoToken, &source);

            // Assert
            assert!(written.is_err(), "{reference:?}");
        }
    }

    #[test]
    fn a_replaced_entry_keeps_its_place_its_alias_and_its_export() {
        // Setup
        let text = "# mine\nexport GITHUB_TOKEN=ghp_x\nGL_TOKEN=glpat-y";
        let source = SecretSource::parse("bw://github");

        // Execute
        let written = with_reference(text, Secret::GitHubToken, &source).expect("written");

        // Assert
        assert_eq!(written, "# mine\nexport GITHUB_TOKEN=bw://github\nGL_TOKEN=glpat-y");
    }

    mod properties {
        use proptest::prelude::*;

        use super::*;

        /// How one secret stands in a generated file, if at all, and what stands above it.
        #[derive(Debug, Clone)]
        struct Entry {
            above: Option<String>,
            spelling: Option<usize>,
            is_exported: bool,
            source: String,
        }

        fn references() -> impl Strategy<Value = String> {
            prop_oneof!["op://[A-Za-z]{1,8}/[A-Za-z ]{0,8}x/[a-z]{1,8}", "bw://[a-z0-9 =#-]{0,8}[a-z]"]
        }

        fn entries() -> impl Strategy<Value = Vec<Entry>> {
            let above = proptest::option::of(prop_oneof![Just(String::new()), "# [a-zA-Z =:/]{0,16}"]);
            let source = prop_oneof!["[a-z0-9_-]{1,12}".boxed(), references().boxed()];
            let entry = (above, proptest::option::of(0..2_usize), any::<bool>(), source)
                .prop_map(|(above, spelling, is_exported, source)| Entry { above, spelling, is_exported, source });
            prop::collection::vec(entry, Secret::ALL.len())
        }

        /// Writes `entries` as a file, one for each secret, with `line_end` between lines and `last_end` after them.
        fn file_of(entries: &[Entry], line_end: &str, last_end: &str) -> String {
            let mut lines = Vec::new();
            for (secret, entry) in Secret::ALL.into_iter().zip(entries) {
                lines.extend(entry.above.clone());
                if let Some(spelling) = entry.spelling {
                    let names: Vec<&str> =
                        std::iter::once(secret.name()).chain(secret.aliases().iter().copied()).collect();
                    let export = if entry.is_exported { "export " } else { "" };
                    lines.push(format!("{export}{}={}", names[spelling % names.len()], entry.source));
                }
            }
            format!("{}{last_end}", lines.join(line_end))
        }

        fn others(text: &str, secret: Secret) -> Vec<&str> {
            text.lines().filter(|line| name_in(line, secret).is_none()).collect()
        }

        proptest! {
            #[test]
            fn a_written_reference_reads_back_and_every_other_line_stays(
                entries in entries(),
                line_end in prop_oneof![Just("\n"), Just("\r\n")],
                last_end in prop_oneof![Just(""), Just("\n")],
                secret in prop::sample::select(Secret::ALL.to_vec()),
                reference in references(),
            ) {
                // Setup
                let text = file_of(&entries, line_end, last_end);
                let source = SecretSource::parse(&reference);

                // Execute
                let written = with_reference(&text, secret, &source).expect("written");

                // Assert
                let file = SecretsFile::parse(&written).expect("parses");
                prop_assert_eq!(file.source(secret), Some(&source));
                prop_assert_eq!(others(&written, secret), others(&text, secret));
            }

            #[test]
            fn a_removed_secret_takes_only_its_own_line_with_it(
                entries in entries(),
                last_end in prop_oneof![Just(""), Just("\n")],
                secret in prop::sample::select(Secret::ALL.to_vec()),
            ) {
                // Setup
                let text = file_of(&entries, "\n", last_end);

                // Execute
                let written = without_secret(&text, secret);

                // Assert
                let file = SecretsFile::parse(&written).expect("parses");
                prop_assert_eq!(file.source(secret), None);
                prop_assert_eq!(others(&written, secret), others(&text, secret));
            }
        }
    }
}
