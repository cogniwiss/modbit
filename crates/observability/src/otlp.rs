//! OpenTelemetry export over OTLP/HTTP+JSON (REQ-PX-139, docs/34).
//!
//! Spans and metrics are *derived* from the canonical log and the accounting
//! record by the Core; this module only encodes, bounds and ships them. It
//! is never a second source of truth: nothing here is read back to decide
//! anything.
//!
//! What it guarantees:
//!
//! * **Off by default.** Nothing is built, queued or sent until a Core hands
//!   it a configured endpoint.
//! * **Bounded.** A span carries at most [`MAX_ATTRS`] attributes of at most
//!   [`MAX_VALUE_BYTES`] bytes each; the queue holds at most `queue_spans`
//!   spans and drops (and counts) the oldest when it is full; a request body
//!   is cut to `max_body_bytes` worth of spans.
//! * **Allow-listed.** [`ATTRIBUTES`] names every attribute key that may leave
//!   and the kind of value it may hold. A key that is not on it is dropped;
//!   a number key holding text, or a word key holding anything but one word
//!   (an id, an enum, a name: no whitespace), leaves as [`WITHHELD`]. A
//!   prompt, a file body or a tool argument has no key to travel under.
//! * **Redacted.** Every string that leaves also passes the caller's redactor.
//! * **Never blocking.** The exporter runs on a task of its own with hard
//!   timeouts; a slow, absent or failing collector costs the run nothing and
//!   every loss is counted, not hidden.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

/// Most attributes one span or data point carries.
pub const MAX_ATTRS: usize = 32;
/// Longest attribute value, in bytes.
pub const MAX_VALUE_BYTES: usize = 256;
/// Longest span or metric name, in bytes.
pub const MAX_NAME_BYTES: usize = 64;

/// A value of an attribute.
#[derive(Clone, Debug, PartialEq)]
pub enum Attr {
    /// Text (bounded and redacted when encoded).
    Str(String),
    /// A count, a duration or an amount in minor units.
    Int(i64),
    /// A ratio.
    Double(f64),
    /// A flag.
    Bool(bool),
}

impl From<&str> for Attr {
    fn from(s: &str) -> Self {
        Attr::Str(s.to_owned())
    }
}
impl From<String> for Attr {
    fn from(s: String) -> Self {
        Attr::Str(s)
    }
}
impl From<u64> for Attr {
    fn from(v: u64) -> Self {
        Attr::Int(i64::try_from(v).unwrap_or(i64::MAX))
    }
}
impl From<u32> for Attr {
    fn from(v: u32) -> Self {
        Attr::Int(i64::from(v))
    }
}
impl From<bool> for Attr {
    fn from(v: bool) -> Self {
        Attr::Bool(v)
    }
}

/// One span.
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    /// The trace (16 bytes).
    pub trace_id: [u8; 16],
    /// This span (8 bytes).
    pub span_id: [u8; 8],
    /// Its parent, absent for a root.
    pub parent_span_id: Option<[u8; 8]>,
    /// Name, e.g. `modbit.run`.
    pub name: String,
    /// Start, nanoseconds since the Unix epoch.
    pub start_ns: u64,
    /// End, nanoseconds since the Unix epoch.
    pub end_ns: u64,
    /// Attributes, in order.
    pub attrs: Vec<(String, Attr)>,
    /// Whether the work succeeded (`false` is an error status).
    pub ok: bool,
}

/// How a metric's points add up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetricKind {
    /// A monotonic cumulative sum (tokens, runs).
    Sum,
    /// A cumulative sum that can go down (a cost whose reservation is later
    /// settled for less).
    UpDownSum,
    /// A value at a moment (latency, queue depth).
    Gauge,
}

/// One data point of a metric.
#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    /// Attributes (e.g. the token type).
    pub attrs: Vec<(String, Attr)>,
    /// The value.
    pub value: f64,
    /// Whether the value is integral (encoded as `asInt`).
    pub integral: bool,
}

/// One metric.
#[derive(Clone, Debug, PartialEq)]
pub struct Metric {
    /// Name, e.g. `modbit.tokens`.
    pub name: String,
    /// Unit, e.g. `{token}`.
    pub unit: String,
    /// Sum or gauge.
    pub kind: MetricKind,
    /// Its points.
    pub points: Vec<Point>,
}

/// Cut `s` to `max` bytes on a character boundary.
#[must_use]
pub fn bounded(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// What kind of value an allow-listed attribute holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// One word: an id, an enum value, a registered name.
    Word,
    /// A count, a duration, an amount.
    Number,
    /// True or false.
    Flag,
}

/// What a value that does not have its key's shape is replaced with.
pub const WITHHELD: &str = "[withheld]";

