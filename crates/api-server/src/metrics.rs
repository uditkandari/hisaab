//! Lock-minimal Prometheus text exposition (`0.0.4`) RED metrics middleware.
//!
//! Tracks Request rate, Errors (`5xx`), and Duration histograms per matched
//! Axum route template (preventing UUID high-cardinality label explosion).
//! Formatted strictly with integer arithmetic (zero floats).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::extract::{MatchedPath, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

const BUCKET_BOUNDS_MICROS: &[u64] = &[
    5_000,     // 0.005s
    10_000,    // 0.01s
    25_000,    // 0.025s
    50_000,    // 0.05s
    100_000,   // 0.1s
    250_000,   // 0.25s
    500_000,   // 0.5s
    1_000_000, // 1s
];
const BUCKET_LABELS: &[&str] = &["0.005", "0.01", "0.025", "0.05", "0.1", "0.25", "0.5", "1"];

#[derive(Default)]
struct HistogramData {
    buckets: [u64; 8],
    count: u64,
    sum_micros: u64,
}

#[derive(Default)]
struct MetricsStore {
    requests: BTreeMap<(String, String, u16), u64>,
    errors_5xx: BTreeMap<(String, String), u64>,
    histograms: BTreeMap<(String, String), HistogramData>,
}

#[derive(Clone, Default)]
pub struct MetricsRegistry {
    inner: Arc<Mutex<MetricsStore>>,
}

impl MetricsRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, method: &str, route: &str, status: u16, duration_micros: u64) {
        let Ok(mut store) = self.inner.lock() else {
            return;
        };
        let key = (method.to_owned(), route.to_owned(), status);
        *store.requests.entry(key).or_insert(0) += 1;

        let route_key = (method.to_owned(), route.to_owned());
        if status >= 500 {
            *store.errors_5xx.entry(route_key.clone()).or_insert(0) += 1;
        }

        let hist = store.histograms.entry(route_key).or_default();
        hist.count = hist.count.saturating_add(1);
        hist.sum_micros = hist.sum_micros.saturating_add(duration_micros);
        for (idx, &bound) in BUCKET_BOUNDS_MICROS.iter().enumerate() {
            if duration_micros <= bound
                && let Some(slot) = hist.buckets.get_mut(idx)
            {
                *slot = slot.saturating_add(1);
            }
        }
    }

    pub fn render_prometheus(&self) -> String {
        let Ok(store) = self.inner.lock() else {
            return String::new();
        };
        let mut out = String::with_capacity(1024);

        let _ = writeln!(
            out,
            "# HELP http_requests_total Total HTTP requests partitioned by method, route, and status."
        );
        let _ = writeln!(out, "# TYPE http_requests_total counter");
        for ((method, route, status), count) in &store.requests {
            let _ = writeln!(
                out,
                "http_requests_total{{method=\"{method}\",route=\"{route}\",status=\"{status}\"}} {count}"
            );
        }

        let _ = writeln!(
            out,
            "# HELP http_requests_errors_total Total HTTP 5xx error responses partitioned by method and route."
        );
        let _ = writeln!(out, "# TYPE http_requests_errors_total counter");
        for ((method, route), count) in &store.errors_5xx {
            let _ = writeln!(
                out,
                "http_requests_errors_total{{method=\"{method}\",route=\"{route}\"}} {count}"
            );
        }

        let _ = writeln!(
            out,
            "# HELP http_request_duration_seconds HTTP request latency histogram in seconds."
        );
        let _ = writeln!(out, "# TYPE http_request_duration_seconds histogram");
        for ((method, route), hist) in &store.histograms {
            for (idx, label) in BUCKET_LABELS.iter().enumerate() {
                let count = hist.buckets.get(idx).copied().unwrap_or(0);
                let _ = writeln!(
                    out,
                    "http_request_duration_seconds_bucket{{method=\"{method}\",route=\"{route}\",le=\"{label}\"}} {count}"
                );
            }
            let _ = writeln!(
                out,
                "http_request_duration_seconds_bucket{{method=\"{method}\",route=\"{route}\",le=\"+Inf\"}} {}",
                hist.count
            );
            let secs = hist.sum_micros / 1_000_000;
            let rem = hist.sum_micros % 1_000_000;
            let _ = writeln!(
                out,
                "http_request_duration_seconds_sum{{method=\"{method}\",route=\"{route}\"}} {secs}.{rem:06}"
            );
            let _ = writeln!(
                out,
                "http_request_duration_seconds_count{{method=\"{method}\",route=\"{route}\"}} {}",
                hist.count
            );
        }

        out
    }
}

pub async fn red_metrics_middleware(
    State(metrics): State<MetricsRegistry>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().as_str().to_owned();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_else(|| "unmatched".to_owned());
    let start = Instant::now();
    let resp = next.run(req).await;
    let duration_micros = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
    metrics.record(&method, &route, resp.status().as_u16(), duration_micros);
    resp
}

pub async fn metrics_handler(State(metrics): State<MetricsRegistry>) -> impl IntoResponse {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        metrics.render_prometheus(),
    )
}
