use axum::{
    Router,
    extract::State,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use prometheus::{
    HistogramOpts, HistogramVec, IntCounterVec, IntGauge, IntGaugeVec, Opts, Registry, TextEncoder,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

pub const UNMATCHED: &str = "unmatched";
const DURATION_BOUNDS: [f64; 13] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0,
];

#[derive(Clone)]
pub struct Metrics {
    registry: Registry,
    requests: IntCounterVec,
    duration: HistogramVec,
    in_flight: IntGaugeVec,
    upstream_errors: IntCounterVec,
    configured: Arc<RwLock<HashSet<String>>>,
}

pub struct InFlightGauge(IntGauge);

impl InFlightGauge {
    pub fn start(gauge: &IntGauge) -> Self {
        gauge.inc();
        Self(gauge.clone())
    }
}

impl Drop for InFlightGauge {
    fn drop(&mut self) {
        self.0.dec();
    }
}

impl Metrics {
    pub fn new() -> Result<Self, prometheus::Error> {
        let registry = Registry::new();
        let requests = IntCounterVec::new(
            Opts::new(
                "rapig_http_requests_total",
                "Requests answered by the gateway.",
            ),
            &["endpoint", "status"],
        )?;
        let duration = HistogramVec::new(
            HistogramOpts::new(
                "rapig_http_request_duration_seconds",
                "Seconds from the request to the response headers.",
            )
            .buckets(DURATION_BOUNDS.to_vec()),
            &["endpoint", "status_class"],
        )?;
        let in_flight = IntGaugeVec::new(
            Opts::new("rapig_http_requests_in_flight", "Requests in flight."),
            &["endpoint"],
        )?;
        let upstream_errors = IntCounterVec::new(
            Opts::new(
                "rapig_upstream_errors_total",
                "Upstream attempts that ended without a response.",
            ),
            &["endpoint", "error"],
        )?;
        registry.register(Box::new(requests.clone()))?;
        registry.register(Box::new(duration.clone()))?;
        registry.register(Box::new(in_flight.clone()))?;
        registry.register(Box::new(upstream_errors.clone()))?;
        Ok(Self {
            registry,
            requests,
            duration,
            in_flight,
            upstream_errors,
            configured: Arc::default(),
        })
    }

    pub fn configure<'a>(&self, paths: impl IntoIterator<Item = &'a str>) {
        let mut configured = self.configured.write().unwrap_or_else(|e| e.into_inner());
        *configured = paths.into_iter().map(str::to_string).collect();
        for family in self.registry.gather() {
            for metric in family.get_metric() {
                let labels: HashMap<&str, &str> = metric
                    .get_label()
                    .iter()
                    .map(|label| (label.name(), label.value()))
                    .collect();
                let Some(endpoint) = labels.get("endpoint") else {
                    continue;
                };
                if *endpoint == UNMATCHED || configured.contains(*endpoint) {
                    continue;
                }
                let _ = match family.name() {
                    "rapig_http_requests_total" => self.requests.remove(&labels),
                    "rapig_http_request_duration_seconds" => self.duration.remove(&labels),
                    "rapig_http_requests_in_flight" => self.in_flight.remove(&labels),
                    _ => self.upstream_errors.remove(&labels),
                };
            }
        }
    }

    fn observed<'a>(&self, endpoint: Option<&'a str>, observe: impl FnOnce(&'a str)) {
        let configured = self.configured.read().unwrap_or_else(|e| e.into_inner());
        match endpoint {
            None => observe(UNMATCHED),
            Some(endpoint) if configured.contains(endpoint) => observe(endpoint),
            Some(_) => {}
        }
    }

    pub fn in_flight(&self, endpoint: &str) -> IntGauge {
        self.in_flight.with_label_values(&[endpoint])
    }

    pub fn upstream_error(&self, endpoint: &str, error: &'static str) {
        self.observed(Some(endpoint), |endpoint| {
            self.upstream_errors
                .with_label_values(&[endpoint, error])
                .inc();
        });
    }

    pub fn observe(&self, endpoint: Option<&str>, status: StatusCode, elapsed: Duration) {
        self.observed(endpoint, |endpoint| {
            self.requests
                .with_label_values(&[endpoint, status.as_str()])
                .inc();
            self.duration
                .with_label_values(&[endpoint, status_class(status.as_u16())])
                .observe(elapsed.as_secs_f64());
        });
    }

    pub fn render(&self) -> String {
        TextEncoder::new()
            .encode_to_string(&self.registry.gather())
            .unwrap_or_default()
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/metrics", get(metrics_handler))
            .with_state(self)
    }
}

pub fn status_class(code: u16) -> &'static str {
    match code / 100 {
        1 => "1xx",
        2 => "2xx",
        3 => "3xx",
        4 => "4xx",
        5 => "5xx",
        _ => "other",
    }
}

async fn metrics_handler(State(metrics): State<Metrics>) -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, prometheus::TEXT_FORMAT)],
        metrics.render(),
    )
}
