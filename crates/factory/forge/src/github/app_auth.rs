//! GitHub App JWT signing, installation token exchange, and on-disk caching.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::rand::SystemRandom;
use ring::rsa::KeyPair;
use ring::signature::RSA_PKCS1_SHA256;
use serde::{Deserialize, Serialize};

use egregore_factory_rules::app_permissions::{AppGrant, agent_permissions};
use egregore_factory_rules::daemon::GitHubAppConfig;
use egregore_factory_rules::error::{Error, Result};

use crate::http::TransportResult as _;

const DEFAULT_API_BASE: &str = "https://api.github.com";
const CACHE_FILENAME: &str = "github-app-token.json";
const AGENT_CACHE_FILENAME: &str = "github-app-agent-token.json";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Refreshes the cached installation token once fewer than five minutes remain before expiry.
const REFRESH_BUFFER_SECS: u64 = 300;
/// Backdates JWT `iat` by 60 seconds to absorb clock drift against GitHub.
const JWT_CLOCK_DRIFT_SECS: u64 = 60;
/// Requests a 9-minute JWT lifetime (under GitHub's 10-minute ceiling).
const JWT_LIFETIME_SECS: u64 = 540;

const PKCS1_HEADER: &str = "-----BEGIN RSA PRIVATE KEY-----";
const PKCS1_FOOTER: &str = "-----END RSA PRIVATE KEY-----";
const PKCS8_HEADER: &str = "-----BEGIN PRIVATE KEY-----";
const PKCS8_FOOTER: &str = "-----END PRIVATE KEY-----";

/// Which permissions a token carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenScope {
    /// Everything the installation was granted.
    FullGrant,
    /// What [`agent_permissions`] leaves of the grant.
    Agent,
}

/// Mints, caches, and refreshes GitHub App installation tokens.
pub struct GitHubAppTokenProvider {
    app_id: u64,
    installation_id: u64,
    scope: TokenScope,
    api_base: String,
    cache_path: PathBuf,
    key_pair: KeyPair,
    agent: ureq::Agent,
    cached_token: Mutex<Option<CachedInstallationToken>>,
    cached_slug: Mutex<Option<String>>,
}

