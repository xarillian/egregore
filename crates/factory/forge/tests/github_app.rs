//! The GitHub App identity: minting, caching, and refreshing installation tokens against a fake GitHub API.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use egregore_factory_forge::github::{GitHubAdapter, GitHubAppTokenProvider, GitHubAuth};
use egregore_factory_rules::daemon::GitHubAppConfig;
use egregore_factory_rules::ports::{CodeForge, RepoId};
use egregore_test_support::git::TempRepo;
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const APP_ID: u64 = 6_126_230;
const INSTALLATION_ID: u64 = 190_686_069;
const TOKEN_PATH: &str = "/app/installations/190686069/access_tokens";
/// `2030-01-01T00:00:00Z`, when every token the fake API mints expires.
const EXPIRES_AT: u64 = 1_893_456_000;

/// A throwaway RSA key in `dir`, as GitHub hands out App keys, and its public half.
fn generate_app_key(dir: &Path) -> TestResult<(PathBuf, PathBuf)> {
    let key = dir.join("app.pem");
    let public = dir.join("app.pub.pem");
    run_openssl(&["genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", path_str(&key)?])?;
    run_openssl(&["pkey", "-in", path_str(&key)?, "-pubout", "-out", path_str(&public)?])?;
    Ok((key, public))
}

fn run_openssl(args: &[&str]) -> TestResult<String> {
    let output = Command::new("openssl").args(args).output()?;
    if !output.status.success() {
        return Err(format!("openssl {args:?} failed: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn path_str(path: &Path) -> TestResult<&str> {
    path.to_str().ok_or_else(|| "non-UTF-8 temp path".into())
}

fn authorization(request: &RecordedRequest) -> Option<&str> {
    request.headers.get("authorization").map(String::as_str)
}

/// Returns the exchange's answer with the next token after the `minted` ones.
fn mint(minted: &AtomicU32) -> Value {
    let n = minted.fetch_add(1, Ordering::SeqCst) + 1;
    json!({ "token": format!("ghs_{n}"), "expires_at": "2030-01-01T00:00:00Z" })
}

/// Answers the token exchange with `ghs_1`, `ghs_2`, ... in turn, all expiring at [`EXPIRES_AT`].
fn fake_github() -> std::io::Result<MockHttpServer> {
    let minted = AtomicU32::new(0);
    MockHttpServer::with_handler(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", TOKEN_PATH) => MockResponse::json(201, mint(&minted).to_string()),
        ("GET", "/repos/xarillian/egregore/issues/7/events?per_page=100&page=1") => {
            if authorization(req) == Some("Bearer ghs_1") {
                MockResponse::json(401, r#"{"message":"Bad credentials"}"#.to_owned())
            } else {
                MockResponse::json(200, "[]".to_owned())
            }
        }
        _ => MockResponse::json(404, "{}".to_owned()),
    })
}

/// Answers the token exchange with `ghs_1`, `ghs_2`, ... and `granted` as the permissions, and `GET /app` with `owner`
/// and a requested permission that the installation was never granted. `GET /app` fails when `owner` is `None`.
fn fake_app(granted: Option<Value>, owner: Option<Value>) -> std::io::Result<MockHttpServer> {
    let minted = AtomicU32::new(0);
    MockHttpServer::with_handler(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", TOKEN_PATH) => {
            let mut body = mint(&minted);
            if let Some(granted) = &granted {
                body["permissions"] = granted.clone();
            }
            MockResponse::json(201, body.to_string())
        }
        ("GET", "/app") => match &owner {
            Some(owner) => MockResponse::json(
                200,
                json!({ "slug": "servitor", "owner": owner, "permissions": { "checks": "read" } }).to_string(),
            ),
            None => MockResponse::json(502, "{}".to_owned()),
        },
        _ => MockResponse::json(404, "{}".to_owned()),
    })
}

fn user_owner() -> Value {
    json!({ "login": "xarillian", "type": "User" })
}

fn provider(server: &MockHttpServer, key: &Path, cache: &Path) -> TestResult<GitHubAppTokenProvider> {
    let config = GitHubAppConfig { app_id: APP_ID, installation_id: INSTALLATION_ID, private_key_path: key.to_owned() };
    Ok(GitHubAppTokenProvider::with_api_and_cache(&config, server.base_url(), cache.to_owned())?)
}

fn token_exchanges(server: &MockHttpServer) -> Vec<RecordedRequest> {
    server.requests().into_iter().filter(|r| r.method == "POST" && r.path == TOKEN_PATH).collect()
}

/// Checks the JWT's RS256 signature against `public_key` with openssl and returns its claims.
fn verified_claims(jwt: &str, public_key: &Path, dir: &Path) -> TestResult<serde_json::Value> {
    let mut parts = jwt.split('.');
    let (Some(header), Some(claims), Some(signature), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(format!("not a three-part JWT: {jwt}").into());
    };
    let signed = dir.join("signed.txt");
    let signature_file = dir.join("signature.bin");
    std::fs::write(&signed, format!("{header}.{claims}"))?;
    std::fs::write(&signature_file, base64url_decode(signature)?)?;
    let verdict = run_openssl(&[
        "dgst",
        "-sha256",
        "-verify",
        path_str(public_key)?,
        "-signature",
        path_str(&signature_file)?,
        path_str(&signed)?,
    ])?;
    assert_eq!(verdict.trim(), "Verified OK");
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&base64url_decode(header)?)?["alg"], "RS256");
    Ok(serde_json::from_slice(&base64url_decode(claims)?)?)
}