/// Every attribute that may leave, and the shape of its value. Adding a key
/// here is the act that lets a value out of the Core: ids, enums, counts,
/// durations and costs only.
pub const ATTRIBUTES: &[(&str, Shape)] = &[
    ("gen_ai.request.model", Shape::Word),
    ("gen_ai.usage.input_tokens", Shape::Number),
    ("gen_ai.usage.output_tokens", Shape::Number),
    ("modbit.authorization.epoch", Shape::Number),
    ("modbit.compaction.duration_ms", Shape::Number),
    ("modbit.compaction.epoch", Shape::Number),
    ("modbit.compaction.fallback_reason", Shape::Word),
    ("modbit.compaction.id", Shape::Word),
    ("modbit.compaction.mode", Shape::Word),
    ("modbit.compaction.outcome", Shape::Word),
    ("modbit.compaction.projection_tokens", Shape::Number),
    ("modbit.compaction.rejection", Shape::Word),
    ("modbit.compaction.source_entries", Shape::Number),
    ("modbit.compaction.summarizer_calls", Shape::Number),
    ("modbit.compaction.summarizer_cost_minor", Shape::Number),
    ("modbit.compaction.summarizer_unmetered", Shape::Flag),
    ("modbit.compaction.summary_source", Shape::Word),
    ("modbit.compaction.tokens_after", Shape::Number),
    ("modbit.compaction.tokens_before", Shape::Number),
    ("modbit.core.boot_generation", Shape::Number),
    ("modbit.cost.children_minor", Shape::Number),
    ("modbit.cost.complete", Shape::Flag),
    ("modbit.cost.currency", Shape::Word),
    ("modbit.cost.held_minor", Shape::Number),
    ("modbit.cost.minor", Shape::Number),
    ("modbit.cost.subtree_minor", Shape::Number),
    ("modbit.cost.unpriced_calls", Shape::Number),
    ("modbit.endpoint", Shape::Word),
    ("modbit.model.latency_ms", Shape::Number),
    ("modbit.model.outcome", Shape::Word),
    ("modbit.model.request_ordinal", Shape::Number),
    ("modbit.review", Shape::Flag),
    ("modbit.run.id", Shape::Word),
    ("modbit.run.state", Shape::Word),
    ("modbit.subagent", Shape::Flag),
    ("modbit.subagent.mode", Shape::Word),
    ("modbit.subagent.status", Shape::Word),
    ("modbit.subagent.task", Shape::Word),
    ("modbit.task.id", Shape::Word),
    ("modbit.task.state", Shape::Word),
    ("modbit.token.type", Shape::Word),
    ("modbit.tokens.cache_write", Shape::Number),
    ("modbit.tokens.cached", Shape::Number),
    ("modbit.tool.effect_class", Shape::Word),
    ("modbit.tool.failure_code", Shape::Word),
    ("modbit.tool.name", Shape::Word),
    ("modbit.tool.outcome", Shape::Word),
    ("modbit.turn.ordinal", Shape::Number),
    ("modbit.turn.outcome", Shape::Word),
    ("modbit.turns", Shape::Number),
    ("modbit.usage.reported", Shape::Flag),
    ("modbit.verification.checks", Shape::Number),
    ("modbit.verification.stage", Shape::Word),
    ("modbit.verification.status", Shape::Word),
    ("modbit.verified", Shape::Flag),
];

/// The shape of `key`'s value, when `key` may leave at all.
#[must_use]
pub fn shape_of(key: &str) -> Option<Shape> {
    ATTRIBUTES.iter().find(|(k, _)| *k == key).map(|(_, s)| *s)
}

/// Whether `key` is an attribute key this exporter will send.
#[must_use]
pub fn key_allowed(key: &str) -> bool {
    shape_of(key).is_some()
}

/// One word of printable ASCII (the redactor's own mark included).
fn is_word(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_graphic())
}

fn attr_json(key: &str, v: &Attr, redact: &dyn Fn(&str) -> String) -> Option<Value> {
    let value = match (shape_of(key)?, v) {
        (Shape::Word, Attr::Str(s)) => {
            let clean = redact(s);
            let clean = if is_word(&clean) { &clean } else { WITHHELD };
            json!({"stringValue": bounded(clean, MAX_VALUE_BYTES)})
        }
        (Shape::Number, Attr::Int(i)) => json!({"intValue": i.to_string()}),
        (Shape::Number, Attr::Double(d)) if d.is_finite() => json!({"doubleValue": d}),
        (Shape::Flag, Attr::Bool(b)) => json!({"boolValue": b}),
        _ => json!({"stringValue": WITHHELD}),
    };
    Some(json!({"key": key, "value": value}))
}