impl fmt::Debug for GitHubAppTokenProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubAppTokenProvider")
            .field("app_id", &self.app_id)
            .field("installation_id", &self.installation_id)
            .field("scope", &self.scope)
            .field("api_base", &self.api_base)
            .field("cache_path", &self.cache_path)
            .field("key_pair", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedInstallationToken {
    app_id: u64,
    installation_id: u64,
    token: String,
    expires_at_epoch_secs: u64,
}

#[derive(Deserialize)]
struct AccessTokenResponse {
    token: String,
    expires_at: String,
    permissions: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct AppInfoResponse {
    slug: String,
    owner: Option<AppOwner>,
}

/// Account that owns the App. An enterprise owner has neither field.
#[derive(Deserialize)]
struct AppOwner {
    login: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl AppInfoResponse {
    /// Returns the URL of the App's permission settings, or the menu path when the owner's kind gives no known URL.
    fn settings_page(&self) -> String {
        let slug = &self.slug;
        let owner = self.owner.as_ref().map(|owner| (owner.kind.as_deref(), owner.login.as_deref()));
        match owner {
            Some((Some("Organization"), Some(login))) => {
                format!("https://github.com/organizations/{login}/settings/apps/{slug}/permissions")
            }
            Some((Some("User"), _)) => format!("https://github.com/settings/apps/{slug}/permissions"),
            _ => format!("Developer settings > GitHub Apps > {slug} > Permissions & events"),
        }
    }
}

impl GitHubAppTokenProvider {
    /// Creates a provider targeting `https://api.github.com` with the default XDG cache path.
    ///
    /// # Errors
    ///
    /// Returns an error if the config is invalid, the private key cannot be read or parsed, or no cache directory can
    /// be resolved.
    pub fn from_config(config: &GitHubAppConfig) -> Result<Self> {
        let cache_path = default_cache_path()?;
        Self::with_api_and_cache(config, DEFAULT_API_BASE, cache_path)
    }

    /// Creates a provider targeting a custom API base URL and cache file path.
    ///
    /// # Errors
    ///
    /// Returns an error if the config is invalid or the private key cannot be read or parsed.
    pub fn with_api_and_cache(
        config: &GitHubAppConfig,
        api_base: impl Into<String>,
        cache_path: PathBuf,
    ) -> Result<Self> {
        config.validate()?;
        let key_path = config.resolved_private_key_path()?;
        let key_pair = load_rsa_key_pair(&key_path)?;
        let http_config =
            ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(REQUEST_TIMEOUT)).build();
        Ok(Self {
            app_id: config.app_id,
            installation_id: config.installation_id,
            scope: TokenScope::FullGrant,
            api_base: api_base.into().trim_end_matches('/').to_owned(),
            cache_path,
            key_pair,
            agent: http_config.into(),
            cached_token: Mutex::new(None),
            cached_slug: Mutex::new(None),
        })
    }

    /// Narrows this provider to the tokens agents get, which cannot post a commit status. They are cached in a file of
    /// their own beside the full token's, so neither is ever handed out as the other.
    #[must_use]
    pub fn for_agents(mut self) -> Self {
        self.scope = TokenScope::Agent;
        self.cache_path = self.cache_path.with_file_name(AGENT_CACHE_FILENAME);
        self.cached_token = Mutex::new(None);
        self
    }

    /// Returns a valid installation token, reusing the cached token until five minutes before it expires.
    ///
    /// # Errors
    ///
    /// Returns an error if signing the JWT or exchanging it for an installation token fails.
    pub fn token(&self) -> Result<String> {
        self.token_at(now_epoch_secs()?)
    }

    /// Returns a valid installation token evaluated at `now_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns an error if signing the JWT or exchanging it for an installation token fails.
    pub fn token_at(&self, now_epoch_secs: u64) -> Result<String> {
        let mut guard = self
            .cached_token
            .lock()
            .map_err(|err| Error::Forge(format!("GitHub App token cache lock poisoned: {err}")))?;

        if let Some(entry) = guard.as_ref()
            && self.is_fresh(entry, now_epoch_secs)
        {
            return Ok(entry.token.clone());
        }

        if let Some(entry) = read_disk_cache(&self.cache_path)
            && self.is_fresh(&entry, now_epoch_secs)
        {
            let token = entry.token.clone();
            *guard = Some(entry);
            return Ok(token);
        }

        let fresh = self.exchange_installation_token(now_epoch_secs)?;
        crate::http::write_private_json(&self.cache_path, &fresh, "GitHub App token cache")?;
        let token = fresh.token.clone();
        *guard = Some(fresh);
        Ok(token)
    }

    /// Drops any in-memory and on-disk cached token so the next call exchanges a fresh one.
    pub fn invalidate(&self) {
        if let Ok(mut guard) = self.cached_token.lock() {
            *guard = None;
        }
        let _removed = fs::remove_file(&self.cache_path);
    }

    /// Returns the GitHub App slug from `GET /app`, caching it for the lifetime of this provider.
    ///
    /// # Errors
    ///
    /// Returns an error if signing the JWT or calling `GET /app` fails.
    pub fn app_slug(&self) -> Result<String> {
        let mut guard = self
            .cached_slug
            .lock()
            .map_err(|err| Error::Forge(format!("GitHub App slug cache lock poisoned: {err}")))?;
        if let Some(slug) = guard.as_ref() {
            return Ok(slug.clone());
        }
        let info = self.app_info()?;
        *guard = Some(info.slug.clone());
        Ok(info.slug)
    }

    /// Returns the bot login (`<slug>[bot]`) for this GitHub App.
    ///
    /// # Errors
    ///
    /// Returns an error if looking up the App slug fails.
    pub fn bot_login(&self) -> Result<String> {
        Ok(format!("{}[bot]", self.app_slug()?))
    }

    /// Returns the permissions GitHub granted this installation, and where to change them.
    ///
    /// Always exchanges a new token, because a cached one may predate a change to the grant. Leaves the cached token
    /// alone and drops the new one. When `GET /app` fails, `settings_page` is the menu path without the App's name, so
    /// the permissions already read still reach the caller.
    ///
    /// # Errors
    ///
    /// Returns an error if signing the JWT or exchanging it fails, or if GitHub's answer lists no permissions.
    pub fn grant(&self) -> Result<AppGrant> {
        let permissions = self.granted_permissions(now_epoch_secs()?)?;
        let settings_page = self.app_info().map_or_else(
            |_| "Developer settings > GitHub Apps > Permissions & events".to_owned(),
            |info| info.settings_page(),
        );
        Ok(AppGrant { permissions, settings_page })
    }

    fn app_info(&self) -> Result<AppInfoResponse> {
        let jwt = self.sign_jwt(now_epoch_secs()?)?;
        let url = format!("{}/app", self.api_base);
        let response = super::with_github_headers(self.agent.get(&url), &jwt).call().transport()?;
        crate::http::read_json_response("GET", "/app", response)
    }

    fn is_fresh(&self, entry: &CachedInstallationToken, now_epoch_secs: u64) -> bool {
        entry.app_id == self.app_id
            && entry.installation_id == self.installation_id
            && now_epoch_secs.saturating_add(REFRESH_BUFFER_SECS) < entry.expires_at_epoch_secs
    }

    fn sign_jwt(&self, now_epoch_secs: u64) -> Result<String> {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
        let claims_json = serde_json::json!({
            "iat": now_epoch_secs.saturating_sub(JWT_CLOCK_DRIFT_SECS),
            "exp": now_epoch_secs.saturating_add(JWT_LIFETIME_SECS),
            "iss": self.app_id.to_string(),
        });
        let claims = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&claims_json)
                .map_err(|err| Error::Forge(format!("failed to encode JWT claims: {err}")))?,
        );
        let signing_input = format!("{header}.{claims}");
        let rng = SystemRandom::new();
        let mut signature = vec![0_u8; self.key_pair.public().modulus_len()];
        self.key_pair
            .sign(&RSA_PKCS1_SHA256, &rng, signing_input.as_bytes(), &mut signature)
            .map_err(|err| Error::Forge(format!("failed to sign GitHub App JWT: {err}")))?;
        let signature_b64 = URL_SAFE_NO_PAD.encode(&signature);
        Ok(format!("{signing_input}.{signature_b64}"))
    }

    fn granted_permissions(&self, now_epoch_secs: u64) -> Result<BTreeMap<String, String>> {
        self.request_installation_token(now_epoch_secs, None)?
            .permissions
            .ok_or_else(|| Error::Forge("GitHub did not list the installation's permissions".to_owned()))
    }

    /// Exchanges a JWT for a token limited to `permissions`, or for one with the whole grant when `None`.
    fn request_installation_token(
        &self,
        now_epoch_secs: u64,
        permissions: Option<&BTreeMap<&str, &str>>,
    ) -> Result<AccessTokenResponse> {
        let jwt = self.sign_jwt(now_epoch_secs)?;
        let path = format!("/app/installations/{}/access_tokens", self.installation_id);
        let url = format!("{}{path}", self.api_base);
        let request = super::with_github_headers(self.agent.post(&url), &jwt);
        let response = match permissions {
            Some(permissions) => request.send_json(serde_json::json!({ "permissions": permissions })),
            None => request.send_empty(),
        }
        .transport()?;
        crate::http::read_json_response("POST", &path, response)
    }

    fn exchange_installation_token(&self, now_epoch_secs: u64) -> Result<CachedInstallationToken> {
        let body = match self.scope {
            TokenScope::FullGrant => self.request_installation_token(now_epoch_secs, None)?,
            TokenScope::Agent => {
                let permissions = agent_permissions(&self.granted_permissions(now_epoch_secs)?);
                self.request_installation_token(now_epoch_secs, Some(&permissions))?
            }
        };
        let expires_at_epoch_secs = crate::http::parse_rfc3339_epoch_secs(&body.expires_at).ok_or_else(|| {
            Error::Forge(format!("GitHub App access token had invalid expires_at `{}`", body.expires_at))
        })?;
        Ok(CachedInstallationToken {
            app_id: self.app_id,
            installation_id: self.installation_id,
            token: body.token,
            expires_at_epoch_secs,
        })
    }
}