fn base64url_decode(text: &str) -> TestResult<Vec<u8>> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bits: u32 = 0;
    let mut width = 0;
    let mut out = Vec::new();
    for byte in text.bytes() {
        let value = ALPHABET.iter().position(|&c| c == byte).ok_or("invalid base64url byte")?;
        bits = (bits << 6) | u32::try_from(value)?;
        width += 6;
        if width >= 8 {
            width -= 8;
            out.push(u8::try_from((bits >> width) & 0xff)?);
        }
    }
    Ok(out)
}

#[test]
fn the_first_token_is_minted_with_a_signed_jwt_naming_the_app() -> TestResult {
    // Setup
    let dir = TempRepo::new("app-mint")?;
    let (key, public) = generate_app_key(&dir.path)?;
    let server = fake_github()?;
    let now = EXPIRES_AT - 3_600;

    // Execute
    let token = provider(&server, &key, &dir.path.join("cache.json"))?.token_at(now)?;

    // Assert
    assert_eq!(token, "ghs_1");
    let exchanges = token_exchanges(&server);
    assert_eq!(exchanges.len(), 1);
    let jwt = authorization(&exchanges[0]).and_then(|a| a.strip_prefix("Bearer ")).ok_or("no bearer JWT")?;
    let claims = verified_claims(jwt, &public, &dir.path)?;
    assert_eq!(claims["iss"], APP_ID.to_string());
    assert_eq!(claims["iat"], now - 60);
    assert_eq!(claims["exp"], now + 540);
    Ok(())
}

#[test]
fn a_cached_token_is_reused_across_providers_until_five_minutes_before_it_expires() -> TestResult {
    // Setup
    let dir = TempRepo::new("app-cache")?;
    let (key, _public) = generate_app_key(&dir.path)?;
    let server = fake_github()?;
    let cache = dir.path.join("cache.json");
    let first = provider(&server, &key, &cache)?;
    assert_eq!(first.token_at(EXPIRES_AT - 3_600)?, "ghs_1");

    // Execute
    let from_disk = provider(&server, &key, &cache)?.token_at(EXPIRES_AT - 301)?;
    let refreshed = first.token_at(EXPIRES_AT - 300)?;

    // Assert
    assert_eq!(from_disk, "ghs_1");
    assert_eq!(refreshed, "ghs_2");
    assert_eq!(token_exchanges(&server).len(), 2);
    Ok(())
}