fn attrs_json(attrs: &[(String, Attr)], redact: &dyn Fn(&str) -> String) -> Vec<Value> {
    attrs
        .iter()
        .filter_map(|(k, v)| attr_json(k, v, redact))
        .take(MAX_ATTRS)
        .collect()
}

fn resource_json(
    service_name: &str,
    extra: &[(String, Attr)],
    redact: &dyn Fn(&str) -> String,
) -> Value {
    let mut attrs = vec![
        json!({"key": "service.name", "value": {"stringValue": service_name}}),
        json!({"key": "telemetry.sdk.name", "value": {"stringValue": "modbit"}}),
    ];
    attrs.extend(attrs_json(extra, redact));
    json!({"attributes": attrs})
}

fn span_json(s: &Span, redact: &dyn Fn(&str) -> String) -> Value {
    let mut v = json!({
        "traceId": hex::encode(s.trace_id),
        "spanId": hex::encode(s.span_id),
        "name": bounded(&redact(&s.name), MAX_NAME_BYTES),
        "kind": 1,
        "startTimeUnixNano": s.start_ns.to_string(),
        "endTimeUnixNano": s.end_ns.max(s.start_ns).to_string(),
        "attributes": attrs_json(&s.attrs, redact),
        "status": {"code": if s.ok { 1 } else { 2 }},
    });
    if let Some(p) = s.parent_span_id {
        v["parentSpanId"] = json!(hex::encode(p));
    }
    v
}

/// The OTLP/HTTP JSON body of a trace export.
#[must_use]
pub fn encode_traces(
    service_name: &str,
    resource: &[(String, Attr)],
    spans: &[Span],
    redact: &dyn Fn(&str) -> String,
) -> Vec<u8> {
    let body = json!({
        "resourceSpans": [{
            "resource": resource_json(service_name, resource, redact),
            "scopeSpans": [{
                "scope": {"name": "modbit", "version": "1"},
                "spans": spans.iter().map(|s| span_json(s, redact)).collect::<Vec<_>>(),
            }],
        }],
    });
    serde_json::to_vec(&body).unwrap_or_default()
}

/// The OTLP/HTTP JSON body of a metrics export; sums accumulate from
/// `start_ns`.
#[must_use]
pub fn encode_metrics(
    service_name: &str,
    resource: &[(String, Attr)],
    metrics: &[Metric],
    start_ns: u64,
    now_ns: u64,
    redact: &dyn Fn(&str) -> String,
) -> Vec<u8> {
    let metric_json = |m: &Metric| {
        let points: Vec<Value> = m
            .points
            .iter()
            .map(|p| {
                let mut v = json!({
                    "attributes": attrs_json(&p.attrs, redact),
                    "timeUnixNano": now_ns.to_string(),
                });
                if m.kind != MetricKind::Gauge {
                    // Since when the sum accumulates: what tells a receiver
                    // that a restarted Core's counters began again.
                    v["startTimeUnixNano"] = json!(start_ns.min(now_ns).to_string());
                }
                if p.integral {
                    // OTLP JSON carries 64-bit integers as strings.
                    v["asInt"] = json!((p.value as i64).to_string());
                } else {
                    v["asDouble"] = json!(p.value);
                }
                v
            })
            .collect();
        let mut out = json!({
            "name": bounded(&m.name, MAX_NAME_BYTES),
            "unit": m.unit,
        });
        match m.kind {
            MetricKind::Sum | MetricKind::UpDownSum => {
                out["sum"] = json!({
                    // CUMULATIVE
                    "aggregationTemporality": 2,
                    "isMonotonic": m.kind == MetricKind::Sum,
                    "dataPoints": points,
                });
            }
            MetricKind::Gauge => out["gauge"] = json!({"dataPoints": points}),
        }
        out
    };
    let body = json!({
        "resourceMetrics": [{
            "resource": resource_json(service_name, resource, redact),
            "scopeMetrics": [{
                "scope": {"name": "modbit", "version": "1"},
                "metrics": metrics.iter().map(metric_json).collect::<Vec<_>>(),
            }],
        }],
    });
    serde_json::to_vec(&body).unwrap_or_default()
}

// ----------------------------------------------------------------- the queue

