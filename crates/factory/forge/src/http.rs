//! Shared HTTP transport, response, pagination, timestamp, path-encoding, and private cache helpers for forge adapters.
//! The transport and error-body helpers also serve the factory's other HTTP clients, such as the Jev classifier.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use egregore_contracts::FORGE_REQUEST_TIMEOUT;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::HeadGuarded;
use egregore_factory_rules::ports::RepoId;

/// A forge's answer to one request.
pub type Response = ureq::http::Response<ureq::Body>;

/// Builds the blocking agent every adapter sends through. It hands back error statuses as responses, so each adapter
/// reads the status itself.
pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(FORGE_REQUEST_TIMEOUT)).build().into()
}

/// Converts a transport failure, one that left no response to read, into [`Error::Http`].
pub trait TransportResult<T> {
    /// Returns the value, or the transport failure as [`Error::Http`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] when the request left no response to read.
    fn transport(self) -> Result<T>;
}

impl<T> TransportResult<T> for std::result::Result<T, ureq::Error> {
    fn transport(self) -> Result<T> {
        self.map_err(|err| Error::Http(err.to_string()))
    }
}

/// Returns `response` when its status is a success.
///
/// # Errors
///
/// Returns [`Error::Forge`] naming `method`, `path`, the status, and the body the forge sent.
pub(crate) fn require_success(method: &str, path: &str, mut response: Response) -> Result<Response> {
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(response);
    }
    Err(Error::Forge(format!("{method} {path} failed with HTTP {status}: {}", error_body(&mut response))))
}

/// Reads a successful `response` to `method` `path` as JSON.
///
/// # Errors
///
/// Returns [`Error::Forge`] when the status is not a success or the body is not the expected JSON.
pub(crate) fn read_json_response<T: DeserializeOwned>(method: &str, path: &str, response: Response) -> Result<T> {
    require_success(method, path, response)?
        .body_mut()
        .read_json()
        .map_err(|err| Error::Forge(format!("invalid JSON on {method} {path}: {err}")))
}

/// Reads the forge's answer to a write to `path` that may name the head SHA it expects. `moved_status` is the status
/// the forge answers when the branch moved first, or `None` when the write names no head.
pub(crate) fn read_head_guarded(
    method: &str,
    path: &str,
    response: Response,
    moved_status: Option<u16>,
) -> Result<HeadGuarded> {
    if moved_status == Some(response.status().as_u16()) {
        return Ok(HeadGuarded::HeadMoved);
    }
    require_success(method, path, response).map(|_| HeadGuarded::Applied)
}

/// Reads the body of a failed response for an error message. A body that cannot be read leaves the message without
/// it, since the status already says the request failed.
pub fn error_body(response: &mut Response) -> String {
    response.body_mut().read_to_string().unwrap_or_else(|_| String::new())
}

/// The envelope a GraphQL API wraps every answer in.
///
/// `data` stays untyped until the errors are read, since an API answers a field it refuses with both an error and a null
/// that `T` may not allow.
#[derive(Debug, Deserialize)]
pub(crate) struct GraphQlEnvelope {
    data: Option<serde_json::Value>,
    errors: Option<Vec<GraphQlError>>,
}

#[derive(Debug, Deserialize)]
struct GraphQlError {
    message: String,
    path: Option<Vec<serde_json::Value>>,
}

impl GraphQlError {
    fn field(&self) -> Option<String> {
        let names: Vec<&str> = self.path.as_ref()?.iter().filter_map(serde_json::Value::as_str).collect();
        (!names.is_empty()).then(|| names.join("."))
    }
}

impl GraphQlEnvelope {
    /// Returns the answer's data, or the errors `api` reported through `to_error`, each distinct one once.
    pub(crate) fn into_data<T: DeserializeOwned>(self, api: &str, to_error: fn(String) -> Error) -> Result<T> {
        if let Some(errors) = self.errors
            && !errors.is_empty()
        {
            let mut described: Vec<String> = Vec::new();
            for error in errors {
                let text = match error.field() {
                    Some(field) => format!("{} (reading {field})", error.message),
                    None => error.message,
                };
                if !described.contains(&text) {
                    described.push(text);
                }
            }
            return Err(to_error(format!("{api} errors: {}", described.join("; "))));
        }
        let data = self.data.ok_or_else(|| to_error(format!("{api} response had no `data` field")))?;
        serde_json::from_value(data).map_err(|err| to_error(format!("{api} data has an unexpected shape: {err}")))
    }
}

