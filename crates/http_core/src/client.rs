//! The HTTP client: `ureq` + rustls, bounded in time, redirects and response size, and cancellable
//! between body chunks.
//!
//! It is not a general-purpose client on purpose: the API Runner needs one blocking call per
//! request, run on a worker thread, with a hard size cap (10 MB by default) and an `AtomicBool` the
//! panel flips when the user cancels.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ureq::http::{Method, Request as HttpRequest};

/// Response cap: 10 MB.
pub const MAX_BODY_BYTES: u64 = 10 * 1024 * 1024;
/// Whole-request timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Connect timeout (independent of the whole-request one).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Redirects followed before stopping.
pub const MAX_REDIRECTS: u32 = 10;
const CHUNK: usize = 64 * 1024;

/// What actually goes on the wire, after substitution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

/// Limits of one call.
#[derive(Debug, Clone, Copy)]
pub struct ClientOptions {
    pub timeout: Duration,
    pub max_body: u64,
    pub max_redirects: u32,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            max_body: MAX_BODY_BYTES,
            max_redirects: MAX_REDIRECTS,
        }
    }
}

/// A received response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResult {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub elapsed: Duration,
}

impl HttpResult {
    pub fn content_type(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .map(|(_, value)| value.as_str())
    }

    /// Whether the body should be shown as a JSON tree.
    pub fn is_json(&self) -> bool {
        if let Some(content_type) = self.content_type()
            && content_type.to_ascii_lowercase().contains("json")
        {
            return true;
        }
        matches!(
            self.body_text().trim_start().as_bytes().first(),
            Some(&b'{') | Some(&b'[')
        )
    }

    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// Size in bytes of the received body.
    pub fn size(&self) -> u64 {
        self.body.len() as u64
    }
}

/// What can go wrong running one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    InvalidMethod(String),
    InvalidUrl(String),
    TooLarge { cap: u64 },
    Cancelled,
    Network(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::InvalidMethod(method) => write!(f, "Método HTTP no válido: «{method}»"),
            HttpError::InvalidUrl(url) => write!(f, "URL no válida: «{url}»"),
            HttpError::TooLarge { cap } => write!(
                f,
                "La respuesta supera el límite de {} MB",
                cap / (1024 * 1024)
            ),
            HttpError::Cancelled => f.write_str("Petición cancelada"),
            HttpError::Network(message) => {
                write!(f, "Sin conexión o respuesta inválida: {message}")
            }
        }
    }
}

impl std::error::Error for HttpError {}

/// Runs `request`, stopping early when `cancel` becomes `true` (also between body chunks).
pub fn execute(
    request: &PreparedRequest,
    options: &ClientOptions,
    cancel: &AtomicBool,
) -> Result<HttpResult, HttpError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(HttpError::Cancelled);
    }
    if request.url.trim().is_empty() {
        return Err(HttpError::InvalidUrl(request.url.clone()));
    }
    let method = Method::from_bytes(request.method.as_bytes())
        .map_err(|_| HttpError::InvalidMethod(request.method.clone()))?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(false)
        .http_status_as_error(false)
        .max_redirects(options.max_redirects)
        .max_redirects_will_error(false)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(options.timeout))
        .user_agent(concat!("Selachi-http/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();

    let started = Instant::now();
    let response = match &request.body {
        Some(body) => {
            let built = builder(request, method)
                .body(body.clone())
                .map_err(|e| HttpError::Network(e.to_string()))?;
            agent.run(built)
        }
        None => {
            let built = builder(request, method)
                .body(())
                .map_err(|e| HttpError::Network(e.to_string()))?;
            agent.run(built)
        }
    }
    .map_err(map_error)?;

    let mut response = response;
    let status = response.status().as_u16();
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                value.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let total = response.body().content_length();
    if total.is_some_and(|n| n > options.max_body) {
        return Err(HttpError::TooLarge {
            cap: options.max_body,
        });
    }
    let body = read_capped(response.body_mut().as_reader(), options.max_body, cancel)?;
    Ok(HttpResult {
        status,
        headers,
        body,
        elapsed: started.elapsed(),
    })
}

fn builder(request: &PreparedRequest, method: Method) -> ureq::http::request::Builder {
    let mut builder = HttpRequest::builder()
        .method(method)
        .uri(request.url.as_str());
    for (name, value) in &request.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    builder
}

fn read_capped(mut reader: impl Read, cap: u64, cancel: &AtomicBool) -> Result<Vec<u8>, HttpError> {
    let mut out: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(HttpError::Cancelled);
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| HttpError::Network(e.to_string()))?;
        if n == 0 {
            break;
        }
        if out.len() as u64 + n as u64 > cap {
            return Err(HttpError::TooLarge { cap });
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

fn map_error(error: ureq::Error) -> HttpError {
    match error {
        ureq::Error::BodyExceedsLimit(cap) => HttpError::TooLarge { cap },
        ureq::Error::BadUri(url) => HttpError::InvalidUrl(url),
        ureq::Error::Timeout(timeout) => HttpError::Network(format!("tiempo agotado ({timeout})")),
        other => HttpError::Network(other.to_string()),
    }
}
