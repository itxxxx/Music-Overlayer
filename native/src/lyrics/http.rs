//! The small HTTP layer every source shares: one agent, per-source spacing between requests,
//! and lenient reading of the JSON they answer with.

use serde_json::Value;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use ureq::Agent;

pub const USER_AGENT: &str = concat!("Music-Overlayer-Native/", env!("CARGO_PKG_VERSION"), " (https://github.com/itxxxx/Music-Overlayer)");

static AGENT: LazyLock<Agent> = LazyLock::new(|| {
    Agent::config_builder()
        // Statuses are looked at by each source (404 is "nothing", 503 "ask again"...).
        .http_status_as_error(false)
        .user_agent(USER_AGENT)
        .build()
        .into()
});

/// At most one request this often to a site, however many lookups run at once.
pub struct Gate {
    gap: Duration,
    next: Mutex<Option<Instant>>,
}

impl Gate {
    pub const fn new(gap_ms: u64) -> Gate {
        Gate { gap: Duration::from_millis(gap_ms), next: Mutex::new(None) }
    }

    /// Waits for this request's turn.
    pub fn wait(&self) {
        let now = Instant::now();
        let at = {
            let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
            let at = next.map_or(now, |next| next.max(now));
            *next = Some(at + self.gap);
            at
        };
        if at > now {
            std::thread::sleep(at - now);
        }
    }
}

/// An answer: its status, the headers that matter, and the body when it was a success.
pub struct Answer {
    pub status: u16,
    pub retry_after_s: Option<f64>,
    pub etag: Option<String>,
    pub body: Option<Value>,
}

impl Answer {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// A GET with these query parameters and headers. Err only when the site couldn't be reached
/// or a successful answer wasn't JSON.
pub fn get(url: &str, params: &[(&str, &str)], headers: &[(&str, &str)], timeout_ms: u64) -> Result<Answer, String> {
    let mut request = AGENT.get(url).header("Accept", "application/json");
    for (key, value) in params {
        request = request.query(*key, *value);
    }
    for (key, value) in headers {
        request = request.header(*key, *value);
    }
    let mut response = request
        .config()
        .timeout_global(Some(Duration::from_millis(timeout_ms)))
        .build()
        .call()
        .map_err(|error| error.to_string())?;
    let status = response.status().as_u16();
    let header = |name: &str| response.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_string);
    let retry_after_s = header("retry-after").and_then(|value| value.trim().parse::<f64>().ok());
    let etag = header("etag");
    let body = if (200..300).contains(&status) {
        let text = response.body_mut().read_to_string().map_err(|error| error.to_string())?;
        Some(serde_json::from_str(&text).map_err(|error| format!("not JSON: {error}"))?)
    } else {
        None
    };
    Ok(Answer { status, retry_after_s, etag, body })
}

/// Fields read the way the TypeScript reads them: a missing or wrongly typed field is "none".
pub fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64).filter(|n| n.is_finite())
}

/// A JavaScript-truthy flag.
pub fn flag(value: &Value, key: &str) -> bool {
    match value.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
        _ => false,
    }
}

/// A string field that has something besides whitespace.
pub fn filled<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    text(value, key).filter(|s| !s.trim().is_empty())
}
