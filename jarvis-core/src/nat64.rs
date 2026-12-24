use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Router;
use once_cell::sync::Lazy;
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{copy_bidirectional, AsyncReadExt, AsyncWriteExt};
use tokio::net::{lookup_host, TcpListener, TcpStream};

pub const DEFAULT_TOKENROUTER_PORT: u16 = 8788;
pub const DEFAULT_FORTYTWO_PORT: u16 = 8789;
pub const DEFAULT_NAT64_PORT: u16 = 8790;

pub const TOKENROUTER_HOST: &str = "api.tokenrouter.com";
pub const FORTYTWO_HOST: &str = "api.fortytwo.network";

static EMBED_TOKENROUTER: AtomicBool = AtomicBool::new(false);
static EMBED_FORTYTWO: AtomicBool = AtomicBool::new(false);
static EMBED_NAT64: AtomicBool = AtomicBool::new(false);

pub fn nat64_map(ip: Ipv4Addr) -> Ipv6Addr {
    let o = ip.octets();
    let hi = ((o[0] as u16) << 8) | (o[1] as u16);
    let lo = ((o[2] as u16) << 8) | (o[3] as u16);
    Ipv6Addr::new(0x0064, 0xff9b, 0, 0, 0, 0, hi, lo)
}

pub fn parse_connect_target(uri: &str) -> Option<(String, u16)> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()).unwrap_or(443);
        if host.is_empty() { return None; }
        return Some((host.to_string(), port));
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':') {
        let port = port_str.parse::<u16>().ok()?;
        if host.is_empty() { return None; }
        Some((host.to_string(), port))
    } else {
        Some((trimmed.to_string(), 443))
    }
}

async fn resolve_nat64(host: &str, port: u16, prefer_v6: bool) -> Result<Vec<SocketAddr>, String> {
    let target = format!("{}:{}", host, port);
    let looked = lookup_host(&target)
        .await
        .map_err(|e| format!("dns lookup {}: {}", target, e))?;
    let mut v6 = Vec::new();
    let mut v4_mapped = Vec::new();
    for sa in looked {
        match sa.ip() {
            IpAddr::V6(addr) => v6.push(SocketAddr::new(IpAddr::V6(addr), port)),
            IpAddr::V4(addr) => v4_mapped.push(SocketAddr::new(IpAddr::V6(nat64_map(addr)), port)),
        }
    }
    let out = if prefer_v6 && !v6.is_empty() {
        v6
    } else if !v4_mapped.is_empty() {
        v4_mapped
    } else {
        v6
    };
    if out.is_empty() {
        return Err(format!("no DNS addresses for {}", host));
    }
    Ok(out)
}

#[derive(Clone)]
struct ProxyState {
    upstream_host: String,
    cache: Arc<Mutex<Option<(Instant, Vec<SocketAddr>, reqwest::Client)>>>,
}

impl ProxyState {
    fn new(upstream_host: &str) -> Self {
        Self {
            upstream_host: upstream_host.to_string(),
            cache: Arc::new(Mutex::new(None)),
        }
    }

    async fn client_for_nat64(&self) -> Result<reqwest::Client, String> {
        if let Ok(g) = self.cache.lock() {
            if let Some((ref at, _, ref c)) = *g {
                if at.elapsed() < Duration::from_secs(120) {
                    return Ok(c.clone());
                }
            }
        }
        let addrs = resolve_nat64(&self.upstream_host, 443, false).await?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(20))
            .resolve_to_addrs(&self.upstream_host, &addrs)
            .build()
            .map_err(|e| format!("build proxy client: {}", e))?;
        if let Ok(mut g) = self.cache.lock() {
            *g = Some((Instant::now(), addrs, client.clone()));
        }
        Ok(client)
    }

    fn invalidate(&self) {
        if let Ok(mut g) = self.cache.lock() {
            *g = None;
        }
    }
}

fn is_hop_by_hop(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host" | "connection" | "keep-alive" | "proxy-authenticate" | "proxy-authorization"
            | "te" | "trailers" | "transfer-encoding" | "upgrade" | "content-length"
    )
}

