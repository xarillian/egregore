//! Minimal single-purpose local HTTP/1.1 stub server backed by `std::net::TcpListener` for adapter tests.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

/// HTTP request captured by [`MockHttpServer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

/// Canned HTTP response returned by [`MockHttpServer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockResponse {
    pub status: u16,
    pub content_type: String,
    pub body: String,
}

impl MockResponse {
    /// Creates a JSON response with `status` and `body`.
    #[must_use]
    pub fn json(status: u16, body: impl Into<String>) -> Self {
        Self { status, content_type: "application/json".to_owned(), body: body.into() }
    }

    /// Creates a plain-text response with `status` and `body`.
    #[must_use]
    pub fn text(status: u16, body: impl Into<String>) -> Self {
        Self { status, content_type: "text/plain; charset=utf-8".to_owned(), body: body.into() }
    }
}

/// Localhost HTTP/1.1 test server that records requests and serves scripted responses.
pub struct MockHttpServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl fmt::Debug for MockHttpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MockHttpServer").field("addr", &self.addr).finish_non_exhaustive()
    }
}

impl MockHttpServer {
    /// Starts a server serving `responses` in FIFO order (falling back to HTTP 500 when exhausted).
    ///
    /// # Errors
    ///
    /// Returns an I/O error if binding `127.0.0.1:0` fails.
    pub fn with_responses(responses: impl IntoIterator<Item = MockResponse>) -> io::Result<Self> {
        let queue = Arc::new(Mutex::new(responses.into_iter().collect::<VecDeque<_>>()));
        Self::with_handler(move |_req| {
            queue
                .lock()
                .ok()
                .and_then(|mut q| q.pop_front())
                .unwrap_or_else(|| MockResponse::text(500, "unexpected extra request"))
        })
    }

    /// Starts a server invoking `handler` for every incoming HTTP request.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if binding `127.0.0.1:0` fails.
    pub fn with_handler<F>(handler: F) -> io::Result<Self>
    where
        F: Fn(&RecordedRequest) -> MockResponse + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));

        let reqs_bg = Arc::clone(&requests);
        let stop_bg = Arc::clone(&shutdown);
        let worker = thread::spawn(move || {
            for incoming in listener.incoming() {
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = incoming else {
                    break;
                };
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                if let Ok(req) = read_request(&stream) {
                    let resp = handler(&req);
                    if let Ok(mut guard) = reqs_bg.lock() {
                        guard.push(req);
                    }
                    drop(write_response(&stream, &resp));
                }
            }
        });

        Ok(Self { addr, requests, shutdown, worker: Some(worker) })
    }

    /// Returns the base URL (`http://127.0.0.1:<port>`) without a trailing slash.
    #[must_use]
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Returns a snapshot of all requests recorded so far.
    #[must_use]
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().map_or_else(|poisoned| poisoned.into_inner().clone(), |g| g.clone())
    }
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        drop(TcpStream::connect(self.addr));
        if let Some(handle) = self.worker.take() {
            drop(handle.join());
        }
    }
}

fn read_request(stream: &TcpStream) -> io::Result<RecordedRequest> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    let n = reader.read_line(&mut request_line)?;
    if n == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "empty request"));
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();

    let mut headers = BTreeMap::new();
    let mut content_length: usize = 0;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let key = name.trim().to_ascii_lowercase();
            let val = value.trim().to_owned();
            if key == "content-length"
                && let Ok(len) = val.parse::<usize>()
            {
                content_length = len;
            }
            headers.insert(key, val);
        }
    }

    let mut body_bytes = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body_bytes)?;
    }
    let body = String::from_utf8_lossy(&body_bytes).into_owned();
    Ok(RecordedRequest { method, path, headers, body })
}

fn write_response(mut stream: &TcpStream, resp: &MockResponse) -> io::Result<()> {
    let reason = match resp.status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Status",
    };
    let head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp.status,
        resp.content_type,
        resp.body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(resp.body.as_bytes())?;
    stream.flush()
}