/// What the exporter did, for the health endpoint and the tests. Every loss
/// is a number here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportStats {
    /// Spans handed to the queue.
    pub spans_queued: u64,
    /// Spans the collector accepted.
    pub spans_sent: u64,
    /// Spans dropped because the queue was full, or a run had more of them
    /// than it may contribute.
    pub spans_dropped_overflow: u64,
    /// Spans dropped after their attempts failed, or that the collector
    /// itself refused in a partial success.
    pub spans_lost: u64,
    /// Requests the collector accepted.
    pub requests_ok: u64,
    /// Requests that failed (timeout, refused, non-2xx).
    pub requests_failed: u64,
    /// Metric exports the collector accepted.
    pub metric_exports_ok: u64,
    /// Metric exports that failed.
    pub metric_exports_failed: u64,
    /// The last failure, redacted and bounded; empty when none.
    pub last_error: String,
    /// When the collector last accepted a request (ms since epoch, 0 = never).
    pub last_success_ms: i64,
    /// When the last attempt was made (ms since epoch, 0 = never).
    pub last_attempt_ms: i64,
    /// Spans not settled yet: waiting, being retried or in a request now.
    /// `spans_queued = spans_sent + spans_lost + spans_dropped_overflow +
    /// queue_depth`, always.
    pub queue_depth: u64,
}

struct Pending {
    spans: Vec<Span>,
    attempts: u32,
}

#[derive(Default)]
struct Queued {
    spans: VecDeque<Span>,
    retry: Vec<Pending>,
    metrics: Vec<Metric>,
    stats: ExportStats,
    /// Why the last metrics export failed; empty once one succeeds. Kept
    /// apart from the spans' own error, so neither hides the other.
    metric_error: String,
    /// Why the exporter's place in the log is not kept; empty once it is.
    place_error: String,
}

/// The bounded queue between the Core's span builder and the sender. One
/// lock holds the spans and their counters, so a reader never sees a span
/// that is nowhere.
pub struct ExportQueue {
    cap: usize,
    inner: Mutex<Queued>,
}

impl ExportQueue {
    /// A queue holding at most `cap` spans.
    #[must_use]
    pub fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            cap: cap.max(1),
            inner: Mutex::new(Queued::default()),
        })
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Queued> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queue spans; when the queue is full the oldest are dropped and counted.
    pub fn push(&self, spans: Vec<Span>) {
        let mut q = self.inner();
        for s in spans {
            q.stats.spans_queued += 1;
            q.stats.queue_depth += 1;
            if q.spans.len() >= self.cap {
                q.spans.pop_front();
                q.stats.spans_dropped_overflow += 1;
                q.stats.queue_depth -= 1;
            }
            q.spans.push_back(s);
        }
    }

    /// Count `n` spans a run had beyond what it may contribute: they were
    /// never queued, and they are a loss like any other.
    pub fn note_cut(&self, n: u64) {
        let mut q = self.inner();
        q.stats.spans_queued += n;
        q.stats.spans_dropped_overflow += n;
    }

    /// Replace the metrics the next metrics export carries.
    pub fn set_metrics(&self, metrics: Vec<Metric>) {
        self.inner().metrics = metrics;
    }

    /// Report a fault the sender does not see itself (the exporter's place
    /// in the log could not be read), until spans are next delivered.
    pub fn note_error(&self, error: &str) {
        self.inner().stats.last_error = error.to_owned();
    }

    /// Why the exporter's place in the log could not be kept, or nothing once
    /// it is: no delivery says anything about that.
    pub fn set_place_error(&self, error: &str) {
        error.clone_into(&mut self.inner().place_error);
    }

    /// A copy of the counters.
    #[must_use]
    pub fn stats(&self) -> ExportStats {
        let q = self.inner();
        let mut st = q.stats.clone();
        for other in [&q.place_error, &q.metric_error] {
            if st.last_error.is_empty() {
                st.last_error.clone_from(other);
            }
        }
        st
    }

    fn take_batch(&self, max: usize) -> Option<Pending> {
        let mut q = self.inner();
        // Spans that failed before go first.
        if let Some(p) = q.retry.pop() {
            return Some(p);
        }
        if q.spans.is_empty() {
            return None;
        }
        let n = q.spans.len().min(max.max(1));
        Some(Pending {
            spans: q.spans.drain(..n).collect(),
            attempts: 0,
        })
    }

    fn put_back(&self, batch: Pending) {
        self.inner().retry.push(batch);
    }

    /// The collector took `n` spans and refused `rejected` of them; `None`
    /// when its answer could not be read. It accepted the request either way,
    /// so the batch is not sent again.
    fn delivered(&self, n: u64, answered: Option<u64>) {
        let rejected = answered.unwrap_or(0).min(n);
        let mut q = self.inner();
        q.stats.requests_ok += 1;
        q.stats.spans_sent += n - rejected;
        q.stats.spans_lost += rejected;
        q.stats.queue_depth = q.stats.queue_depth.saturating_sub(n);
        q.stats.last_success_ms = now_ms();
        q.stats.last_error = if answered.is_none() {
            "the collector's answer could not be read; whether it refused spans is unknown".into()
        } else if rejected > 0 {
            format!("the collector refused {rejected} span(s) of a request it accepted")
        } else {
            String::new()
        };
    }

    /// A request failed: its batch is retried, or lost after `max_attempts`.
    fn failed(&self, mut batch: Pending, error: String, max_attempts: u32) {
        batch.attempts += 1;
        let mut q = self.inner();
        q.stats.requests_failed += 1;
        q.stats.last_error = error;
        if batch.attempts >= max_attempts {
            let n = batch.spans.len() as u64;
            q.stats.spans_lost += n;
            q.stats.queue_depth = q.stats.queue_depth.saturating_sub(n);
        } else {
            q.retry.push(batch);
        }
    }
}