#[test]
fn a_rejected_token_is_dropped_and_the_call_retried_once_with_a_fresh_one() -> TestResult {
    // Setup
    let dir = TempRepo::new("app-401")?;
    let (key, _public) = generate_app_key(&dir.path)?;
    let server = fake_github()?;
    let auth = GitHubAuth::App(Arc::new(provider(&server, &key, &dir.path.join("cache.json"))?));
    let forge = GitHubAdapter::with_urls_and_auth(
        RepoId::parse("xarillian/egregore")?,
        server.base_url(),
        format!("{}/graphql", server.base_url()),
        auth,
    );

    // Execute
    let events = forge.list_issue_events(7)?;

    // Assert
    assert!(events.is_empty());
    let used: Vec<Option<String>> =
        server.requests().iter().filter(|r| r.method == "GET").map(|r| authorization(r).map(str::to_owned)).collect();
    assert_eq!(used, [Some("Bearer ghs_1".to_owned()), Some("Bearer ghs_2".to_owned())]);
    assert_eq!(token_exchanges(&server).len(), 2);
    Ok(())
}

#[test]
fn an_installation_token_from_the_daemon_is_a_bot_and_never_asks_for_the_user() -> TestResult {
    // Setup
    let server = MockHttpServer::with_handler(|req| {
        if req.path == "/graphql" {
            return MockResponse::json(200, r#"{"data":{"viewer":{"login":"egregore-servitor[bot]"}}}"#.to_owned());
        }
        MockResponse::json(403, r#"{"message":"Resource not accessible by integration"}"#.to_owned())
    })?;
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("acme/app")?,
        server.base_url(),
        format!("{}/graphql", server.base_url()),
        "ghs_from_the_daemon",
    );

    // Execute
    let actor = forge.authenticated_actor()?;

    // Assert
    assert_eq!((actor.login.as_str(), actor.is_bot), ("egregore-servitor[bot]", true));
    assert!(server.requests().iter().all(|request| request.path != "/user"));
    Ok(())
}

#[test]
fn the_grant_is_what_the_installation_holds_and_not_what_the_app_requests() -> TestResult {
    // Setup
    let dir = TempRepo::new("app-grant")?;
    let (key, _public) = generate_app_key(&dir.path)?;
    let server = fake_app(Some(json!({ "contents": "write", "metadata": "read" })), Some(user_owner()))?;

    // Execute
    let grant = provider(&server, &key, &dir.path.join("cache.json"))?.grant()?;

    // Assert
    let granted: Vec<(&str, &str)> = grant.permissions.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    assert_eq!(granted, [("contents", "write"), ("metadata", "read")]);
    Ok(())
}

#[test]
fn reading_the_grant_asks_for_a_new_token_and_leaves_the_cached_one_alone() -> TestResult {
    // Setup
    let dir = TempRepo::new("app-grant-cache")?;
    let (key, _public) = generate_app_key(&dir.path)?;
    let server = fake_app(Some(json!({})), Some(user_owner()))?;
    let cache = dir.path.join("cache.json");
    let app = provider(&server, &key, &cache)?;
    let now = EXPIRES_AT - 3_600;
    app.token_at(now)?;
    let cached = std::fs::read_to_string(&cache)?;

    // Execute
    app.grant()?;

    // Assert
    assert_eq!(token_exchanges(&server).len(), 2);
    assert_eq!(std::fs::read_to_string(&cache)?, cached);
    assert_eq!(app.token_at(now)?, "ghs_1");
    Ok(())
}

#[test]
fn the_settings_page_follows_the_kind_of_account_that_owns_the_app() -> TestResult {
    // Setup
    let dir = TempRepo::new("app-settings-page")?;
    let (key, _public) = generate_app_key(&dir.path)?;
    let cache = dir.path.join("cache.json");
    let owners = [user_owner(), json!({ "login": "acme", "type": "Organization" }), json!({ "slug": "big-corp" })];

    // Execute
    let pages = owners
        .into_iter()
        .map(|owner| Ok(provider(&fake_app(Some(json!({})), Some(owner))?, &key, &cache)?.grant()?.settings_page))
        .collect::<TestResult<Vec<String>>>()?;

    // Assert
    assert_eq!(
        pages,
        [
            "https://github.com/settings/apps/servitor/permissions",
            "https://github.com/organizations/acme/settings/apps/servitor/permissions",
            "Developer settings > GitHub Apps > servitor > Permissions & events",
        ]
    );
    Ok(())
}

#[test]
fn an_exchange_that_lists_no_permissions_fails_the_grant_but_still_gives_a_token() -> TestResult {
    // Setup
    let dir = TempRepo::new("app-no-permissions")?;
    let (key, _public) = generate_app_key(&dir.path)?;
    let server = fake_app(None, Some(user_owner()))?;
    let app = provider(&server, &key, &dir.path.join("cache.json"))?;

    // Execute
    let grant = app.grant();
    let token = app.token_at(EXPIRES_AT - 3_600)?;

    // Assert
    let reason = grant.err().ok_or("the grant was read without permissions")?.to_string();
    assert!(reason.contains("did not list the installation's permissions"), "{reason}");
    assert_eq!(token, "ghs_2");
    Ok(())
}

#[test]
fn the_grant_survives_a_failed_lookup_of_the_app() -> TestResult {
    // Setup
    let dir = TempRepo::new("app-lookup-fails")?;
    let (key, _public) = generate_app_key(&dir.path)?;
    let server = fake_app(Some(json!({ "contents": "read" })), None)?;

    // Execute
    let grant = provider(&server, &key, &dir.path.join("cache.json"))?.grant()?;

    // Assert
    assert_eq!(grant.permissions.get("contents").map(String::as_str), Some("read"));
    assert_eq!(grant.settings_page, "Developer settings > GitHub Apps > Permissions & events");
    Ok(())
}

#[test]
fn an_agents_token_reads_statuses_and_asks_for_nothing_above_the_grant() -> TestResult {
    // Setup
    let dir = TempRepo::new("app-agent-token")?;
    let (key, _public) = generate_app_key(&dir.path)?;
    let granted = json!({
        "metadata": "read",
        "contents": "write",
        "issues": "read",
        "pull_requests": "write",
        "checks": "write",
        "statuses": "write",
        "administration": "write"
    });
    let server = fake_app(Some(granted), Some(user_owner()))?;

    // Execute
    provider(&server, &key, &dir.path.join("cache.json"))?.for_agents().token_at(EXPIRES_AT - 3_600)?;

    // Assert
    let exchanges = token_exchanges(&server);
    let asked: Value = serde_json::from_str(&exchanges.last().ok_or("no exchange")?.body)?;
    let expected = json!({ "permissions": {
        "metadata": "read",
        "contents": "write",
        "issues": "read",
        "pull_requests": "write",
        "checks": "read",
        "statuses": "read"
    } });
    assert_eq!(asked, expected);
    Ok(())
}

#[test]
fn a_cached_full_token_never_goes_to_an_agent() -> TestResult {
    // Setup
    let dir = TempRepo::new("app-agent-cache")?;
    let (key, _public) = generate_app_key(&dir.path)?;
    let server = fake_app(Some(json!({ "statuses": "write" })), Some(user_owner()))?;
    let cache = dir.path.join("cache.json");
    let now = EXPIRES_AT - 3_600;
    let full = provider(&server, &key, &cache)?;
    let full_token = full.token_at(now)?;

    // Execute
    let agents = full.for_agents().token_at(now)?;
    let from_disk =
        [provider(&server, &key, &cache)?.token_at(now)?, provider(&server, &key, &cache)?.for_agents().token_at(now)?];

    // Assert
    assert_ne!(agents, full_token);
    assert_eq!(from_disk, [full_token, agents]);
    Ok(())
}
