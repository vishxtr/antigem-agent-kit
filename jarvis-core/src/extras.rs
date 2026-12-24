use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Router;
use once_cell::sync::Lazy;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::net::TcpListener;

pub const DEFAULT_URLPROXY_PORT: u16 = 8792;
pub const DEFAULT_FREEPI_PORT: u16 = 8794;
const FREEPI_UPSTREAM: &str = "api.freepi.ai";

static EMBED_URLPROXY: AtomicBool = AtomicBool::new(false);
static EMBED_FREEPI: AtomicBool = AtomicBool::new(false);

static FWD_HTTP: Lazy<reqwest::Client> = Lazy::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(8)
        .timeout(Duration::from_secs(600))
        .connect_timeout(Duration::from_secs(20))
        .build()
        .expect("fwd reqwest client")
});

fn is_hop_by_hop(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host" | "connection" | "keep-alive" | "proxy-connection"
            | "te" | "trailers" | "transfer-encoding" | "upgrade" | "content-length" | "accept-encoding"
    )
}

fn read_freepi_token() -> Option<String> {
    let p = format!("{}/.free-pi/agent/credentials.json", crate::proto::home_dir());
    let raw = std::fs::read_to_string(p).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    v.get("token").and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string())
}

fn read_freepi_version() -> String {
    let prefix = std::env::var("PREFIX").unwrap_or_else(|_| "/data/user/0/ai.antigem/files/usr".into());
    let p = format!("{}/lib/node_modules/free-pi-cli/package.json", prefix);
    std::fs::read_to_string(p)
        .ok()
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .and_then(|v| v.get("version").and_then(|x| x.as_str()).map(|s| s.to_string()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "0.6.43".into())
}

async fn urlproxy_handler(req: Request) -> Response {
    let method = req.method().clone();
    let pq = req.uri().path_and_query().map(|x| x.as_str().to_string()).unwrap_or_else(|| "/".into());
    if pq == "/" || pq == "/health" {
        return Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"ok":true,"engine":"jarvis-core-urlproxy","streaming":true}"#))
            .unwrap_or_else(|_| Response::new(Body::from(r#"{"ok":true}"#)));
    }
    let target = pq.trim_start_matches('/').to_string();
    let low_target = target.to_ascii_lowercase();
    if !(low_target.starts_with("https://") || low_target.starts_with("http://")) {
        return Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(Body::from("expected /<absolute-url> path"))
            .unwrap_or_else(|_| Response::new(Body::from("bad request")));
    }
    // Zero-allocation SSRF firewall check (no SQLite open per request!)
    let fw_ok = crate::nod::check_firewall_static(&target);
    if !fw_ok.0 {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "error": format!("blocked by firewall: {}", fw_ok.1) }).to_string()))
            .unwrap_or_else(|_| Response::new(Body::from("blocked by firewall")));
    }
    let in_headers = req.headers().clone();
    let body: Bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body(Body::from(format!("read body failed: {}", e)))
                .unwrap_or_else(|_| Response::new(Body::from("read body failed")));
        }
    };
    let mut rb = FWD_HTTP.request(method, &target);
    for (k, v) in in_headers.iter() {
        if !is_hop_by_hop(k.as_str()) {
            rb = rb.header(k.as_str(), v.as_bytes());
        }
    }
    if !body.is_empty() {
        rb = rb.body(body);
    }
    forward_stream_response(rb.send().await).await
}

async fn freepi_handler(req: Request) -> Response {
    let method = req.method().clone();
    let pq = req.uri().path_and_query().map(|x| x.as_str().to_string()).unwrap_or_else(|| "/".into());
    if pq == "/health" {
        return Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "ok": true,
                    "engine": "jarvis-core-freepi",
                    "streaming": true,
                    "has_token": read_freepi_token().is_some()
                })
                .to_string(),
            ))
            .unwrap_or_else(|_| Response::new(Body::from(r#"{"ok":true}"#)));
    }
    let url = format!("https://{}{}", FREEPI_UPSTREAM, pq);
    let in_headers = req.headers().clone();
    let body: Bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body(Body::from(format!("read body failed: {}", e)))
                .unwrap_or_else(|_| Response::new(Body::from("read body failed")));
        }
    };
    let tok = read_freepi_token();
    let ver = read_freepi_version();
    let mut last_err: Option<reqwest::Error> = None;
    for attempt in 0..3u64 {
        let mut rb = FWD_HTTP.request(method.clone(), &url);
        for (k, v) in in_headers.iter() {
            if !is_hop_by_hop(k.as_str()) && !k.as_str().eq_ignore_ascii_case("authorization") {
                rb = rb.header(k.as_str(), v.as_bytes());
            }
        }
        rb = rb.header("host", FREEPI_UPSTREAM);
        rb = rb.header("accept-encoding", "identity");
        rb = rb.header("x-client-version", &ver);
        if let Some(ref t) = tok {
            rb = rb.header("authorization", format!("Bearer {}", t));
        }
        if !body.is_empty() {
            rb = rb.body(body.clone());
        }
        match rb.send().await {
            Ok(resp) => return forward_stream_response(Ok(resp)).await,
            Err(e) => {
                last_err = Some(e);
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(500 * (attempt + 1))).await;
                }
            }
        }
    }
    match last_err {
        Some(e) => forward_stream_response(Err(e)).await,
        None => Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"error":"upstream failed"}"#))
            .unwrap_or_else(|_| Response::new(Body::from("upstream failed"))),
    }
}