async fn forward_https(State(st): State<ProxyState>, req: Request) -> Response {
    let method = req.method().clone();
    let pq = req
        .uri()
        .path_and_query()
        .map(|x| x.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let in_headers = req.headers().clone();
    let body: Bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body(Body::from(format!("read body failed: {}", e)))
                .unwrap_or_else(|_| Response::new(Body::from("bad request")));
        }
    };

    let url = format!("https://{}{}", st.upstream_host, pq);
    let client = match st.client_for_nat64().await {
        Ok(c) => c,
        Err(e) => {
            return Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .header("content-type", "text/plain")
                .body(Body::from(format!("upstream DNS failed: {}", e)))
                .unwrap_or_else(|_| Response::new(Body::from("upstream DNS failed")));
        }
    };

    let mut last_err = String::new();
    for attempt in 0..2 {
        let c = if attempt == 0 {
            client.clone()
        } else {
            st.invalidate();
            match st.client_for_nat64().await {
                Ok(nc) => nc,
                Err(e) => {
                    last_err = e;
                    break;
                }
            }
        };
        let mut rb = c.request(method.clone(), &url);
        for (k, v) in in_headers.iter() {
            if !is_hop_by_hop(k.as_str()) {
                rb = rb.header(k.as_str(), v.as_bytes());
            }
        }
        rb = rb.header("host", &st.upstream_host);
        if !body.is_empty() {
            rb = rb.body(body.clone());
        }
        match rb.send().await {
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
                let out_body = match resp.bytes().await {
                    Ok(b) => b,
                    Err(e) => {
                        return Response::builder()
                            .status(StatusCode::BAD_GATEWAY)
                            .body(Body::from(format!("upstream read failed: {}", e)))
                            .unwrap_or_else(|_| Response::new(Body::from("upstream read failed")));
                    }
                };
                let mut builder = Response::builder().status(status);
                if let Some(hm) = builder.headers_mut() {
                    *hm = out_headers;
                }
                return builder.body(Body::from(out_body)).unwrap_or_else(|_| Response::new(Body::from("response build failed")));
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
    }

    Response::builder()
        .status(StatusCode::BAD_GATEWAY)
        .header("content-type", "text/plain")
        .body(Body::from(format!("upstream failed: {}", last_err)))
        .unwrap_or_else(|_| Response::new(Body::from("upstream failed")))
}

pub async fn serve_https_proxy(
    name: &str,
    port: u16,
    upstream_host: &str,
    flag: Option<&'static AtomicBool>,
) -> Result<(), String> {
    let addr = format!("127.0.0.1:{}", port);
    let listener = TcpListener::bind(&addr)
        .await
        .map_err(|e| format!("bind {} ({}): {}", name, addr, e))?;
    if let Some(f) = flag {
        f.store(true, Ordering::Relaxed);
    }
    eprintln!("jarvis-core proxy [{}] listening on http://{} -> https://{}", name, addr, upstream_host);
    let app = Router::new()
        .fallback(forward_https)
        .with_state(ProxyState::new(upstream_host));
    let res = axum::serve(listener, app).await.map_err(|e| e.to_string());
    if let Some(f) = flag {
        f.store(false, Ordering::Relaxed);
    }
    res
}

static CONNECT_SEM: Lazy<Arc<tokio::sync::Semaphore>> = Lazy::new(|| Arc::new(tokio::sync::Semaphore::new(64)));

