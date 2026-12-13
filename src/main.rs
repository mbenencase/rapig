mod parser;

use axum::body::Body;
use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    response::Response,
};
use parser::Config;
use std::{sync::Arc, time::Instant};
use tower_http::trace::TraceLayer;

struct AppState {
    config: Config,
    http_client: reqwest::Client,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_max_level(tracing::Level::INFO)
        .init();

    let config = parser::parse_config_from_file("./config.json").unwrap();

    let app = app_router(config);

    let listener = tokio::net::TcpListener::bind("0.0.0.0:3000").await.unwrap();

    tracing::info!("Gateway listening on {}", listener.local_addr().unwrap());

    axum::serve(listener, app).await.unwrap();
}

fn app_router(config: Config) -> Router {
    let state = Arc::new(AppState {
        config,
        http_client: reqwest::Client::new(),
    });

    Router::new()
        .layer(TraceLayer::new_for_http())
        .fallback(proxy_handler)
        .with_state(state)
}

fn upstream_url(endpoint: &parser::Endpoint, path: &str, query: &str) -> String {
    let path = if endpoint.strip_prefix {
        path.strip_prefix(&endpoint.path).unwrap_or(path)
    } else {
        path
    };

    if query.is_empty() {
        format!("{}{}", endpoint.base, path)
    } else {
        format!("{}{}?{}", endpoint.base, path, query)
    }
}

fn match_endpoint<'a>(
    endpoints: &'a [parser::Endpoint],
    path: &str,
) -> Option<&'a parser::Endpoint> {
    endpoints
        .iter()
        .filter(|e| {
            path.strip_prefix(e.path.as_str()).is_some_and(|rest| {
                rest.is_empty() || rest.starts_with('/') || e.path.ends_with('/')
            })
        })
        .min_by_key(|e| std::cmp::Reverse(e.path.len()))
}

async fn proxy_handler(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Result<Response<Body>, StatusCode> {
    // FIX: Convert the borrowed &str into an owned String immediately
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or_default().to_string();
    let method = req.method().clone();

    // FIX: Convert the extracted trace ID string slice into an owned String.
    // If it's missing, we provide an owned String "unknown".
    let trace_id = req
        .headers()
        .get("x-request-id")
        .and_then(|h| h.to_str().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let endpoint = match_endpoint(&state.config.endpoints, &path);

    let Some(endpoint) = endpoint else {
        // STRUCTURED LOG: 404 Error
        tracing::warn!(
            "trace_id" = %trace_id,
            "http.path" = %path,
            "http.method" = %method,
            "http.status_code" = 404,
            "No routing config found for path"
        );
        return Err(StatusCode::NOT_FOUND);
    };

    // =======================================
    // Handling Dynamic Auth Header
    // =======================================
    if let Some(auth) = &endpoint.auth {
        let header_value = req.headers().get(&auth.header_name);
        let is_authorized = match header_value {
            Some(val) => val.to_str().unwrap_or("") == auth.expected_value,
            None => false,
        };

        if !is_authorized {
            tracing::warn!(
                "trace_id" = %trace_id,
                "http.path" = %path,
                "gateway.auth_status" = "failed",
                "gateway.auth_header" = %auth.header_name,
                "http.status_code" = 401,
                "Unauthorized access attempt"
            );
            return Err(StatusCode::UNAUTHORIZED);
        }
    }

    let downstream_url = upstream_url(endpoint, &path, &query);

    let mut headers = req.headers().clone();
    headers.remove(axum::http::header::HOST);

    let body_bytes = axum::body::to_bytes(req.into_body(), usize::MAX)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;

    let start = Instant::now();

    let res = state
        .http_client
        .request(method.clone(), &downstream_url)
        .headers(headers)
        .body(body_bytes)
        .send()
        .await
        .map_err(|e| {
            tracing::error!(
                "trace_id" = %trace_id,
                "http.path" = %path,
                "gateway.upstream_url" = %downstream_url,
                "error" = %e,
                "http.status_code" = 502,
                "Upstream request failed"
            );
            StatusCode::BAD_GATEWAY
        })?;

    let request_time = start.elapsed();
    let status_code = res.status();

    let mut response_builder = axum::http::Response::builder().status(status_code);
    if let Some(headers_mut) = response_builder.headers_mut() {
        for (k, v) in res.headers() {
            headers_mut.insert(k, v.clone());
        }
    }

    let res_bytes = res
        .bytes()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    tracing::info!(
        "trace_id" = %trace_id,
        "http.method" = %method,
        "http.path" = %path,
        "http.status_code" = status_code.as_u16(),
        "http.latency_ms" = request_time.as_millis(),
        "gateway.upstream_url" = %downstream_url
    );

    Ok(response_builder.body(Body::from(res_bytes)).unwrap())
}

// ==========================================
// TESTS
// ==========================================
#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_config_from_str;
    use tower::ServiceExt;

    #[test]
    fn test_upstream_url_applies_strip_prefix() {
        let raw_config = r#"{ "endpoints": [
            { "base": "http://up/users", "path": "/secure-users", "port": 80, "strip_prefix": true },
            { "base": "http://up", "path": "/todos", "port": 80 }
        ] }"#;
        let config = parse_config_from_str(raw_config).unwrap();
        let stripped = &config.endpoints[0];
        let kept = &config.endpoints[1];

        assert_eq!(
            upstream_url(stripped, "/secure-users", ""),
            "http://up/users"
        );
        assert_eq!(
            upstream_url(stripped, "/secure-users/1", "a=b"),
            "http://up/users/1?a=b"
        );
        assert_eq!(upstream_url(kept, "/todos/1", ""), "http://up/todos/1");
    }

    #[test]
    fn test_match_endpoint_uses_segments_and_longest_prefix() {
        let raw_config = r#"{ "endpoints": [
            { "base": "http://a", "path": "/api", "port": 80 },
            { "base": "http://b", "path": "/api/v1/users", "port": 80 },
            { "base": "http://c", "path": "/todos", "port": 80 }
        ] }"#;
        let config = parse_config_from_str(raw_config).unwrap();
        let matched = |path| match_endpoint(&config.endpoints, path).map(|e| e.base.as_str());

        assert_eq!(matched("/todos"), Some("http://c"));
        assert_eq!(matched("/todos/1"), Some("http://c"));
        assert_eq!(matched("/todos-anything"), None);
        assert_eq!(matched("/api/v1"), Some("http://a"));
        assert_eq!(matched("/api/v1/users/7"), Some("http://b"));
        assert_eq!(matched("/api/v1/users-x"), Some("http://a"));
    }

    #[tokio::test]
    async fn test_not_found_endpoint() {
        let raw_config = r#"{ "endpoints": [] }"#;
        let config = parse_config_from_str(raw_config).unwrap();
        let app = app_router(config);

        let request = Request::builder()
            .uri("/does-not-exist")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