/// True chunked streaming forwarder — returns first SSE bytes immediately with minimal RAM!
async fn forward_stream_response(res: Result<reqwest::Response, reqwest::Error>) -> Response {
    match res {
        Ok(resp) => {
            let status = resp.status();
            let mut out_headers = HeaderMap::new();
            for (k, v) in resp.headers().iter() {
                if !is_hop_by_hop(k.as_str()) {
                    if let Ok(hv) = HeaderValue::from_bytes(v.as_bytes()) {
                        out_headers.append(k.clone(), hv);
                    }
                }
            }
            let stream = resp.bytes_stream();
            let mut builder = Response::builder().status(status);
            if let Some(hm) = builder.headers_mut() {
                *hm = out_headers;
            }
            builder.body(Body::from_stream(stream)).unwrap_or_else(|_| Response::new(Body::from("stream build failed")))
        }
        Err(e) => Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "error": crate::redact::redact_str(&e.to_string()) }).to_string()))
            .unwrap_or_else(|_| Response::new(Body::from("upstream error"))),
    }
}

pub fn spawn_embedded_extras() {
    if std::env::var("JARVIS_EMBEDDED_PROXIES").as_deref() == Ok("0") {
        return;
    }
    let up_port = std::env::var("URLPROXY_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(DEFAULT_URLPROXY_PORT);
    let fp_port = std::env::var("FREEPI_PROXY_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(DEFAULT_FREEPI_PORT);

    tokio::spawn(async move {
        let addr = format!("127.0.0.1:{}", up_port);
        match TcpListener::bind(&addr).await {
            Ok(listener) => {
                EMBED_URLPROXY.store(true, Ordering::Relaxed);
                eprintln!("jarvis-core proxy [urlproxy] listening on http://{}", addr);
                let app = Router::new().fallback(urlproxy_handler);
                let _ = axum::serve(listener, app).await;
                EMBED_URLPROXY.store(false, Ordering::Relaxed);
            }
            Err(e) => eprintln!("jarvis-core proxy [urlproxy] skipped: {}", e),
        }
    });

    tokio::spawn(async move {
        let addr = format!("127.0.0.1:{}", fp_port);
        match TcpListener::bind(&addr).await {
            Ok(listener) => {
                EMBED_FREEPI.store(true, Ordering::Relaxed);
                eprintln!("jarvis-core proxy [freepi] listening on http://{} -> https://{}", addr, FREEPI_UPSTREAM);
                let app = Router::new().fallback(freepi_handler);
                let _ = axum::serve(listener, app).await;
                EMBED_FREEPI.store(false, Ordering::Relaxed);
            }
            Err(e) => eprintln!("jarvis-core proxy [freepi] skipped: {}", e),
        }
    });
}

pub fn extra_proxy_status() -> Value {
    json!({
        "urlproxy": {
            "port": DEFAULT_URLPROXY_PORT,
            "open": crate::router::tcp_open("127.0.0.1", DEFAULT_URLPROXY_PORT, 35),
            "embedded": EMBED_URLPROXY.load(Ordering::Relaxed),
            "streaming": true
        },
        "freepi_cli": {
            "port": DEFAULT_FREEPI_PORT,
            "open": crate::router::tcp_open("127.0.0.1", DEFAULT_FREEPI_PORT, 35),
            "embedded": EMBED_FREEPI.load(Ordering::Relaxed),
            "streaming": true,
            "upstream": FREEPI_UPSTREAM
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hop_by_hop_filters_sensitive_headers() {
        assert!(is_hop_by_hop("Host"));
        assert!(is_hop_by_hop("Transfer-Encoding"));
        assert!(!is_hop_by_hop("Content-Type"));
        assert!(!is_hop_by_hop("x-client-version"));
    }
}