async fn handle_connect_client(mut client: TcpStream) {
    let Ok(_permit) = CONNECT_SEM.clone().try_acquire_owned() else {
        let _ = client.write_all(b"HTTP/1.1 503 Service Unavailable\r\n\r\n").await;
        return;
    };
    let mut buf = [0u8; 4096];
    let mut filled = 0usize;
    let header_res = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if filled >= buf.len() {
                return Err(431u16);
            }
            match client.read(&mut buf[filled..]).await {
                Ok(0) | Err(_) => return Err(0u16),
                Ok(n) => {
                    filled += n;
                    if let Some(pos) = buf[..filled].windows(4).position(|w| w == b"\r\n\r\n") {
                        return Ok(pos + 4);
                    }
                }
            }
        }
    })
    .await;
    let header_end = match header_res {
        Ok(Ok(end)) => end,
        Ok(Err(431)) => {
            let _ = client.write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\n\r\n").await;
            return;
        }
        _ => return,
    };

    let req_head = String::from_utf8_lossy(&buf[..header_end]);
    let first_line = req_head.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");

    if !method.eq_ignore_ascii_case("CONNECT") {
        let _ = client
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Type: text/plain\r\nContent-Length: 13\r\n\r\nCONNECT only\n")
            .await;
        return;
    }

    let Some((host, port)) = parse_connect_target(target) else {
        let _ = client.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
        return;
    };

    // Block loopback/private/link-local targets on the CONNECT proxy (SSRF protection)
    let low_h = host.trim_end_matches('.').to_ascii_lowercase();
    if low_h == "localhost"
        || low_h.ends_with(".local")
        || crate::nod::parse_any_ip(&low_h).map(crate::nod::is_blocked_private_ip).unwrap_or(false)
    {
        let _ = client.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await;
        return;
    }

    let addrs = match resolve_nat64(&host, port, true).await {
        Ok(a) => a,
        Err(_) => {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
            return;
        }
    };

    let mut upstream_opt = None;
    for sa in addrs {
        if crate::nod::is_blocked_private_ip(sa.ip()) {
            continue;
        }
        if let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(20), TcpStream::connect(sa)).await {
            upstream_opt = Some(stream);
            break;
        }
    }
    let Some(mut upstream) = upstream_opt else {
        let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
        return;
    };

    if client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.is_err() {
        return;
    }
    if filled > header_end {
        if upstream.write_all(&buf[header_end..filled]).await.is_err() {
            return;
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(300), copy_bidirectional(&mut client, &mut upstream)).await;
}

pub async fn serve_connect_proxy(port: u16, flag: Option<&'static AtomicBool>) -> Result<(), String> {
    let addr = format!("127.0.0.1:{}", port);
    let listener = TcpListener::bind(&addr)
        .await
        .map_err(|e| format!("bind nat64 ({}): {}", addr, e))?;
    if let Some(f) = flag {
        f.store(true, Ordering::Relaxed);
    }
    eprintln!("jarvis-core proxy [nat64] listening on http://{} (CONNECT)", addr);
    loop {
        match listener.accept().await {
            Ok((sock, _)) => {
                tokio::spawn(handle_connect_client(sock));
            }
            Err(e) => {
                if let Some(f) = flag {
                    f.store(false, Ordering::Relaxed);
                }
                return Err(e.to_string());
            }
        }
    }
}

