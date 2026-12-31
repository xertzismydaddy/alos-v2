use super::*;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use hyper::{
    body::{Body, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use socket2::{Domain, Socket, Type};
use std::{convert::Infallible, io, net::TcpListener, sync::Arc, thread, time::Duration};
use tokio::{
    sync::watch,
    task::{JoinSet, LocalSet},
    time::timeout,
};

#[derive(Clone, Copy)]
pub struct Server {
    pub workers: usize,
    pub pin_workers: bool,
    pub connections_per_worker: usize,
    pub body_limit: usize,
    pub request_timeout: Duration,
    pub drain_timeout: Duration,
    pub connection_lifetime: Duration,
}
impl Default for Server {
    fn default() -> Self {
        Self {
            workers: thread::available_parallelism().map_or(1, usize::from),
            connections_per_worker: 512,
            pin_workers: false,
            body_limit: 1 << 20,
            request_timeout: Duration::from_secs(10),
            drain_timeout: Duration::from_secs(5),
            connection_lifetime: Duration::from_secs(600),
        }
    }
}
fn reject(status: StatusCode) -> Reply {
    let mut reply = Reply::text(status.canonical_reason().unwrap_or("Error")).status(status);
    reply
        .0
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    reply
}
async fn respond(
    app: &App,
    req: http::Request<Incoming>,
    peer: SocketAddr,
    config: Server,
) -> Reply {
    let (mut head, body) = req.into_parts();
    let headers = &head.headers;
    // Check duplicate fields and syntax without allocating a second copy of
    // simple host names. Let http's authority parser handle ports and IPv6.
    let mut hosts = headers.get_all(header::HOST).iter();
    let invalid_host = match hosts.next() {
        None => head.version == http::Version::HTTP_11,
        Some(host) => {
            let h = host.as_bytes();
            hosts.next().is_some()
                || h.is_empty()
                || h.contains(&b'@')
                || (!h
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
                    && !host
                        .to_str()
                        .is_ok_and(|v| v.parse::<http::uri::Authority>().is_ok()))
        }
    };
    let mut transfer = headers.get_all(header::TRANSFER_ENCODING).iter();
    if invalid_host
        || (head.version != http::Version::HTTP_2 && head.uri.authority().is_some())
        || head.method == Method::CONNECT
        || !head.uri.path().starts_with('/')
        || headers
            .get_all(header::CONTENT_LENGTH)
            .iter()
            .nth(1)
            .is_some()
        || transfer.next().is_some_and(|v| {
            !v.as_bytes().eq_ignore_ascii_case(b"chunked")
                || transfer.next().is_some()
                || headers.contains_key(header::CONTENT_LENGTH)
        })
    {
        return reject(StatusCode::BAD_REQUEST);
    }
    if body.size_hint().lower() > config.body_limit as u64 {
        return reject(StatusCode::PAYLOAD_TOO_LARGE);
    }
    for check in &app.guards {
        if let Some(mut reply) = check(&head, peer) {
            if !body.is_end_stream() {
                reply
                    .0
                    .headers_mut()
                    .insert(header::CONNECTION, HeaderValue::from_static("close"));
            }
            return reply;
        }
    }
    let data = if body.is_end_stream() {
        Bytes::new()
    } else {
        match Limited::new(body, config.body_limit).collect().await {
            Ok(data) => data.to_bytes(),
            Err(e) if e.is::<LengthLimitError>() => return reject(StatusCode::PAYLOAD_TOO_LARGE),
            Err(_) => return reject(StatusCode::BAD_REQUEST),
        }
    };
    if app.metrics.is_none() && !app.gzip && !app.upgrades {
        app.dispatch(&head, &data, peer).await
    } else {
        app.execute(&mut head, &data, peer).await
    }
}

impl Server {
    /// Blocks until Ctrl+C, SIGTERM, or a listener failure. Call outside Tokio.
    pub fn run(self, mut addr: SocketAddr, mut app: App) -> io::Result<()> {
        if self.workers == 0 || self.connections_per_worker == 0 || self.workers > 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid worker or connection count",
            ));
        }
        let mut sockets = Vec::new();
        for index in 0..self.workers {
            // Windows and other platforms share one listening socket across workers.
            #[cfg(not(target_os = "linux"))]
            if index > 0 {
                let listener: &TcpListener = &sockets[0];
                sockets.push(listener.try_clone()?);
                continue;
            }
            #[cfg(target_os = "linux")]
            let _ = index;
            let socket = Socket::new(Domain::for_address(addr), Type::STREAM, None)?;
            #[cfg(unix)]
            socket.set_reuse_address(true)?;
            #[cfg(target_os = "linux")]
            if self.workers > 1 {
                socket.set_reuse_port(true)?;
            }
            socket.set_nonblocking(true)?;
            socket.bind(&addr.into())?;
            socket.listen(4096)?;
            let listener: TcpListener = socket.into();
            addr = listener.local_addr()?;
            sockets.push(listener);
        }
        app.alt_port = addr.port();
        let scheme = if app.secure.is_some() {
            "https"
        } else {
            "http"
        };
        let mut udp = if app.secure.is_some() {
            Some(std::net::UdpSocket::bind(addr)?)
        } else {
            None
        };
        let app = Arc::new(app);
        let (stop, _) = watch::channel(false);
        let mut threads = Vec::new();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let cores = if self.pin_workers {
            core_affinity::get_core_ids().unwrap_or_default()
        } else {
            Vec::new()
        };
        let (done, mut exited) = tokio::sync::mpsc::unbounded_channel();
        for (id, socket) in sockets.into_iter().enumerate() {
            let app = app.clone();
            let shutdown = stop.subscribe();
            let signal = done.clone();
            let udp = udp.take();
            let core = cores.get(id).copied();
            let spawn = thread::Builder::new()
                .name(format!("ak-{id}"))
                .spawn(move || {
                    struct Notify(tokio::sync::mpsc::UnboundedSender<()>);
                    impl Drop for Notify {
                        fn drop(&mut self) {
                            let _ = self.0.send(());
                        }
                    }
                    let _signal = Notify(signal);
                    if let Some(cpu) = core {
                        core_affinity::set_for_current(cpu);
                    }
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .event_interval(128)
                        .enable_all()
                        .build()?;
                    LocalSet::new().block_on(&rt, async move {
                        if let Some(udp) = udp {
                            tokio::try_join!(
                                self.worker(socket, app.clone(), shutdown.clone()),
                                secure::serve_udp(udp, app, self, shutdown)
                            )?;
                            Ok(())
                        } else {
                            self.worker(socket, app, shutdown).await
                        }
                    })
                });
            match spawn {
                Ok(t) => threads.push(t),
                Err(e) => {
                    stop.send_replace(true);
                    return Err(e);
                }
            }
        }
        drop(done);
        eprintln!(
            "Alos V2 listening on {scheme}://{addr} ({} workers)",
            self.workers
        );
        // Signal first exit, including panics, through the worker lifetime guard.
        let result = rt.block_on(async {
            #[cfg(unix)]
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
            #[cfg(unix)]
            let terminate = term.recv();
            #[cfg(not(unix))]
            let terminate = std::future::pending::<()>();
            tokio::select! {
                result=tokio::signal::ctrl_c()=>result,
                _=terminate=>Ok(()),
                _=exited.recv()=>Ok(())
            }
        });
        stop.send_replace(true);
        let mut result = result;
        for t in threads {
            if let Err(e) = t
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("worker panicked")))
            {
                result = Err(e)
            }
        }
        result
    }
    async fn worker(
        self,
        socket: TcpListener,
        app: Arc<App>,
        mut stop: watch::Receiver<bool>,
    ) -> io::Result<()> {
        let listener = tokio::net::TcpListener::from_std(socket)?;
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _=stop.changed()=>break,
                Some(_)=tasks.join_next(),if !tasks.is_empty()=>{},
                result=listener.accept(),if tasks.len()<self.connections_per_worker=>{
                    let (stream,peer)=match result{
                        Ok(pair)=>pair,
                        Err(e) if matches!(e.kind(),io::ErrorKind::ConnectionAborted|io::ErrorKind::ConnectionReset|io::ErrorKind::Interrupted)=>continue,
                        Err(e)=>return Err(e)
                    };
                    if stream.set_nodelay(true).is_err(){continue}
                    tasks.spawn_local(self.connection(stream, peer, app.clone(), stop.clone()));
                }
            }
        }
        drop(listener);
        let _ = timeout(self.drain_timeout, async {
            while tasks.join_next().await.is_some() {}
        })
        .await;
        Ok(())
    }

    async fn connection(
        self,
        stream: tokio::net::TcpStream,
        peer: SocketAddr,
        app: Arc<App>,
        drain: watch::Receiver<bool>,
    ) {
        if let Some(tls) = &app.secure {
            let Ok(Ok(io)) = timeout(self.request_timeout, tls.acceptor().accept(stream)).await
            else {
                return;
            };
            let h2 = io.get_ref().1.alpn_protocol() == Some(b"h2");
            self.serve(io, peer, app, drain, h2).await;
        } else {
            self.serve(stream, peer, app, drain, false).await;
        }
    }
    async fn serve<T>(
        self,
        stream: T,
        peer: SocketAddr,
        app: Arc<App>,
        mut drain: watch::Receiver<bool>,
        h2: bool,
    ) where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let alt = if app.secure.is_some() {
            Some(HeaderValue::from_str(&format!("h3=\":{}\"; ma=300", app.alt_port)).unwrap())
        } else {
            None
        };
        let advertised = std::rc::Rc::new(std::cell::Cell::new(false));
        let allow_upgrade = app.upgrades;
        let app_is_plaintext = app.secure.is_none();
        let app = std::rc::Rc::new(app);
        let service = service_fn(move |req| {
            let app = app.clone();
            let alt = if !advertised.replace(true) {
                alt.clone()
            } else {
                None
            };
            async move {
                let response = respond(&app, req, peer, self);
                tokio::pin!(response);
                // Arm a timer only for a body or handler that actually suspends.
                let mut reply = match futures_util::poll!(response.as_mut()) {
                    std::task::Poll::Ready(r) => r,
                    std::task::Poll::Pending => timeout(self.request_timeout, response)
                        .await
                        .unwrap_or_else(|_| reject(StatusCode::REQUEST_TIMEOUT)),
                };
                if h2 {
                    reply.0.headers_mut().remove(header::CONNECTION);
                }
                if let Some(alt) = alt {
                    reply.0.headers_mut().insert(header::ALT_SVC, alt);
                }
                Ok::<_, Infallible>(reply.0)
            }
        });
        macro_rules! drive {
            ($conn:expr) => {{
                let conn = $conn;
                tokio::pin!(conn);
                tokio::select! {
                    _ = &mut conn => return,
                    _ = drain.changed() => {},
                    _ = tokio::time::sleep(self.connection_lifetime) => {}
                }
                conn.as_mut().graceful_shutdown();
                let _ = timeout(self.drain_timeout, conn).await;
            }};
        }
        if h2 {
            let batch = StreamBatch::default();
            let mut builder = hyper::server::conn::http2::Builder::new(batch.clone());
            builder
                .timer(TokioTimer::new())
                .max_concurrent_streams(128)
                .initial_stream_window_size(128 * 1024)
                .initial_connection_window_size(1024 * 1024)
                .max_send_buf_size(128 * 1024)
                .max_header_list_size(16384)
                .keep_alive_interval(Duration::from_secs(30))
                .keep_alive_timeout(self.request_timeout);
            // Process ready streams together after Hyper has read one batch of frames.
            // Flush the resulting replies together before sleeping on the socket.
            let conn = builder.serve_connection(TokioIo::new(stream), service);
            tokio::pin!(conn);
            let drive = std::future::poll_fn(|cx| {
                let r = conn.as_mut().poll(cx);
                if batch.run(cx) && r.is_pending() {
                    let next = conn.as_mut().poll(cx);
                    batch.run(cx);
                    next
                } else { r }
            });
            tokio::select! {
                _=drive=>return,
                _=drain.changed()=>{},
                _=tokio::time::sleep(self.connection_lifetime)=>{}
            }
            conn.as_mut().graceful_shutdown();
            let _ = timeout(
                self.drain_timeout,
                std::future::poll_fn(|cx| {
                    let r = conn.as_mut().poll(cx);
                    batch.run(cx);
                    r
                }),
            )
            .await;
        } else {
            let conn = http1::Builder::new()
                .timer(TokioTimer::new())
                .max_header_size(16384)
                .max_buf_size(65536)
                .header_read_timeout(self.request_timeout)
                .writev(app_is_plaintext)
                .serve_connection(TokioIo::new(stream), service);
            if allow_upgrade {
                drive!(conn.with_upgrades());
            } else {
                drive!(conn);
            }
        }
    }
}

type StreamTask = Pin<Box<dyn Future<Output = ()>>>;
#[derive(Default, Clone)]
struct StreamBatch(std::rc::Rc<std::cell::RefCell<Vec<StreamTask>>>);
impl<F: Future<Output = ()> + 'static> hyper::rt::Executor<F> for StreamBatch {
    fn execute(&self, f: F) {
        self.0.borrow_mut().push(Box::pin(f));
    }
}
impl StreamBatch {
    fn run(&self, cx: &mut std::task::Context<'_>) -> bool {
        let mut tasks = self.0.take();
        let had_tasks = !tasks.is_empty();
        for mut task in tasks.drain(..) {
            // A pending body, asynchronous handler or flow-controlled stream
            // needs its own wakeup. Isolate handler panics to their own stream.
            let poll =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task.as_mut().poll(cx)));
            if matches!(poll, Ok(std::task::Poll::Pending)) {
                tokio::task::spawn_local(task);
            }
        }
        if self.0.borrow().is_empty() {
            self.0.replace(tasks);
        } else {
            cx.waker().wake_by_ref();
        }
        had_tasks
    }
}
