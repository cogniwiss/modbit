//! A local OTLP/HTTP collector in a process of its own (PX-139).
//!
//! The test executable starts itself again as the collector, so "the
//! collector is killed" is a real `SIGKILL` of a real process and not a task
//! that stops answering. Every request is decoded strictly, as the OTLP/JSON
//! mapping of `ExportTraceServiceRequest` / `ExportMetricsServiceRequest`
//! defines it (unknown fields, a malformed id, a 64-bit integer that is not a
//! string, an enum out of range or a span that ends before it starts are all
//! refused with 400 and recorded as refused). This is the repository's own
//! reading of the OTLP specification, not the OpenTelemetry project's
//! `otelcol`: it proves what was sent is well-formed OTLP by that reading,
//! not interoperability with a particular collector release.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

const DIR_ENV: &str = "MODBIT_TEST_OTLP_COLLECTOR_DIR";
const PORT_ENV: &str = "MODBIT_TEST_OTLP_COLLECTOR_PORT";

// ------------------------------------------------------------ the OTLP types

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TraceRequest {
    resource_spans: Vec<ResourceSpans>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResourceSpans {
    resource: Resource,
    scope_spans: Vec<ScopeSpans>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Resource {
    attributes: Vec<KeyValue>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScopeSpans {
    scope: Scope,
    spans: Vec<Span>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Scope {
    name: String,
    #[serde(default)]
    #[allow(dead_code)]
    version: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Span {
    trace_id: String,
    span_id: String,
    #[serde(default)]
    parent_span_id: Option<String>,
    name: String,
    kind: u8,
    start_time_unix_nano: String,
    end_time_unix_nano: String,
    attributes: Vec<KeyValue>,
    status: Status,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Status {
    code: u8,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct KeyValue {
    key: String,
    value: AnyValue,
}
/// `AnyValue`'s oneof: exactly one of these.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
enum AnyValue {
    #[serde(rename = "stringValue")]
    Str(String),
    #[serde(rename = "intValue")]
    Int(String),
    #[serde(rename = "doubleValue")]
    Double(f64),
    #[serde(rename = "boolValue")]
    Bool(bool),
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MetricsRequest {
    resource_metrics: Vec<ResourceMetrics>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResourceMetrics {
    resource: Resource,
    scope_metrics: Vec<ScopeMetrics>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScopeMetrics {
    scope: Scope,
    metrics: Vec<Metric>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Metric {
    name: String,
    #[serde(default)]
    #[allow(dead_code)]
    unit: String,
    #[serde(default)]
    sum: Option<Sum>,
    #[serde(default)]
    gauge: Option<Gauge>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Sum {
    aggregation_temporality: u8,
    #[allow(dead_code)]
    is_monotonic: bool,
    data_points: Vec<NumberPoint>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Gauge {
    data_points: Vec<NumberPoint>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NumberPoint {
    attributes: Vec<KeyValue>,
    #[serde(default)]
    start_time_unix_nano: Option<String>,
    time_unix_nano: String,
    #[serde(default)]
    as_int: Option<String>,
    #[serde(default)]
    as_double: Option<f64>,
}

fn id_ok(s: &str, bytes: usize) -> bool {
    s.len() == bytes * 2 && s.bytes().all(|b| b.is_ascii_hexdigit()) && s.bytes().any(|b| b != b'0')
}

fn nanos(s: &str) -> Result<u64, String> {
    s.parse::<u64>().map_err(|e| format!("time `{s}`: {e}"))
}

fn check_attrs(attrs: &[KeyValue]) -> Result<(), String> {
    for a in attrs {
        if a.key.is_empty() {
            return Err("an attribute has no key".into());
        }
        match &a.value {
            AnyValue::Int(i) => {
                i.parse::<i64>()
                    .map_err(|e| format!("int64 `{i}` of {}: {e}", a.key))?;
            }
            AnyValue::Double(d) if !d.is_finite() => {
                return Err(format!("{} is not finite", a.key));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Decode a trace export, or say what is wrong with it.
pub fn check_traces(body: &[u8]) -> Result<(), String> {
    let r: TraceRequest = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    for rs in &r.resource_spans {
        check_attrs(&rs.resource.attributes)?;
        if !rs
            .resource
            .attributes
            .iter()
            .any(|a| a.key == "service.name")
        {
            return Err("the resource names no service".into());
        }
        for ss in &rs.scope_spans {
            if ss.scope.name.is_empty() {
                return Err("a scope has no name".into());
            }
            for s in &ss.spans {
                if !id_ok(&s.trace_id, 16) || !id_ok(&s.span_id, 8) {
                    return Err(format!("bad ids {}/{}", s.trace_id, s.span_id));
                }
                if s.parent_span_id.as_ref().is_some_and(|p| !id_ok(p, 8)) {
                    return Err("bad parent span id".into());
                }
                if s.name.is_empty() || s.kind > 5 || s.status.code > 2 {
                    return Err(format!("bad span `{}`", s.name));
                }
                if nanos(&s.start_time_unix_nano)? > nanos(&s.end_time_unix_nano)? {
                    return Err(format!("`{}` ends before it starts", s.name));
                }
                check_attrs(&s.attributes)?;
            }
        }
    }
    Ok(())
}

/// Decode a metrics export, or say what is wrong with it.
pub fn check_metrics(body: &[u8]) -> Result<(), String> {
    let r: MetricsRequest = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    for rm in &r.resource_metrics {
        check_attrs(&rm.resource.attributes)?;
        for sm in &rm.scope_metrics {
            if sm.scope.name.is_empty() {
                return Err("a scope has no name".into());
            }
            for m in &sm.metrics {
                let points = match (&m.sum, &m.gauge) {
                    (Some(s), None) => {
                        if s.aggregation_temporality != 2 {
                            return Err(format!("{} is not cumulative", m.name));
                        }
                        // A cumulative sum without a start cannot be told
                        // from a counter that was reset.
                        if s.data_points
                            .iter()
                            .any(|p| p.start_time_unix_nano.is_none())
                        {
                            return Err(format!("{} has no start time", m.name));
                        }
                        &s.data_points
                    }
                    (None, Some(g)) => &g.data_points,
                    _ => return Err(format!("{} is not exactly one kind", m.name)),
                };
                for p in points {
                    check_attrs(&p.attributes)?;
                    let at = nanos(&p.time_unix_nano)?;
                    if let Some(s) = &p.start_time_unix_nano
                        && nanos(s)? > at
                    {
                        return Err(format!("{} starts after its point", m.name));
                    }
                    match (&p.as_int, p.as_double) {
                        (Some(i), None) => {
                            i.parse::<i64>().map_err(|e| format!("asInt `{i}`: {e}"))?;
                        }
                        (None, Some(_)) => {}
                        _ => return Err(format!("{} has no single value", m.name)),
                    }
                }
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------- the collector process

/// The body of the collector process: returns at once unless this process
/// was started as one.
pub fn serve_if_collector() {
    let Ok(dir) = std::env::var(DIR_ENV) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let port: u16 = std::env::var(PORT_ENV)
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).expect("bind the collector");
    let port = listener.local_addr().expect("address").port();
    std::fs::write(dir.join("port.tmp"), port.to_string()).expect("port file");
    std::fs::rename(dir.join("port.tmp"), dir.join("port")).expect("port file");
    let log = std::sync::Arc::new(std::sync::Mutex::new(
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("received.jsonl"))
            .expect("the log"),
    ));
    for sock in listener.incoming().flatten() {
        let (dir, log) = (dir.clone(), std::sync::Arc::clone(&log));
        std::thread::spawn(move || {
            let _ = serve_one(sock, &dir, &log);
        });
    }
}

fn serve_one(
    mut sock: std::net::TcpStream,
    dir: &Path,
    log: &std::sync::Mutex<std::fs::File>,
) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 16 * 1024];
    let head_end = loop {
        let n = sock.read(&mut tmp)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.lines();
    let path = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or_default()
        .to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.trim().to_lowercase(), v.trim().to_owned()))
        })
        .collect();
    let get = |k: &str| {
        headers
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let len: usize = get("content-length").parse().unwrap_or(0);
    while buf.len() < head_end + len {
        let n = sock.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = &buf[head_end..(head_end + len).min(buf.len())];
    let verdict = if get("content-type") == "application/json" {
        match path.as_str() {
            "/v1/traces" => check_traces(body),
            "/v1/metrics" => check_metrics(body),
            p => Err(format!("no such path {p}")),
        }
    } else {
        Err("not OTLP/JSON".into())
    };
    let line = json!({
        "path": path,
        "headers": headers,
        "body": String::from_utf8_lossy(body),
        "refused": verdict.as_ref().err(),
    });
    {
        let mut f = log.lock().unwrap_or_else(|e| e.into_inner());
        // One write per record: a SIGKILL leaves whole lines.
        f.write_all(format!("{line}\n").as_bytes())?;
        f.flush()?;
    }
    let partial = std::fs::read_to_string(dir.join("reject-spans")).ok();
    let why = std::fs::read_to_string(dir.join("reject-message")).unwrap_or("quota".into());
    let (status, answer) = match (&verdict, partial, path.as_str()) {
        (Err(e), ..) => ("400 Bad Request", json!({"code": 3, "message": e})),
        (Ok(()), _, "/v1/metrics") if dir.join("fail-metrics").exists() => {
            ("503 Service Unavailable", json!({"code": 14}))
        }
        // OTLP's partial success: HTTP 200, and the collector says how many
        // spans it threw away.
        (Ok(()), Some(n), "/v1/traces") => (
            "200 OK",
            json!({"partialSuccess": {"rejectedSpans": n.trim(), "errorMessage": why}}),
        ),
        _ => ("200 OK", json!({})),
    };
    let answer = answer.to_string();
    // A collector that dies while it answers: the length it promised never
    // arrives.
    let sent = if path == "/v1/traces" && dir.join("cut-answer").exists() {
        &answer[..answer.len() / 2]
    } else {
        &answer[..]
    };
    sock.write_all(
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sent}",
            answer.len()
        )
        .as_bytes(),
    )?;
    sock.flush()
}

// ------------------------------------------------------------- the test's side

#[derive(Clone, Debug)]
pub struct Request {
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// A running collector process.
pub struct CollectorProcess {
    pub base: String,
    pub port: u16,
    child: std::sync::Mutex<Child>,
    dir: tempfile::TempDir,
}

impl CollectorProcess {
    /// Start one on a port of its own.
    pub fn start() -> Self {
        Self::start_on(0)
    }

    /// Start one on `port` (a collector that comes back).
    pub fn start_on(port: u16) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "otlp_collector_process",
                "--ignored",
                "--nocapture",
            ])
            .env(DIR_ENV, dir.path())
            .env(PORT_ENV, port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let port = loop {
            if let Ok(p) = std::fs::read_to_string(dir.path().join("port")) {
                break p.parse::<u16>().unwrap();
            }
            assert!(Instant::now() < deadline, "the collector never listened");
            std::thread::sleep(Duration::from_millis(20));
        };
        Self {
            base: format!("http://127.0.0.1:{port}"),
            port,
            child: std::sync::Mutex::new(child),
            dir,
        }
    }

    /// `SIGKILL` (or its Windows equal) and reap.
    pub fn kill(&self) {
        let mut c = self.child.lock().unwrap();
        let _ = c.kill();
        let _ = c.wait();
    }

    /// Answer every trace export with a partial success refusing `n` spans.
    pub fn reject_spans(&self, n: u64) {
        std::fs::write(self.dir.path().join("reject-spans"), n.to_string()).unwrap();
    }

    /// What the partial success says besides the number.
    pub fn reject_message(&self, message: &str) {
        std::fs::write(self.dir.path().join("reject-message"), message).unwrap();
    }

    /// Break off every answer to a trace export half way.
    pub fn cut_answers(&self) {
        std::fs::write(self.dir.path().join("cut-answer"), "").unwrap();
    }

    /// Answer metric exports 503, or accept them again.
    pub fn fail_metrics(&self, fail: bool) {
        let flag = self.dir.path().join("fail-metrics");
        if fail {
            std::fs::write(flag, "").unwrap();
        } else {
            std::fs::remove_file(flag).unwrap();
        }
    }

    fn lines(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("received.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// Every request, in order.
    pub fn requests(&self) -> Vec<Request> {
        self.lines()
            .iter()
            .map(|v| Request {
                path: v["path"].as_str().unwrap_or_default().into(),
                headers: serde_json::from_value(v["headers"].clone()).unwrap_or_default(),
                body: v["body"].as_str().unwrap_or_default().into(),
            })
            .collect()
    }

    /// What was refused as not being OTLP, with why.
    pub fn refused(&self) -> Vec<String> {
        self.lines()
            .iter()
            .filter_map(|v| v["refused"].as_str().map(str::to_owned))
            .collect()
    }

    /// Every span received.
    pub fn spans(&self) -> Vec<Value> {
        self.requests()
            .iter()
            .filter(|r| r.path == "/v1/traces")
            .flat_map(|r| nested(&r.body, ["resourceSpans", "scopeSpans", "spans"]))
            .collect()
    }

    /// The points of a metric in the latest metrics export.
    pub fn metric(&self, name: &str) -> Vec<Value> {
        self.requests()
            .iter()
            .rev()
            .find(|r| r.path == "/v1/metrics")
            .map(|r| nested(&r.body, ["resourceMetrics", "scopeMetrics", "metrics"]))
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m["name"] == name)
            .flat_map(|m| {
                let k = if m["sum"].is_object() { "sum" } else { "gauge" };
                m[k]["dataPoints"].as_array().cloned().unwrap_or_default()
            })
            .collect()
    }

    /// A metric's value where `attribute` (any, when empty) is `value`.
    pub fn metric_value(&self, name: &str, attribute: &str, value: &str) -> Option<i64> {
        self.metric(name)
            .iter()
            .find(|p| {
                attribute.is_empty()
                    || p["attributes"].as_array().is_some_and(|a| {
                        a.iter()
                            .any(|x| x["key"] == attribute && x["value"]["stringValue"] == value)
                    })
            })
            .and_then(|p| p["asInt"].as_str()?.parse().ok())
    }
}

impl Drop for CollectorProcess {
    fn drop(&mut self) {
        self.kill();
    }
}

fn nested(body: &str, path: [&str; 3]) -> Vec<Value> {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let arr = |v: &Value| v.as_array().cloned().unwrap_or_default();
    arr(&v[path[0]])
        .iter()
        .flat_map(|a| arr(&a[path[1]]))
        .flat_map(|b| arr(&b[path[2]]))
        .collect()
}
