//! A sharded, buffered multi-protocol server for small APIs.
#![forbid(unsafe_code)]
mod proxy;
mod secure;
pub use proxy::Proxy;
pub use secure::TlsConfig;
mod server;
pub use bytes::Bytes;
pub use http::{self, Method, StatusCode};
use http::{HeaderValue, header, request::Parts};
mod features;
use features::Payload;
pub use features::{Message, Metrics, WebSocket};
use serde::{Deserialize, Serialize};
pub use server::Server;
use std::{future::Future, net::SocketAddr, ops::AsyncFn, pin::Pin};

/// Views into one request. Captures borrow the URI, including percent escapes.
pub struct Request<'a> {
    pub head: &'a Parts,
    pub body: &'a Bytes,
    pub peer: SocketAddr,
    params: matchit::Params<'a, 'a>,
}
impl<'a> Request<'a> {
    pub fn param(&self, key: &str) -> Option<&'a str> {
        self.params.get(key)
    }
    pub fn query(&self, key: &str) -> Option<std::borrow::Cow<'a, str>> {
        form_urlencoded::parse(self.head.uri.query()?.as_bytes())
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
    pub fn json<T: Deserialize<'a>>(&self) -> serde_json::Result<T> {
        serde_json::from_slice(self.body)
    }
}

/// Framing headers are managed by the server.
pub struct Reply(http::Response<Payload>);
impl Reply {
    pub fn new(content_type: &'static str, body: impl Into<Bytes>) -> Self {
        let mut res = http::Response::new(Payload::Data(body.into()));
        res.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        Self(res)
    }
    pub fn text(body: impl Into<Bytes>) -> Self {
        Self::new("text/plain; charset=utf-8", body)
    }
    pub fn json(value: impl Serialize) -> Self {
        match serde_json::to_vec(&value) {
            Ok(body) => Self::new("application/json", body),
            Err(_) => Self::text("Serialization failed").status(StatusCode::INTERNAL_SERVER_ERROR),
        }
    }
    pub fn status(mut self, status: StatusCode) -> Self {
        *self.0.status_mut() = status;
        self
    }
    pub fn header(mut self, key: http::HeaderName, value: HeaderValue) -> Self {
        assert!(
            !matches!(
                key,
                header::CONTENT_LENGTH
                    | header::TRANSFER_ENCODING
                    | header::CONNECTION
                    | header::UPGRADE
                    | header::TRAILER
            ),
            "reserved response header"
        );
        self.0.headers_mut().append(key, value);
        self
    }
}
impl From<&'static str> for Reply {
    fn from(s: &'static str) -> Self {
        Self::text(s)
    }
}
impl From<String> for Reply {
    fn from(s: String) -> Self {
        Self::text(s)
    }
}

