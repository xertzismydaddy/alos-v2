//! Example API. Run with cargo run --release.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;
use alos_v2::{App, Method, Reply, Request, Server, StatusCode, http::header};
use serde::{Deserialize, Serialize};
use std::{io, net::SocketAddr, time::Duration};

#[derive(Serialize, Deserialize)]
struct Message<'a> {
    #[serde(borrow)]
    message: std::borrow::Cow<'a, str>,
}

fn echo(req: Request<'_>) -> Reply {
    let json = req
        .head
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"));
    if !json {
        return Reply::text("Expected application/json").status(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    match req.json::<Message<'_>>() {
        Ok(value) => Reply::json(value),
        Err(_) => Reply::text("Expected a JSON string field named message")
            .status(StatusCode::BAD_REQUEST),
    }
}

fn main() -> io::Result<()> {
    let addr: SocketAddr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:8080".into())
        .parse()
        .map_err(|_| io::Error::other("expected IP:port"))?;
    let metrics = std::sync::Arc::new(alos_v2::Metrics::default());
    let mut app = App::new()
        .metrics(metrics.clone())
        .gzip()
        .rate_limit(5000, 10000)
        .guard(|head, _| {
            (head.uri.path().len() > 2048)
                .then(|| Reply::text("URI too long").status(StatusCode::URI_TOO_LONG))
        })
        .get("/plaintext", |_| "Hello, World!")
        .get("/", |_| {
            Reply::new("text/html; charset=utf-8", include_str!("dashboard.html"))
                .header(header::CACHE_CONTROL, "no-store".parse().unwrap())
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap())
        })
        .get("/metrics", move |_| {
            metrics
                .snapshot()
                .header(header::CACHE_CONTROL, "no-store".parse().unwrap())
        })
        .get("/events", |_| {
            Reply::stream(
                "text/event-stream",
                futures_util::stream::unfold(1, |n| async move {
                    if n > 5 {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    Some((alos_v2::Bytes::from(format!("data: {n}\n\n")), n + 1))
                }),
            )
            .header(header::CACHE_CONTROL, "no-cache".parse().unwrap())
        })
        .websocket("/ws", |mut socket| async move {
            use futures_util::{SinkExt, StreamExt};
            while let Some(Ok(msg)) = socket.next().await {
                if msg.is_close() {
                    let _ = socket.close(None).await;
                    break;
                }
                if (msg.is_text() || msg.is_binary()) && socket.send(msg).await.is_err() {
                    break;
                }
            }
        })
        .get("/health", |_| Reply::json(serde_json::json!({"ok":true})))
        .get("/users/{id}", |r| {
            Reply::json(serde_json::json!({"id":r.param("id"),"name":r.query("name")}))
        })
        .post("/echo", echo)
        .route_async(Method::GET, "/async/{id}", async |req| {
            tokio::time::sleep(Duration::from_millis(5)).await;
            Reply::text(req.param("id").unwrap().to_owned())
        });
    if let Ok(servers) = std::env::var("AK_BACKENDS") {
        let targets = servers
            .split(',')
            .map(|v| v.trim().parse::<SocketAddr>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other)?;
        let proxy = alos_v2::Proxy::new(targets, 1 << 20);
        app = app.route_async(Method::GET, "/proxy/{*path}", async move |r| {
            proxy.forward(r).await
        });
    }
    let defaults = Server::default();
    let server = Server {
        workers: std::env::var("AK_WORKERS").ok().map(|v| v.parse::<usize>()).transpose().map_err(io::Error::other)?.unwrap_or(defaults.workers.min(4)),
        ..defaults
    };
    let ca = std::env::var_os("AK_CLIENT_CA");
    let strict = match std::env::var_os("AK_TLS13_ONLY") {
        None => false,
        Some(v) if v == "1" => true,
        _ => return Err(io::Error::other("AK_TLS13_ONLY must be 1 or unset")),
    };
    match (std::env::var_os("AK_CERT"), std::env::var_os("AK_KEY")) {
        (Some(cert), Some(key)) => {
            let mut cfg = alos_v2::TlsConfig::new(cert, key);
            if let Some(ca) = ca {
                cfg = cfg.require_client_ca(ca);
            }
            if strict {
                cfg = cfg.tls13_only();
            }
            server.run_secure(addr, app, cfg)
        }
        (None, None) if ca.is_none() && !strict => server.run(addr, app),
        _ => Err(io::Error::other("TLS requires both AK_CERT and AK_KEY")),
    }
}
