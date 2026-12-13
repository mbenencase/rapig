use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path},
    routing::any,
};
use std::time::Duration;

async fn bytes(Path(size): Path<usize>) -> Vec<u8> {
    vec![b'x'; size]
}

async fn delay(Path(ms): Path<u64>) -> &'static str {
    tokio::time::sleep(Duration::from_millis(ms)).await;
    "ok"
}

async fn ok(_body: Bytes) -> &'static str {
    "ok"
}

#[tokio::main]
async fn main() {
    let addr = std::env::args()
        .nth(1)
        .expect("usage: bench_upstream <address>");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("the address cannot be bound");
    let app = Router::new()
        .route("/bytes/{size}", any(bytes))
        .route("/delay/{ms}", any(delay))
        .fallback(ok)
        .layer(DefaultBodyLimit::disable());
    axum::serve(listener, app).await.expect("the server failed");
}