/// Parses the RFC 3339 time the forge wrote on `what` into Unix epoch seconds.
///
/// # Errors
///
/// Returns [`Error::Forge`] naming `what` when the time is unreadable.
pub(crate) fn forge_epoch_secs(what: &dyn std::fmt::Display, iso: &str) -> Result<u64> {
    parse_rfc3339_epoch_secs(iso).ok_or_else(|| Error::Forge(format!("{what} has an unreadable time {iso}")))
}

/// Reads the time a forge gave for the opening of pull request `number`, if it gave one.
pub(crate) fn opened_at(number: u64, iso: Option<&str>) -> Result<Option<u64>> {
    iso.map(|iso| forge_epoch_secs(&format!("pull request {number}"), iso)).transpose()
}

pub(crate) use egregore_contracts::time::parse_rfc3339_epoch_secs;
pub(crate) use egregore_contracts::xdg_path;

/// Writes `value` as JSON to `path` atomically with mode `0600` on Unix so cached tokens stay private.
pub(crate) fn write_private_json<T: Serialize>(path: &Path, value: &T, label: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            Error::Forge(format!("failed to create directory for {label} {}: {err}", parent.display()))
        })?;
    }
    let payload =
        serde_json::to_vec(value).map_err(|err| Error::Forge(format!("failed to serialize {label}: {err}")))?;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let tmp_name = format!(
        ".{}.tmp.{}.{nanos}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("cache.json"),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let mut file = open_private_file(&tmp_path, label)?;
    file.write_all(&payload)
        .map_err(|err| Error::Forge(format!("failed to write {label} {}: {err}", tmp_path.display())))?;
    file.sync_all().map_err(|err| Error::Forge(format!("failed to sync {label} {}: {err}", tmp_path.display())))?;
    drop(file);
    fs::rename(&tmp_path, path).map_err(|err| {
        let _cleanup = fs::remove_file(&tmp_path);
        Error::Forge(format!("failed to move {label} into {}: {err}", path.display()))
    })
}

#[cfg(unix)]
fn open_private_file(path: &Path, label: &str) -> Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|err| Error::Forge(format!("failed to create private {label} {}: {err}", path.display())))
}

#[cfg(not(unix))]
fn open_private_file(path: &Path, label: &str) -> Result<fs::File> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|err| Error::Forge(format!("failed to create private {label} {}: {err}", path.display())))
}

/// Returns the first open pull request in `newest_first`, or else the newest one.
pub(crate) fn open_or_newest<T>(newest_first: Vec<T>, is_open: impl Fn(&T) -> bool) -> Option<T> {
    let index = newest_first.iter().position(is_open).unwrap_or(0);
    newest_first.into_iter().nth(index)
}

