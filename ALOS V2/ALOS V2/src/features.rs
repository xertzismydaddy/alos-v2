use super::*;
use futures_util::Stream;
use http_body::{Body, Frame, SizeHint};
use hyper_util::rt::TokioIo;
use std::{
    collections::HashMap,
    io::Write,
    net::IpAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};
pub use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        handshake::server::create_response_with_body,
        protocol::{Role, WebSocketConfig},
    },
};
pub type WebSocket = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

pub(crate) enum Payload {
    Data(Bytes),
    Stream(Pin<Box<dyn Stream<Item = Bytes>>>),
}
impl Body for Payload {
    type Data = Bytes;
    type Error = std::convert::Infallible;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        match &mut *self {
            Self::Data(v) if v.is_empty() => Poll::Ready(None),
            Self::Data(v) => Poll::Ready(Some(Ok(Frame::data(std::mem::take(v))))),
            Self::Stream(s) => s
                .as_mut()
                .poll_next(cx)
                .map(|x| x.map(|v| Ok(Frame::data(v)))),
        }
    }
    fn is_end_stream(&self) -> bool {
        matches!(self,Self::Data(v) if v.is_empty())
    }
    fn size_hint(&self) -> SizeHint {
        match self {
            Self::Data(b) => SizeHint::with_exact(b.len() as u64),
            _ => SizeHint::default(),
        }
    }
}

impl Reply {
    pub fn stream(content_type: &'static str, s: impl Stream<Item = Bytes> + 'static) -> Self {
        let mut r = Self::new(content_type, "");
        *r.0.body_mut() = Payload::Stream(Box::pin(s));
        r
    }
}
#[derive(Default)]
pub struct Metrics {
    requests: AtomicU64,
    errors: AtomicU64,
    total_us: AtomicU64,
}
impl Metrics {
    pub fn snapshot(&self) -> Reply {
        let n = self.requests.load(Relaxed);
        Reply::json(
            serde_json::json!({"requests":n,"errors":self.errors.load(Relaxed),"mean_us":self.total_us.load(Relaxed)/n.max(1)}),
        )
    }
}
pub(crate) struct Upgrade(pub Box<dyn FnOnce(hyper::upgrade::OnUpgrade) + Send + Sync>);
impl App {
    pub fn metrics(mut self, metrics: Arc<Metrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }
    pub fn gzip(mut self) -> Self {
        self.gzip = true;
        self
    }
    /// Per-peer token buckets use the TCP/QUIC address, never a client-supplied header.
    pub fn rate_limit(self, per_second: u32, burst: u32) -> Self {
        assert!(per_second > 0 && burst > 0);
        let state: [_; 64] = std::array::from_fn(|_| Mutex::new(HashMap::<IpAddr, (f64, Instant)>::new()));
        let hash = std::collections::hash_map::RandomState::new();
        self.guard(move |_, peer| {
            use std::hash::BuildHasher;
            let shard = (hash.hash_one(peer.ip()) as usize) & 63;
            let mut map = state[shard].lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if map.len() >= 256 && !map.contains_key(&peer.ip()) {
                map.retain(|_, v| now.duration_since(v.1) < Duration::from_secs(60));
                if map.len() >= 256 {
                    return Some(Reply::text("Busy").status(StatusCode::SERVICE_UNAVAILABLE));
                }
            }
            let (tokens, stamp) = map.entry(peer.ip()).or_insert((burst as f64, now));
            *tokens = (*tokens + now.duration_since(*stamp).as_secs_f64() * per_second as f64)
                .min(burst as f64);
            *stamp = now;
            if *tokens < 1.0 {
                return Some(
                    Reply::text("Slow down")
                        .status(StatusCode::TOO_MANY_REQUESTS)
                        .header(header::RETRY_AFTER, HeaderValue::from_static("1")),
                );
            }
            *tokens -= 1.;
            None
        })
    }