fn default_cache_path() -> Result<PathBuf> {
    crate::http::xdg_path("XDG_CACHE_HOME", &[".cache"], CACHE_FILENAME, "the GitHub App token cache")
}

fn now_epoch_secs() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|err| Error::Forge(format!("system clock is before Unix epoch: {err}")))
}

fn load_rsa_key_pair(path: &Path) -> Result<KeyPair> {
    let pem = fs::read_to_string(path)
        .map_err(|err| Error::Config(format!("failed to read GitHub App private key {}: {err}", path.display())))?;
    if let Some(der) = decode_pem_block(&pem, PKCS1_HEADER, PKCS1_FOOTER)? {
        return KeyPair::from_der(&der)
            .map_err(|err| Error::Config(format!("invalid PKCS#1 RSA private key in {}: {err}", path.display())));
    }
    if let Some(der) = decode_pem_block(&pem, PKCS8_HEADER, PKCS8_FOOTER)? {
        return KeyPair::from_pkcs8(&der)
            .map_err(|err| Error::Config(format!("invalid PKCS#8 RSA private key in {}: {err}", path.display())));
    }
    Err(Error::Config(format!(
        "GitHub App private key {} must contain a PEM `{PKCS1_HEADER}` or `{PKCS8_HEADER}` block",
        path.display()
    )))
}

fn decode_pem_block(pem: &str, header: &str, footer: &str) -> Result<Option<Vec<u8>>> {
    let mut inside = false;
    let mut encoded = String::new();
    for line in pem.lines().map(str::trim) {
        if line == header {
            inside = true;
            continue;
        }
        if line == footer && inside {
            let bytes = STANDARD
                .decode(encoded.as_bytes())
                .map_err(|err| Error::Config(format!("invalid base64 in PEM private key: {err}")))?;
            return Ok(Some(bytes));
        }
        if inside {
            encoded.push_str(line);
        }
    }
    Ok(None)
}

fn read_disk_cache(path: &Path) -> Option<CachedInstallationToken> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::AppInfoResponse;

    #[test]
    fn the_settings_page_follows_the_kind_of_owner() -> serde_json::Result<()> {
        // Setup
        let app = |owner: Value| serde_json::from_value::<AppInfoResponse>(json!({ "slug": "bot", "owner": owner }));
        let organization = app(json!({ "login": "coven", "type": "Organization" }))?;
        let user = app(json!({ "login": "ada", "type": "User" }))?;
        let enterprise = app(json!({ "slug": "megacorp" }))?;

        // Execute
        let pages = [organization.settings_page(), user.settings_page(), enterprise.settings_page()];

        // Assert
        assert_eq!(
            pages,
            [
                "https://github.com/organizations/coven/settings/apps/bot/permissions",
                "https://github.com/settings/apps/bot/permissions",
                "Developer settings > GitHub Apps > bot > Permissions & events",
            ]
        );
        Ok(())
    }
}