/// Percent-encodes a single URL path segment, leaving unreserved URI characters untouched.
pub(crate) fn encode_path_segment(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _res = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Number of items a forge list asks for per page, the largest GitHub and GitLab both serve.
pub(crate) const PAGE_SIZE: usize = 100;

/// Reads every page of the list at `path`, fetching each paged path with `fetch_page` until a page comes back short
/// of `page_size`. `size_param` is the query parameter that sets the page size, such as `per_page`.
pub(crate) fn read_all_pages<T>(
    path: &str,
    size_param: &str,
    page_size: usize,
    fetch_page: impl FnMut(&str) -> Result<Vec<T>>,
) -> Result<Vec<T>> {
    read_pages_until(path, size_param, page_size, fetch_page, |_| false)
}

/// Reads the pages of the list at `path` as [`read_all_pages`] does, but no page after the first one with an item that
/// `is_past` accepts. The items of that page are all returned.
pub(crate) fn read_pages_until<T>(
    path: &str,
    size_param: &str,
    page_size: usize,
    mut fetch_page: impl FnMut(&str) -> Result<Vec<T>>,
    is_past: impl Fn(&T) -> bool,
) -> Result<Vec<T>> {
    let separator = if path.contains('?') { '&' } else { '?' };
    let mut all = Vec::new();
    let mut page = 1_u32;
    loop {
        let items = fetch_page(&format!("{path}{separator}{size_param}={page_size}&page={page}"))?;
        let last = items.len() < page_size || items.iter().any(&is_past);
        all.extend(items);
        if last {
            return Ok(all);
        }
        page = page.saturating_add(1);
    }
}

/// Where a page of a GraphQL connection ends.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

impl PageInfo {
    /// Returns the cursor to read the next page after, or `None` on the last page.
    pub(crate) fn next_cursor(self) -> Option<String> {
        self.end_cursor.filter(|_| self.has_next_page)
    }
}

/// Returns the answer `cache` holds for `key`, resolving and keeping it the first time `key` comes up.
pub(crate) fn cached<K: Ord + Clone, V: Copy>(
    cache: &mut BTreeMap<K, V>,
    key: &K,
    resolve: impl FnOnce(&K) -> Result<V>,
) -> Result<V> {
    if let Some(&known) = cache.get(key) {
        return Ok(known);
    }
    let resolved = resolve(key)?;
    cache.insert(key.clone(), resolved);
    Ok(resolved)
}

/// A repository, as every forge describes one.
#[derive(serde::Deserialize)]
pub(crate) struct Repository {
    /// Absent, null, or empty while the repository has no branch.
    #[serde(default)]
    default_branch: Option<String>,
}

impl Repository {
    pub(crate) fn into_default_branch(self, repo: &RepoId) -> Result<String> {
        self.default_branch
            .filter(|branch| !branch.is_empty())
            .ok_or_else(|| Error::Forge(format!("{repo} has no default branch")))
    }
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::error::Error;
    use egregore_factory_rules::ports::HeadGuarded;

    use super::{
        GraphQlEnvelope, Response, encode_path_segment, open_or_newest, parse_rfc3339_epoch_secs, read_all_pages,
        read_head_guarded, read_json_response,
    };

    fn response(status: u16, body: &str) -> Response {
        ureq::http::Response::builder()
            .status(status)
            .body(ureq::Body::builder().data(body.to_owned()))
            .expect("response")
    }

    #[test]
    fn an_open_pull_request_wins_over_newer_closed_ones_and_the_newest_wins_otherwise() {
        // Setup
        let is_open = |state: &&str| *state == "open";

        // Execute
        let open_among_closed = open_or_newest(vec!["closed", "open", "merged"], is_open);
        let all_closed = open_or_newest(vec!["merged", "closed"], is_open);
        let none = open_or_newest(Vec::<&str>::new(), is_open);

        // Assert
        assert_eq!(open_among_closed, Some("open"));
        assert_eq!(all_closed, Some("merged"));
        assert_eq!(none, None);
    }

    #[test]
    fn parses_rfc3339_timestamps_with_utc_or_an_offset() {
        // Setup
        let utc = "2026-12-07T00:00:00Z";
        let offset = "2026-12-06T18:00:00-06:00";

        // Execute
        let parsed = (parse_rfc3339_epoch_secs(utc), parse_rfc3339_epoch_secs(offset));
        let unreadable = parse_rfc3339_epoch_secs("not-a-timestamp");

        // Assert
        assert_eq!(parsed, (Some(1_796_601_600), Some(1_796_601_600)));
        assert_eq!(unreadable, None);
    }

    #[test]
    fn encodes_colon_and_spaces_for_path_segments() {
        // Setup
        let segments = ["egregore:triage", "area: parity", "acme/platform/payments", "a-b_c.d~e"];

        // Execute
        let encoded: Vec<String> = segments.iter().map(|segment| encode_path_segment(segment)).collect();

        // Assert
        assert_eq!(encoded, ["egregore%3Atriage", "area%3A%20parity", "acme%2Fplatform%2Fpayments", "a-b_c.d~e"]);
    }

    #[test]
    fn a_failed_request_names_its_status_and_the_body_the_forge_sent() {
        // Setup
        let refused = response(403, "Resource not accessible");

        // Execute
        let result = read_json_response::<serde_json::Value>("GET", "/repos/acme/app", refused);

        // Assert
        let Err(Error::Forge(message)) = result else { panic!("expected a forge error, got {result:?}") };
        assert_eq!(message, "GET /repos/acme/app failed with HTTP 403: Resource not accessible");
    }

    #[test]
    fn a_successful_request_is_read_as_json() {
        // Setup
        let ok = response(200, r#"{"number": 7}"#);

        // Execute
        let value: serde_json::Value = read_json_response("GET", "/pulls/7", ok).expect("json");

        // Assert
        assert_eq!(value["number"], 7);
    }

    #[test]
    fn a_head_guarded_write_tells_a_moved_head_from_an_applied_write_and_a_failure() {
        // Setup
        let (applied, moved, refused) = (response(204, ""), response(409, ""), response(405, "not mergeable"));

        // Execute
        let applied = read_head_guarded("PUT", "/merge", applied, Some(409)).expect("applied");
        let moved = read_head_guarded("PUT", "/merge", moved, Some(409)).expect("moved");
        let refused = read_head_guarded("PUT", "/merge", refused, Some(409));

        // Assert
        assert_eq!((applied, moved), (HeadGuarded::Applied, HeadGuarded::HeadMoved));
        assert!(refused.is_err(), "{refused:?}");
    }

    #[test]
    fn graphql_errors_win_over_data_and_a_missing_data_field_is_an_error() {
        // Setup
        let failed: GraphQlEnvelope =
            serde_json::from_str(r#"{"data": 1, "errors": [{"message": "a"}, {"message": "b"}]}"#).expect("failed");
        let empty: GraphQlEnvelope = serde_json::from_str(r#"{"errors": []}"#).expect("empty");
        let answered: GraphQlEnvelope = serde_json::from_str(r#"{"data": 1}"#).expect("answered");

        // Execute
        let failed = failed.into_data::<u8>("GraphQL", Error::Forge);
        let empty = empty.into_data::<u8>("GraphQL", Error::Forge);
        let answered = answered.into_data::<u8>("GraphQL", Error::Forge);

        // Assert
        assert!(matches!(failed, Err(Error::Forge(message)) if message == "GraphQL errors: a; b"));
        assert!(matches!(empty, Err(Error::Forge(message)) if message == "GraphQL response had no `data` field"));
        assert_eq!(answered.expect("data"), 1);
    }

    #[test]
    fn a_refused_graphql_field_is_reported_once_by_name_instead_of_as_an_unexpected_null() {
        // Setup
        let refused: GraphQlEnvelope = serde_json::from_value(serde_json::json!({
            "data": { "suites": [null, null] },
            "errors": [
                { "message": "Resource not accessible by integration", "path": ["commit", "suites", 0] },
                { "message": "Resource not accessible by integration", "path": ["commit", "suites", 1] },
            ],
        }))
        .expect("refused");

        // Execute
        let refused = refused.into_data::<std::collections::BTreeMap<String, Vec<u8>>>("GraphQL", Error::Forge);

        // Assert
        assert!(matches!(
            refused,
            Err(Error::Forge(message))
                if message == "GraphQL errors: Resource not accessible by integration (reading commit.suites)"
        ));
    }

    #[test]
    fn pages_are_read_until_one_comes_back_short() {
        // Setup
        let mut asked = Vec::new();

        // Execute
        let items = read_all_pages("/issues?state=open", "limit", 2, |paged| {
            asked.push(paged.to_owned());
            Ok(if asked.len() < 3 { vec![1, 2] } else { vec![3] })
        })
        .expect("pages");

        // Assert
        assert_eq!(items, [1, 2, 1, 2, 3]);
        assert_eq!(
            asked,
            [
                "/issues?state=open&limit=2&page=1",
                "/issues?state=open&limit=2&page=2",
                "/issues?state=open&limit=2&page=3"
            ]
        );
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::{encode_path_segment, read_all_pages};

    /// Decodes a percent-encoded segment, as the forge does.
    fn decode(encoded: &str) -> Vec<u8> {
        let mut pieces = encoded.split('%');
        let first = pieces.next().unwrap_or_default().as_bytes().to_vec();
        pieces.fold(first, |mut decoded, piece| {
            let (hex, rest) = piece.split_at(2);
            decoded.push(u8::from_str_radix(hex, 16).expect("two hex digits"));
            decoded.extend_from_slice(rest.as_bytes());
            decoded
        })
    }

    proptest! {
        #[test]
        fn an_encoded_segment_decodes_to_its_text_and_never_leaves_its_segment(segment in any::<String>()) {
            // Execute
            let encoded = encode_path_segment(&segment);

            // Assert
            prop_assert!(!encoded.contains(['/', '?', '#', '&', ' ']), "{encoded}");
            prop_assert_eq!(decode(&encoded), segment.into_bytes());
        }

        #[test]
        fn a_listing_of_any_length_is_read_to_its_end(length in 0_usize..40, page_size in 1_usize..10) {
            // Setup
            let items: Vec<usize> = (0..length).collect();
            let mut pages = items.chunks(page_size);

            // Execute
            let read = read_all_pages("/issues", "per_page", page_size, |_| Ok(pages.next().unwrap_or_default().to_vec()));

            // Assert
            prop_assert_eq!(read.expect("listing"), items);
        }
    }
}