    pub fn websocket<F, Fut>(mut self, path: &str, on_open: F) -> Self
    where
        F: Fn(WebSocket) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + 'static,
    {
        self.upgrades = true;
        let handler = Arc::new(on_open);
        let slots = Arc::new(tokio::sync::Semaphore::new(512));
        self.get(path, move |req| {
            let fail = || Reply::text("WebSocket upgrade required").status(StatusCode::BAD_REQUEST);
            if req.head.version != http::Version::HTTP_11 || !req.body.is_empty() {
                return fail();
            }
            let mut handshake = http::Request::new(());
            *handshake.headers_mut() = req.head.headers.clone();
            let Ok(mut response) =
                create_response_with_body(&handshake, || Payload::Data(Bytes::new()))
            else {
                return fail();
            };
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                return Reply::text("Busy").status(StatusCode::SERVICE_UNAVAILABLE);
            };
            let callback = handler.clone();
            let upgrade = Upgrade(Box::new(move |on| {
                tokio::task::spawn_local(async move {
                    let _slot = slot;
                    if let Ok(io) = on.await {
                        let cfg = WebSocketConfig::default()
                            .max_message_size(Some(1 << 20))
                            .max_frame_size(Some(1 << 20));
                        let socket = WebSocketStream::from_raw_socket(
                            TokioIo::new(io),
                            Role::Server,
                            Some(cfg),
                        )
                        .await;
                        let _ =
                            tokio::time::timeout(Duration::from_secs(600), callback(socket)).await;
                    }
                });
            }));
            response.extensions_mut().insert(Arc::new(upgrade));
            Reply(response)
        })
    }
    pub(crate) async fn execute(&self, head: &mut Parts, body: &Bytes, peer: SocketAddr) -> Reply {
        let start = self.metrics.as_ref().map(|_| Instant::now());
        let mut res = self.dispatch(head, body, peer).await;
        if self.upgrades
            && res.0.status() == StatusCode::SWITCHING_PROTOCOLS
            && let Some(up) = res.0.extensions_mut().remove::<Arc<Upgrade>>()
        {
            if let (Ok(up), Some(on)) = (
                Arc::try_unwrap(up),
                head.extensions.remove::<hyper::upgrade::OnUpgrade>(),
            ) {
                (up.0)(on);
            } else {
                return Reply::text("Upgrade unavailable").status(StatusCode::BAD_REQUEST);
            }
        }
        if self.gzip
            && res.0.status() == StatusCode::OK
            && !res.0.headers().contains_key(header::CONTENT_ENCODING)
            && matches!(res.0.body(),Payload::Data(b) if b.len()>=1024)
        {
            res.0
                .headers_mut()
                .append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
            if accepts_gzip(&head.headers) {
                let Payload::Data(b) = res.0.body() else {
                    unreachable!()
                };
                let mut enc =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                if enc.write_all(b).is_ok()
                    && let Ok(v) = enc.finish()
                    && v.len() < b.len()
                {
                    *res.0.body_mut() = Payload::Data(v.into());
                    res.0
                        .headers_mut()
                        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
                    res.0.headers_mut().remove(header::ETAG);
                }
            }
        }
        if let (Some(m), Some(start)) = (&self.metrics, start) {
            m.requests.fetch_add(1, Relaxed);
            if res.0.status().as_u16() >= 400 {
                m.errors.fetch_add(1, Relaxed);
            }
            m.total_us
                .fetch_add(start.elapsed().as_micros() as u64, Relaxed);
        }
        res
    }
}
fn accepts_gzip(h: &http::HeaderMap) -> bool {
    h.get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .any(|v| {
            let mut parts = v.split(';');
            parts.next().unwrap().trim().eq_ignore_ascii_case("gzip")
                && parts.all(|p| {
                    p.trim()
                        .strip_prefix("q=")
                        .and_then(|q| q.parse::<f32>().ok())
                        .is_some_and(|x| x > 0. && x <= 1.)
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn peer_budgets_are_separate() {
        let app = App::new().rate_limit(1, 1);
        let (head, _) = http::Request::new(()).into_parts();
        let a = "127.0.0.1:4000".parse().unwrap();
        assert!(app.guards_for(&head, a).is_none());
        assert_eq!(app.guards_for(&head, a).unwrap().0.status(), 429);
        assert!(
            app.guards_for(&head, "127.0.0.2:4000".parse().unwrap())
                .is_none()
        );
    }
}