/// How the exporter reaches the collector.
#[derive(Clone, Debug)]
pub struct OtlpConfig {
    /// The collector's base URL (`http://host:4318`); `/v1/traces` and
    /// `/v1/metrics` are appended.
    pub endpoint: String,
    /// `service.name`.
    pub service_name: String,
    /// How often the sender wakes.
    pub interval: Duration,
    /// Most spans in one request.
    pub batch_spans: usize,
    /// Most bytes of one request body.
    pub max_body_bytes: usize,
    /// The proxy every request goes through (`http` or `https`); none when
    /// `None`. Proxies the environment names are never used.
    pub proxy: Option<String>,
    /// The whole of one request, connect included.
    pub request_timeout: Duration,
    /// Attempts a batch gets before it is counted lost.
    pub max_attempts: u32,
    /// Extra resource attributes (ids of the Core, never secrets).
    pub resource: Vec<(String, Attr)>,
}

impl OtlpConfig {
    /// Defaults for a collector at `endpoint`.
    #[must_use]
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            service_name: "modbit-core".into(),
            interval: Duration::from_secs(5),
            batch_spans: 256,
            max_body_bytes: 1 << 20,
            proxy: None,
            request_timeout: Duration::from_secs(2),
            max_attempts: 3,
            resource: vec![],
        }
    }
}

/// Extra request headers, computed at each send so a rotated or revoked
/// credential applies to the next request. Values are never logged. An error
/// (a configured header has no value to send) fails the request: nothing goes
/// out without the credential the policy asked for.
pub type Headers = Arc<dyn Fn() -> Result<Vec<(String, String)>, String> + Send + Sync>;

/// Redacts a string before it leaves.
pub type Redact = Arc<dyn Fn(&str) -> String + Send + Sync>;

fn now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis()),
    )
    .unwrap_or(0)
}

fn now_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// Most bytes of a collector's answer that are read.
const MAX_ANSWER_BYTES: usize = 1 << 20;

/// How many spans an accepted request's answer says were refused (OTLP
/// `partialSuccess.rejectedSpans`, an int64: a string, or a number from a
/// lenient collector). No body, or one without a partial success, refuses
/// none; `None` is an answer that does not say.
fn rejected_spans(answer: &[u8]) -> Option<u64> {
    if answer.is_empty() {
        return Some(0);
    }
    let v: Value = serde_json::from_slice(answer).ok()?;
    match &v.as_object()?.get("partialSuccess") {
        None | Some(Value::Null) => Some(0),
        Some(p) => match &p["rejectedSpans"] {
            Value::Null => Some(0),
            n => n.as_u64().or_else(|| n.as_str()?.parse().ok()),
        },
    }
}

/// The client that carries telemetry: straight to the endpoint, or through
/// `cfg.proxy`. Never through a proxy of the environment, which no policy
/// named.
///
/// # Errors
/// The proxy is not one this can use. The proxy is not repeated: its address
/// may hold a credential.
pub fn client(cfg: &OtlpConfig) -> Result<reqwest::Client, &'static str> {
    const UNUSABLE: &str = "is not an http(s) proxy the exporter can use";
    let mut b = reqwest::Client::builder()
        .timeout(cfg.request_timeout)
        .connect_timeout(cfg.request_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    if let Some(proxy) = &cfg.proxy {
        let url = reqwest::Url::parse(proxy).map_err(|_| UNUSABLE)?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return Err(UNUSABLE);
        }
        b = b.proxy(reqwest::Proxy::all(url).map_err(|_| UNUSABLE)?);
    }
    b.build().map_err(|_| "could not be set up")
}