type Pending<'a> = Pin<Box<dyn Future<Output = Reply> + 'a>>;
type Handler = dyn for<'a> Fn(Request<'a>) -> Pending<'a> + Send + Sync;
type Fast = dyn Fn(Request<'_>) -> Reply + Send + Sync;
enum Action {
    Inline(Box<Fast>),
    Async(Box<Handler>),
}
struct Endpoint {
    actions: Vec<(Method, Action)>,
    allow: HeaderValue,
}
type Guard = dyn Fn(&Parts, SocketAddr) -> Option<Reply> + Send + Sync;
#[derive(Default)]
pub struct App {
    alt_port: u16,
    secure: Option<secure::Secure>,
    metrics: Option<std::sync::Arc<Metrics>>,
    gzip: bool,
    upgrades: bool,
    routes: matchit::Router<Endpoint>,
    guards: Vec<Box<Guard>>,
}
impl App {
    pub(crate) fn guards_for(&self, head: &Parts, peer: SocketAddr) -> Option<Reply> {
        self.guards.iter().find_map(|check| check(head, peer))
    }
    pub fn new() -> Self {
        Self::default()
    }
    /// Global checks run in registration order. Return Some to reject a request.
    pub fn guard(
        mut self,
        f: impl Fn(&Parts, SocketAddr) -> Option<Reply> + Send + Sync + 'static,
    ) -> Self {
        self.guards.push(Box::new(f));
        self
    }
    fn add(mut self, method: Method, path: &str, action: Action) -> Self {
        assert!(path.starts_with('/') && method != Method::CONNECT);
        // Remove by exact pattern: a normal lookup may match a wildcard instead.
        let mut ep = self.routes.remove(path).unwrap_or_else(|| Endpoint {
            actions: Vec::new(),
            allow: HeaderValue::from_static(""),
        });
        assert!(
            !ep.actions.iter().any(|(m, _)| m == method),
            "duplicate route"
        );
        ep.actions.push((method, action));
        let mut methods: Vec<_> = ep.actions.iter().map(|(m, _)| m.as_str()).collect();
        if methods.contains(&"GET") && !methods.contains(&"HEAD") {
            methods.push("HEAD");
        }
        ep.allow = HeaderValue::from_str(&methods.join(", ")).unwrap();
        self.routes
            .insert(path, ep)
            .expect("invalid or conflicting route");
        self
    }
    /// Register a short synchronous handler. Invalid or duplicate routes panic at startup.
    pub fn route<R: Into<Reply>>(
        self,
        method: Method,
        path: &str,
        f: impl Fn(Request<'_>) -> R + Send + Sync + 'static,
    ) -> Self {
        self.add(
            method,
            path,
            Action::Inline(Box::new(move |req| f(req).into())),
        )
    }
    pub fn get<R: Into<Reply>>(
        self,
        path: &str,
        f: impl Fn(Request<'_>) -> R + Send + Sync + 'static,
    ) -> Self {
        self.route(Method::GET, path, f)
    }
    pub fn post<R: Into<Reply>>(
        self,
        path: &str,
        f: impl Fn(Request<'_>) -> R + Send + Sync + 'static,
    ) -> Self {
        self.route(Method::POST, path, f)
    }
    /// The future may borrow captures and body data across await points.
    pub fn route_async<F>(self, method: Method, path: &str, f: F) -> Self
    where
        F: for<'a> AsyncFn(Request<'a>) -> Reply + Send + Sync + 'static,
    {
        let f = std::sync::Arc::new(f);
        self.add(
            method,
            path,
            Action::Async(Box::new(move |req| {
                let f = f.clone();
                Box::pin(async move { f(req).await })
            })),
        )
    }
    async fn dispatch(&self, head: &Parts, body: &Bytes, peer: SocketAddr) -> Reply {
        let Ok(found) = self.routes.at(head.uri.path()) else {
            return Reply::text("Not found").status(StatusCode::NOT_FOUND);
        };
        let ep = found.value;
        let action = ep
            .actions
            .iter()
            .find(|(m, _)| m == head.method)
            .or_else(|| {
                if head.method == Method::HEAD {
                    ep.actions.iter().find(|(m, _)| *m == Method::GET)
                } else {
                    None
                }
            });
        let Some((_, handler)) = action else {
            return Reply::text("Method not allowed")
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header(header::ALLOW, ep.allow.clone());
        };
        let req = Request {
            head,
            body,
            peer,
            params: found.params,
        };
        match handler {
            Action::Inline(f) => f(req),
            Action::Async(f) => f(req).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    async fn call(app: &App, method: Method, path: &str) -> Bytes {
        let (head, _) = http::Request::builder()
            .method(method)
            .uri(path)
            .body(())
            .unwrap()
            .into_parts();
        app.dispatch(&head, &Bytes::new(), "127.0.0.1:3000".parse().unwrap())
            .await
            .0
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn static_and_dynamic_routes_share_methods() {
        let app = App::new()
            .get("/item/{id}", |r| r.param("id").unwrap().to_owned())
            .get("/item/latest", |_| "new")
            .post("/item/{id}", |_| "posted")
            .post("/item/latest", |_| "published");
        assert_eq!(call(&app, Method::GET, "/item/123").await, "123");
        assert_eq!(call(&app, Method::POST, "/item/123").await, "posted");
        assert_eq!(call(&app, Method::GET, "/item/latest").await, "new");
        assert_eq!(call(&app, Method::POST, "/item/latest").await, "published");
    }

    #[test]
    #[should_panic(expected = "duplicate route")]
    fn duplicate_route_is_an_error() {
        App::new()
            .get("/a/{id}", |_| "first")
            .get("/a/{id}", |_| "second");
    }

    #[test]
    #[should_panic(expected = "reserved response header")]
    fn handlers_cannot_set_framing() {
        Reply::text("ok").header(header::CONTENT_LENGTH, HeaderValue::from_static("8"));
    }
}
