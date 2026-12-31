//! Fixed-origin, buffered HTTP gateway for small API responses.
use super::*;
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering::Relaxed},
};

#[derive(Clone)]
pub struct Proxy {
    client: Client<HttpConnector, Full<Bytes>>,
    targets: Arc<[SocketAddr]>,
    cursor: Arc<AtomicUsize>,
    limit: usize,
}
impl Proxy {
    /// Requests are round-robin across a fixed list. Only allowlisted headers pass through.
    pub fn new(targets: Vec<SocketAddr>, response_limit: usize) -> Self {
        assert!(!targets.is_empty() && response_limit > 0);
        Self {
            client: Client::builder(TokioExecutor::new())
                .pool_idle_timeout(std::time::Duration::from_secs(15))
                .build_http(),
            targets: targets.into(),
            cursor: Arc::new(AtomicUsize::new(0)),
            limit: response_limit,
        }
    }
    pub async fn forward(&self, req: Request<'_>) -> Reply {
        let target = self.targets[self.cursor.fetch_add(1, Relaxed) % self.targets.len()];
        let path = req.head.uri.path_and_query().unwrap().clone();
        let uri = http::Uri::builder()
            .scheme("http")
            .authority(target.to_string())
            .path_and_query(path)
            .build()
            .unwrap();
        let mut request = http::Request::builder()
            .method(req.head.method.clone())
            .uri(uri);
        for k in [
            header::ACCEPT,
            header::CONTENT_TYPE,
            header::IF_NONE_MATCH,
            header::ACCEPT_LANGUAGE,
        ] {
            if let Some(v) = req.head.headers.get(&k) {
                request = request.header(k, v);
            }
        }
        let failure = || Reply::text("Upstream error").status(StatusCode::BAD_GATEWAY);
        let Ok(upstream) = self
            .client
            .request(request.body(Full::new(req.body.clone())).unwrap())
            .await
        else {
            return failure();
        };
        let (head, body) = upstream.into_parts();
        if head.status.is_informational() || head.headers.contains_key(header::CONTENT_ENCODING) {
            return failure();
        }
        let Ok(data) = Limited::new(body, self.limit).collect().await else {
            return failure();
        };
        let mut res = Reply::new("application/octet-stream", data.to_bytes()).status(head.status);
        for key in [
            header::CONTENT_TYPE,
            header::ETAG,
            header::CACHE_CONTROL,
            header::LAST_MODIFIED,
        ] {
            if let Some(v) = head.headers.get(&key) {
                res.0.headers_mut().insert(key, v.clone());
            }
        }
        res
    }
}