/// POST `body` to `url`; returns the answer of a request the collector
/// accepted, `None` when it broke off or is over [`MAX_ANSWER_BYTES`]. The
/// error is already redacted and bounded.
async fn post(
    client: &reqwest::Client,
    url: &str,
    body: Vec<u8>,
    headers: &Result<Vec<(String, String)>, String>,
    redact: &(dyn Fn(&str) -> String + Send + Sync),
) -> Result<Option<Vec<u8>>, String> {
    let mut req = client
        .post(url)
        .header("content-type", "application/json")
        .body(body);
    for (k, v) in headers.as_ref().map_err(Clone::clone)? {
        req = req.header(k.as_str(), v.as_str());
    }
    let mut r = match req.send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => return Err(format!("collector answered HTTP {}", r.status().as_u16())),
        Err(e) => return Err(bounded(&redact(&e.without_url().to_string()), 200)),
    };
    let mut answer = Vec::new();
    loop {
        match r.chunk().await {
            Ok(None) => return Ok(Some(answer)),
            Ok(Some(chunk)) if answer.len() + chunk.len() <= MAX_ANSWER_BYTES => {
                answer.extend_from_slice(&chunk);
            }
            Ok(Some(_)) | Err(_) => return Ok(None),
        }
    }
}

/// Run the sender until the process ends: each tick it ships one batch of
/// spans (retrying a failed batch up to `max_attempts` times, then counting
/// it lost) and the latest metrics. Every await is bounded by the request
/// timeout, and nothing here is ever awaited by the Core's run loop.
/// `client` is the one [`client()`] made for `cfg`.
pub async fn run_sender(
    queue: Arc<ExportQueue>,
    client: reqwest::Client,
    cfg: OtlpConfig,
    headers: Headers,
    redact: Redact,
) {
    let started_ns = now_ns();
    let base = cfg.endpoint.trim_end_matches('/').to_owned();
    let mut backoff = 0u32;
    loop {
        // A failing collector is asked less often, up to 30 s apart.
        let wait = cfg
            .interval
            .saturating_mul(1u32 << backoff.min(5))
            .min(Duration::from_secs(30).max(cfg.interval));
        tokio::time::sleep(wait).await;
        let hdrs = headers();
        let mut failed = false;
        if let Some(mut batch) = queue.take_batch(cfg.batch_spans) {
            // Cut the batch to the body cap; the rest waits for the next tick.
            let mut body = encode_traces(&cfg.service_name, &cfg.resource, &batch.spans, &*redact);
            while body.len() > cfg.max_body_bytes && batch.spans.len() > 1 {
                let rest = batch.spans.split_off(batch.spans.len() / 2);
                queue.put_back(Pending {
                    spans: rest,
                    attempts: batch.attempts,
                });
                body = encode_traces(&cfg.service_name, &cfg.resource, &batch.spans, &*redact);
            }
            queue.inner().stats.last_attempt_ms = now_ms();
            match post(&client, &format!("{base}/v1/traces"), body, &hdrs, &*redact).await {
                Ok(answer) => {
                    queue.delivered(
                        batch.spans.len() as u64,
                        answer.as_deref().and_then(rejected_spans),
                    );
                }
                Err(e) => {
                    failed = true;
                    queue.failed(batch, e, cfg.max_attempts);
                }
            }
        }
        let metrics = queue.inner().metrics.clone();
        if !metrics.is_empty() && !failed {
            let body = encode_metrics(
                &cfg.service_name,
                &cfg.resource,
                &metrics,
                started_ns,
                now_ns(),
                &*redact,
            );
            queue.inner().stats.last_attempt_ms = now_ms();
            match post(
                &client,
                &format!("{base}/v1/metrics"),
                body,
                &hdrs,
                &*redact,
            )
            .await
            {
                Ok(_) => {
                    let mut q = queue.inner();
                    q.stats.metric_exports_ok += 1;
                    q.metric_error.clear();
                    q.stats.last_success_ms = now_ms();
                }
                Err(e) => {
                    failed = true;
                    let mut q = queue.inner();
                    q.stats.metric_exports_failed += 1;
                    q.metric_error = e;
                }
            }
        }
        backoff = if failed { backoff + 1 } else { 0 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(name: &str, attrs: Vec<(String, Attr)>) -> Span {
        Span {
            trace_id: [1; 16],
            span_id: [2; 8],
            parent_span_id: Some([3; 8]),
            name: name.into(),
            start_ns: 10,
            end_ns: 20,
            attrs,
            ok: true,
        }
    }

    #[test]
    fn a_span_encodes_as_otlp_json_with_hex_ids_and_string_integers() {
        let s = span(
            "modbit.run",
            vec![
                ("modbit.cost.minor".into(), Attr::Int(42)),
                ("modbit.run.state".into(), Attr::Str("done".into())),
            ],
        );
        let body = encode_traces("modbit-core", &[], &[s], &|x: &str| x.to_owned());
        let v: Value = serde_json::from_slice(&body).unwrap();
        let sp = &v["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
        assert_eq!(sp["traceId"], "01".repeat(16));
        assert_eq!(sp["spanId"], "02".repeat(8));
        assert_eq!(sp["parentSpanId"], "03".repeat(8));
        assert_eq!(sp["startTimeUnixNano"], "10");
        assert_eq!(sp["attributes"][0]["value"]["intValue"], "42");
        assert_eq!(sp["attributes"][1]["value"]["stringValue"], "done");
        assert_eq!(sp["status"]["code"], 1);
    }

    #[test]
    fn attributes_are_allow_listed_bounded_and_redacted() {
        let secret = "sk-planted-secret-0123456789";
        let long = "x".repeat(10_000);
        let mut attrs: Vec<(String, Attr)> = vec![
            (
                "modbit.tool.name".into(),
                Attr::Str(format!("key:{secret}:here")),
            ),
            ("modbit.run.id".into(), Attr::Str(long)),
            // Text under a key for one word, and under a key for a number.
            (
                "modbit.run.state".into(),
                Attr::Str("the whole prompt".into()),
            ),
            (
                "modbit.cost.minor".into(),
                Attr::Str("the-whole-prompt".into()),
            ),
            // Not on the allow-list: dropped, whatever it holds.
            ("prompt".into(), Attr::Str("the whole prompt".into())),
            ("modbit.prompt".into(), Attr::Str("the-whole-prompt".into())),
            ("gen_ai.prompt".into(), Attr::Str("the-whole-prompt".into())),
            ("Modbit.Upper".into(), Attr::Str("x".into())),
            ("other.thing".into(), Attr::Str("x".into())),
        ];
        for i in 0..100 {
            attrs.push(("modbit.turns".into(), Attr::Int(i)));
        }
        let redact = |s: &str| s.replace(secret, "[REDACTED]");
        let body = encode_traces("svc", &[], &[span("n", attrs)], &redact);
        let text = String::from_utf8(body.clone()).unwrap();
        assert!(!text.contains(secret));
        assert!(!text.contains("the whole prompt"));
        assert!(!text.contains("the-whole-prompt"));
        let v: Value = serde_json::from_slice(&body).unwrap();
        let out = v["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["attributes"]
            .as_array()
            .unwrap();
        assert!(out.len() <= MAX_ATTRS);
        assert!(
            out[0]["value"]["stringValue"]
                .as_str()
                .unwrap()
                .contains("[REDACTED]")
        );
        assert!(
            out[1]["value"]["stringValue"].as_str().unwrap().len() <= MAX_VALUE_BYTES,
            "values are bounded"
        );
        assert!(out.iter().all(|a| a["key"] != "prompt"));
        assert_eq!(out[2]["value"]["stringValue"], WITHHELD);
        assert_eq!(out[3]["value"]["stringValue"], WITHHELD);
        assert_eq!(out[4]["key"], "modbit.turns");
    }

    #[test]
    fn metrics_encode_sums_and_gauges() {
        let m = vec![
            Metric {
                name: "modbit.tokens".into(),
                unit: "{token}".into(),
                kind: MetricKind::Sum,
                points: vec![Point {
                    attrs: vec![("modbit.token.type".into(), Attr::from("input"))],
                    value: 1200.0,
                    integral: true,
                }],
            },
            Metric {
                name: "modbit.queue.depth".into(),
                unit: "{span}".into(),
                kind: MetricKind::Gauge,
                points: vec![Point {
                    attrs: vec![],
                    value: 0.5,
                    integral: false,
                }],
            },
        ];
        let body = encode_metrics("svc", &[], &m, 5, 7, &|s: &str| s.to_owned());
        let v: Value = serde_json::from_slice(&body).unwrap();
        let ms = &v["resourceMetrics"][0]["scopeMetrics"][0]["metrics"];
        assert_eq!(ms[0]["sum"]["isMonotonic"], true);
        assert_eq!(ms[0]["sum"]["dataPoints"][0]["asInt"], "1200");
        assert_eq!(ms[0]["sum"]["dataPoints"][0]["startTimeUnixNano"], "5");
        assert_eq!(ms[1]["gauge"]["dataPoints"][0]["asDouble"], 0.5);
    }

    #[test]
    fn a_full_queue_drops_the_oldest_and_counts_them() {
        let q = ExportQueue::new(3);
        q.push((0..5).map(|i| span(&format!("s{i}"), vec![])).collect());
        let st = q.stats();
        assert_eq!(st.spans_queued, 5);
        assert_eq!(st.spans_dropped_overflow, 2);
        assert_eq!(st.queue_depth, 3);
        let b = q.take_batch(10).unwrap();
        assert_eq!(b.spans[0].name, "s2", "the oldest two were dropped");
    }

    #[test]
    fn key_shapes() {
        assert!(key_allowed("modbit.cost.minor"));
        assert!(key_allowed("gen_ai.usage.input_tokens"));
        assert!(!key_allowed("prompt"));
        assert!(!key_allowed("modbit.prompt"));
        assert!(!key_allowed("gen_ai.prompt"));
        assert!(!key_allowed("modbit.Bad"));
        assert!(!key_allowed("modbit. space"));
        assert!(!key_allowed(""));
    }

    #[test]
    fn every_span_is_sent_lost_dropped_or_still_held() {
        let whole = |q: &ExportQueue| {
            let s = q.stats();
            assert_eq!(
                s.spans_queued,
                s.spans_sent + s.spans_lost + s.spans_dropped_overflow + s.queue_depth,
                "{s:?}"
            );
            s
        };
        let q = ExportQueue::new(10);
        q.push((0..12).map(|i| span(&format!("s{i}"), vec![])).collect());
        q.note_cut(3);
        assert_eq!(whole(&q).spans_dropped_overflow, 5);
        let b = q.take_batch(4).unwrap();
        // In a request now: still counted as held.
        assert_eq!(whole(&q).queue_depth, 10);
        q.delivered(b.spans.len() as u64, Some(1));
        let s = whole(&q);
        assert_eq!((s.spans_sent, s.spans_lost, s.queue_depth), (3, 1, 6));
        for _ in 0..2 {
            let b = q.take_batch(100).unwrap();
            q.failed(b, "refused".into(), 2);
        }
        let s = whole(&q);
        assert_eq!((s.spans_lost, s.queue_depth), (7, 0));
        assert!(q.take_batch(1).is_none());
    }

    #[test]
    fn a_partial_success_is_read_as_a_string_or_a_number() {
        assert_eq!(
            rejected_spans(br#"{"partialSuccess":{"rejectedSpans":"3"}}"#),
            Some(3)
        );
        assert_eq!(
            rejected_spans(br#"{"partialSuccess":{"rejectedSpans":4}}"#),
            Some(4)
        );
        for none in ["", "{}", r#"{"partialSuccess":{}}"#] {
            assert_eq!(rejected_spans(none.as_bytes()), Some(0), "{none}");
        }
    }

    #[test]
    fn an_answer_that_does_not_say_is_unknown_and_never_none_refused() {
        for unclear in [
            "not json",
            r#"{"partialSuccess":{"rejectedSpans":"3","errorMes"#,
            r#"{"partialSuccess":{"rejectedSpans":"some"}}"#,
            "[]",
        ] {
            assert_eq!(rejected_spans(unclear.as_bytes()), None, "{unclear}");
        }
        let q = ExportQueue::new(10);
        q.push(vec![span("s", vec![])]);
        let b = q.take_batch(1).unwrap();
        q.delivered(b.spans.len() as u64, None);
        let st = q.stats();
        // Settled: sending it again would only end in losses that are none.
        assert_eq!((st.spans_sent, st.queue_depth), (1, 0));
        assert!(st.last_error.contains("unknown"), "{st:?}");
    }

    #[test]
    fn a_metrics_failure_neither_hides_nor_outlives_a_span_failure() {
        let q = ExportQueue::new(10);
        q.inner().metric_error = "metrics: 503".into();
        assert_eq!(q.stats().last_error, "metrics: 503");
        q.push(vec![span("s", vec![])]);
        let b = q.take_batch(1).unwrap();
        q.delivered(b.spans.len() as u64, Some(1));
        assert!(q.stats().last_error.contains("refused 1 span"));
        q.inner().metric_error.clear();
        assert!(q.stats().last_error.contains("refused 1 span"));
    }

    #[test]
    fn a_place_that_cannot_be_kept_is_a_fault_until_it_is_whatever_is_delivered() {
        let q = ExportQueue::new(10);
        q.set_place_error("the place: no space");
        q.push(vec![span("s", vec![])]);
        let b = q.take_batch(1).unwrap();
        q.delivered(b.spans.len() as u64, Some(0));
        assert_eq!(q.stats().last_error, "the place: no space");
        q.inner().metric_error = "metrics: 503".into();
        q.set_place_error("");
        assert_eq!(q.stats().last_error, "metrics: 503");
        q.inner().metric_error.clear();
        assert_eq!(q.stats().last_error, "");
    }

    #[test]
    fn a_proxy_that_cannot_be_used_is_refused_and_not_repeated() {
        let with = |p: &str| {
            let mut cfg = OtlpConfig::new("http://127.0.0.1:4318");
            cfg.proxy = Some(p.into());
            client(&cfg)
        };
        assert!(with("http://proxy.corp.example:3128").is_ok());
        assert!(with("https://user:pw@proxy.corp.example").is_ok());
        for bad in [
            "socks5://user:pw@127.0.0.1:1",
            "proxy.corp.example:3128",
            "",
            "http://",
        ] {
            let why = with(bad).unwrap_err();
            assert!(why.contains("proxy") && !why.contains("pw"), "{why}");
        }
    }
}