fn env_port(key: &str, default: u16) -> u16 {
    std::env::var(key).ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

/// Starts embedded NAT64 proxies inside `jarvis-core daemon`.
/// Cleanly skips any port already bound by an external process (zero downtime swap).
pub fn spawn_embedded_proxies() {
    if std::env::var("JARVIS_EMBEDDED_PROXIES").as_deref() == Ok("0") {
        return;
    }
    let tr_port = env_port("TOKENROUTER_PROXY_PORT", DEFAULT_TOKENROUTER_PORT);
    let ft_port = env_port("FORTYTWO_PROXY_PORT", DEFAULT_FORTYTWO_PORT);
    let n64_port = env_port("NAT64_PROXY_PORT", DEFAULT_NAT64_PORT);

    tokio::spawn(async move {
        if let Err(e) = serve_https_proxy("tokenrouter", tr_port, TOKENROUTER_HOST, Some(&EMBED_TOKENROUTER)).await {
            eprintln!("jarvis-core proxy [tokenrouter] skipped: {}", e);
        }
    });
    tokio::spawn(async move {
        if let Err(e) = serve_https_proxy("fortytwo", ft_port, FORTYTWO_HOST, Some(&EMBED_FORTYTWO)).await {
            eprintln!("jarvis-core proxy [fortytwo] skipped: {}", e);
        }
    });
    tokio::spawn(async move {
        if let Err(e) = serve_connect_proxy(n64_port, Some(&EMBED_NAT64)).await {
            eprintln!("jarvis-core proxy [nat64] skipped: {}", e);
        }
    });
}

static PROXY_STATUS_CACHE: Lazy<Mutex<Option<(Instant, Value)>>> = Lazy::new(|| Mutex::new(None));

pub fn proxy_status() -> Value {
    if let Ok(g) = PROXY_STATUS_CACHE.lock() {
        if let Some((ref at, ref val)) = *g {
            if at.elapsed() < Duration::from_secs(15) {
                return val.clone();
            }
        }
    }
    let tr_port = env_port("TOKENROUTER_PROXY_PORT", DEFAULT_TOKENROUTER_PORT);
    let ft_port = env_port("FORTYTWO_PROXY_PORT", DEFAULT_FORTYTWO_PORT);
    let n64_port = env_port("NAT64_PROXY_PORT", DEFAULT_NAT64_PORT);
    let val = json!({
        "tokenrouter": {
            "port": tr_port,
            "open": crate::router::tcp_open("127.0.0.1", tr_port, 35),
            "embedded": EMBED_TOKENROUTER.load(Ordering::Relaxed),
            "upstream": TOKENROUTER_HOST
        },
        "fortytwo": {
            "port": ft_port,
            "open": crate::router::tcp_open("127.0.0.1", ft_port, 35),
            "embedded": EMBED_FORTYTWO.load(Ordering::Relaxed),
            "upstream": FORTYTWO_HOST
        },
        "nat64": {
            "port": n64_port,
            "open": crate::router::tcp_open("127.0.0.1", n64_port, 35),
            "embedded": EMBED_NAT64.load(Ordering::Relaxed)
        }
    });
    if let Ok(mut g) = PROXY_STATUS_CACHE.lock() {
        *g = Some((Instant::now(), val.clone()));
    }
    val
}

pub async fn run_cli_proxy(which: &str) -> Result<(), String> {
    let tr_port = env_port("TOKENROUTER_PROXY_PORT", DEFAULT_TOKENROUTER_PORT);
    let ft_port = env_port("FORTYTWO_PROXY_PORT", DEFAULT_FORTYTWO_PORT);
    let n64_port = env_port("NAT64_PROXY_PORT", DEFAULT_NAT64_PORT);
    match which {
        "tokenrouter" => serve_https_proxy("tokenrouter", tr_port, TOKENROUTER_HOST, None).await,
        "fortytwo" => serve_https_proxy("fortytwo", ft_port, FORTYTWO_HOST, None).await,
        "nat64" | "nat64proxy" => serve_connect_proxy(n64_port, None).await,
        "all" => {
            let t1 = tokio::spawn(async move { serve_https_proxy("tokenrouter", tr_port, TOKENROUTER_HOST, None).await });
            let t2 = tokio::spawn(async move { serve_https_proxy("fortytwo", ft_port, FORTYTWO_HOST, None).await });
            let t3 = tokio::spawn(async move { serve_connect_proxy(n64_port, None).await });
            let (r1, r2, r3) = tokio::join!(t1, t2, t3);
            r1.map_err(|e| e.to_string())??;
            r2.map_err(|e| e.to_string())??;
            r3.map_err(|e| e.to_string())??;
            Ok(())
        }
        other => Err(format!("unknown proxy target '{}' (use: tokenrouter|fortytwo|nat64|all)", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_ipv4_to_well_known_nat64() {
        assert_eq!(
            nat64_map(Ipv4Addr::new(1, 2, 3, 4)),
            Ipv6Addr::new(0x0064, 0xff9b, 0, 0, 0, 0, 0x0102, 0x0304)
        );
        assert_eq!(
            nat64_map(Ipv4Addr::new(192, 0, 2, 33)),
            Ipv6Addr::new(0x0064, 0xff9b, 0, 0, 0, 0, 0xc000, 0x0221)
        );
    }

    #[test]
    fn parses_connect_targets() {
        assert_eq!(parse_connect_target("example.com:443"), Some(("example.com".into(), 443)));
        assert_eq!(parse_connect_target("example.com"), Some(("example.com".into(), 443)));
        assert_eq!(parse_connect_target("[64:ff9b::102:304]:8443"), Some(("64:ff9b::102:304".into(), 8443)));
        assert_eq!(parse_connect_target(""), None);
    }
}
