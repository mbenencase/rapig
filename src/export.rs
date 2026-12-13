use crate::trace::{Context, hex};
use axum::http::{Method, header};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{
        mpsc::{self, error::TrySendError},
        watch,
    },
    task::JoinHandle,
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub queue: usize,
    pub batch: usize,
    pub interval: Duration,
    pub call: Duration,
}

pub const LIMITS: Limits = Limits {
    queue: 2048,
    batch: 512,
    interval: Duration::from_secs(5),
    call: Duration::from_secs(10),
};
const MAX_ANSWER_BYTES: usize = 65536;
const SPAN_KIND_SERVER: u8 = 2;
const STATUS_CODE_ERROR: u8 = 2;
const METHODS: [Method; 9] = [
    Method::GET,
    Method::HEAD,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
    Method::OPTIONS,
    Method::TRACE,
    Method::CONNECT,
];

pub struct Span {
    context: Context,
    method: Option<Method>,
    route: Option<String>,
    status: u16,
    start: SystemTime,
    elapsed: Duration,
}

impl Span {
    pub fn new(
        context: Context,
        method: &Method,
        route: Option<&str>,
        status: u16,
        start: SystemTime,
        elapsed: Duration,
    ) -> Self {
        Self {
            context,
            method: METHODS.iter().find(|known| *known == method).cloned(),
            route: route.map(str::to_string),
            status,
            start,
            elapsed,
        }
    }

    fn to_json(&self) -> Value {
        let method = self.method.as_ref().map_or("HTTP", Method::as_str);
        let name = match &self.route {
            Some(route) => format!("{method} {route}"),
            None => method.to_string(),
        };
        let mut attributes = vec![json!({
            "key": "http.request.method",
            "value": { "stringValue": self.method.as_ref().map_or("_OTHER", Method::as_str) },
        })];
        if let Some(route) = &self.route {
            attributes.push(json!({ "key": "http.route", "value": { "stringValue": route } }));
        }
        attributes.push(json!({
            "key": "http.response.status_code",
            "value": { "intValue": self.status.to_string() },
        }));
        let start = self
            .start
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut span = json!({
            "traceId": hex(&self.context.trace_id),
            "spanId": hex(&self.context.span_id),
            "name": name,
            "kind": SPAN_KIND_SERVER,
            "startTimeUnixNano": start.to_string(),
            "endTimeUnixNano": (start + self.elapsed.as_nanos()).to_string(),
            "attributes": attributes,
        });
        if let Some(parent_id) = &self.context.parent_id {
            span["parentSpanId"] = json!(hex(parent_id));
        }
        if self.status >= 500 {
            span["status"] = json!({ "code": STATUS_CODE_ERROR });
        }
        span
    }
}

fn export_body(spans: &[Span]) -> Value {
    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [{ "key": "service.name", "value": { "stringValue": "rapig" } }],
            },
            "scopeSpans": [{
                "scope": { "name": "rapig", "version": env!("CARGO_PKG_VERSION") },
                "spans": spans.iter().map(Span::to_json).collect::<Vec<_>>(),
            }],
        }],
    })
}

#[derive(Clone)]
pub struct Exporter {
    queue: mpsc::Sender<Span>,
    dropped: Arc<AtomicU64>,
    unsent: Arc<AtomicUsize>,
    flush: Arc<watch::Sender<bool>>,
}

impl Exporter {
    pub fn start(url: String, limits: Limits) -> Result<(Self, JoinHandle<()>), String> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|e| format!("trace exporter client: {e}"))?;
        let (queue, waiting) = mpsc::channel(limits.queue);
        let dropped = Arc::new(AtomicU64::new(0));
        let unsent = Arc::new(AtomicUsize::new(0));
        let (flush, flushing) = watch::channel(false);
        let task = tokio::spawn(export_loop(
            client,
            url,
            limits,
            waiting,
            dropped.clone(),
            unsent.clone(),
            flushing,
        ));
        let exporter = Self {
            queue,
            dropped,
            unsent,
            flush: Arc::new(flush),
        };
        Ok((exporter, task))
    }

    pub fn flush(&self) {
        self.flush.send_replace(true);
    }

    pub fn finish(&self, span: Span) {
        self.unsent.fetch_add(1, Ordering::SeqCst);
        if let Err(refused) = self.queue.try_send(span) {
            self.unsent.fetch_sub(1, Ordering::SeqCst);
            if let TrySendError::Full(_) = refused {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn unsent(&self) -> usize {
        self.unsent.load(Ordering::SeqCst)
    }
}

async fn export_loop(
    client: reqwest::Client,
    url: String,
    limits: Limits,
    mut waiting: mpsc::Receiver<Span>,
    dropped: Arc<AtomicU64>,
    unsent: Arc<AtomicUsize>,
    mut flush: watch::Receiver<bool>,
) {
    let mut flushing = false;
    loop {
        let mut batch = Vec::new();
        if !flushing {
            tokio::select! {
                span = waiting.recv() => match span {
                    Some(span) => batch.push(span),
                    None => flushing = true,
                },
                _ = flush.changed() => flushing = true,
            }
            let deadline = Instant::now() + limits.interval;
            while !flushing && batch.len() < limits.batch {
                tokio::select! {
                    span = waiting.recv() => match span {
                        Some(span) => batch.push(span),
                        None => flushing = true,
                    },
                    () = tokio::time::sleep_until(deadline) => break,
                    _ = flush.changed() => flushing = true,
                }
            }
        }
        if flushing {
            while batch.len() < limits.batch {
                match waiting.try_recv() {
                    Ok(span) => batch.push(span),
                    Err(_) => break,
                }
            }
            if batch.is_empty() {
                break;
            }
        }
        report_dropped(&dropped);
        let count = batch.len();
        export(&client, &url, limits.call, batch).await;
        unsent.fetch_sub(count, Ordering::SeqCst);
    }
    report_dropped(&dropped);
}

fn report_dropped(dropped: &AtomicU64) {
    let count = dropped.swap(0, Ordering::Relaxed);
    if count > 0 {
        tracing::warn!("gateway.spans_dropped" = count, "Trace queue is full");
    }
}

async fn export(client: &reqwest::Client, url: &str, call: Duration, batch: Vec<Span>) {
    let sent = client
        .post(url)
        .timeout(call)
        .header(header::CONTENT_TYPE, "application/json")
        .body(export_body(&batch).to_string())
        .send()
        .await;
    let mut response = match sent {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            tracing::warn!(
                "gateway.spans_dropped" = batch.len(),
                "gateway.collector_status" = response.status().as_u16(),
                "Trace export failed"
            );
            return;
        }
        Err(e) => {
            tracing::warn!(
                "gateway.spans_dropped" = batch.len(),
                "error" = %e.without_url(),
                "Trace export failed"
            );
            return;
        }
    };
    let mut answer = Vec::new();
    while answer.len() < MAX_ANSWER_BYTES {
        match response.chunk().await {
            Ok(Some(chunk)) => answer.extend_from_slice(&chunk),
            _ => break,
        }
    }
    answer.truncate(MAX_ANSWER_BYTES);
    if let Some(rejected) = rejected_spans(&answer) {
        tracing::warn!(
            "gateway.spans_rejected" = rejected,
            "Trace export was partly rejected"
        );
    }
}

fn rejected_spans(answer: &[u8]) -> Option<u64> {
    let answer: Value = serde_json::from_slice(answer).ok()?;
    let rejected = &answer["partialSuccess"]["rejectedSpans"];
    rejected
        .as_u64()
        .or_else(|| rejected.as_str()?.parse().ok())
        .filter(|count| *count > 0)
}
