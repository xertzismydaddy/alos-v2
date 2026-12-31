use super::*;
use bytes::{Buf, BytesMut};
use http_body_util::BodyExt;
use std::{io, net::UdpSocket, path::Path, sync::Arc, time::Duration};
use tokio::time::timeout;
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        self,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
};

use std::{path::PathBuf, sync::RwLock};

/// TLS files are reread on SIGHUP on Unix. A client CA enables mandatory mTLS.
#[derive(Clone)]
pub struct TlsConfig {
    cert: PathBuf,
    key: PathBuf,
    client_ca: Option<PathBuf>,
    only_tls13: bool,
}
impl TlsConfig {
    pub fn new(cert: impl AsRef<Path>, key: impl AsRef<Path>) -> Self {
        Self {
            cert: cert.as_ref().into(),
            key: key.as_ref().into(),
            client_ca: None,
            only_tls13: false,
        }
    }
    pub fn require_client_ca(mut self, ca: impl AsRef<Path>) -> Self {
        self.client_ca = Some(ca.as_ref().into());
        self
    }
    pub fn tls13_only(mut self) -> Self {
        self.only_tls13 = true;
        self
    }
    fn load(&self) -> io::Result<Credentials> {
        let certs = CertificateDer::pem_file_iter(&self.cert)
            .map_err(io::Error::other)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other)?;
        let key = PrivateKeyDer::from_pem_file(&self.key).map_err(io::Error::other)?;
        // Quinn and Tokio share ring, which lacks post-quantum key exchange.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let versions = if self.only_tls13 {
            &[&rustls::version::TLS13][..]
        } else {
            rustls::DEFAULT_VERSIONS
        };
        let base = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(versions)
            .map_err(io::Error::other)?;
        let verified = if let Some(ca) = &self.client_ca {
            let mut roots = rustls::RootCertStore::empty();
            for der in CertificateDer::pem_file_iter(ca).map_err(io::Error::other)? {
                roots
                    .add(der.map_err(io::Error::other)?)
                    .map_err(io::Error::other)?;
            }
            let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                Arc::new(roots),
                provider,
            )
            .build()
            .map_err(io::Error::other)?;
            base.with_client_cert_verifier(verifier)
        } else {
            base.with_no_client_auth()
        };
        let mut tls = verified
            .with_single_cert(certs, key)
            .map_err(io::Error::other)?;
        tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        // Shared across TCP workers, separate from QUIC and replaced on reload.
        tls.session_storage = rustls::server::ServerSessionMemoryCache::new(4096);
        tls.max_early_data_size = 0;
        let acceptor = TlsAcceptor::from(Arc::new(tls.clone()));
        tls.session_storage = rustls::server::ServerSessionMemoryCache::new(1024);
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let crypto =
            quinn::crypto::rustls::QuicServerConfig::try_from(tls).map_err(io::Error::other)?;
        let mut quic = quinn::ServerConfig::with_crypto(Arc::new(crypto));
        let mut transport = quinn::TransportConfig::default();
        transport
            .max_concurrent_bidi_streams(64u32.into())
            .max_concurrent_uni_streams(8u32.into());
        quic.transport_config(Arc::new(transport));
        Ok(Credentials { acceptor, quic })
    }
}
struct Credentials {
    acceptor: TlsAcceptor,
    quic: quinn::ServerConfig,
}
pub(crate) struct Secure {
    #[cfg(unix)]
    config: TlsConfig,
    active: RwLock<Credentials>,
}
impl Secure {
    pub(crate) fn acceptor(&self) -> TlsAcceptor {
        self.active.read().unwrap().acceptor.clone()
    }
    #[cfg(unix)]
    async fn reload(&self, ep: &quinn::Endpoint) {
        let files = self.config.clone();
        match tokio::task::spawn_blocking(move || files.load()).await {
            Ok(Ok(next)) => {
                let mut current = self.active.write().unwrap();
                ep.set_server_config(Some(next.quic.clone()));
                *current = next;
                eprintln!("Reloaded TLS configuration");
            }
            _ => eprintln!("TLS reload failed, keeping previous credentials"),
        }
    }
}
impl Server {
    pub fn run_tls(
        self,
        addr: SocketAddr,
        app: App,
        cert: impl AsRef<Path>,
        key: impl AsRef<Path>,
    ) -> io::Result<()> {
        self.run_secure(addr, app, TlsConfig::new(cert, key))
    }
    pub fn run_secure(self, addr: SocketAddr, mut app: App, config: TlsConfig) -> io::Result<()> {
        let active = RwLock::new(config.load()?);
        app.secure = Some(Secure {
            #[cfg(unix)]
            config,
            active,
        });
        self.run(addr, app)
    }
}
pub(crate) async fn serve_udp(
    socket: UdpSocket,
    app: Arc<App>,
    config: Server,
    mut stop: tokio::sync::watch::Receiver<bool>,
) -> io::Result<()> {
    let endpoint = quinn::Endpoint::new(
        Default::default(),
        Some(
            app.secure
                .as_ref()
                .unwrap()
                .active
                .read()
                .unwrap()
                .quic
                .clone(),
        ),
        socket,
        Arc::new(quinn::TokioRuntime),
    )?;
    #[cfg(unix)]
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    let mut connections = tokio::task::JoinSet::new();
    loop {
        #[cfg(unix)]
        let reload = sighup.recv();
        #[cfg(not(unix))]
        let reload = std::future::pending::<()>();
        tokio::select! {
            _=reload=>{
                #[cfg(unix)]
                app.secure.as_ref().unwrap().reload(&endpoint).await;
            }
            _=stop.changed()=>break,
            Some(_)=connections.join_next(),if !connections.is_empty()=>{},
            incoming=endpoint.accept()=>{
                let Some(incoming)=incoming else{break};
                if connections.len()>=config.connections_per_worker{incoming.refuse();continue}
                let app=app.clone();
                connections.spawn_local(async move{
                    let Ok(Ok(conn))=timeout(config.request_timeout,incoming).await else{return};
                    let peer=conn.remote_address();
                    let mut builder=h3::server::builder();
                    builder.max_field_section_size(16384);
                    let Ok(mut server)=builder.build::<_,Bytes>(h3_quinn::Connection::new(conn)).await else{return};
                    let _=timeout(config.connection_lifetime,async{
                        let mut requests=tokio::task::JoinSet::new();
                        loop{
                            while requests.try_join_next().is_some(){}
                            if requests.len()>=64{requests.join_next().await;continue}
                            let Ok(Some(resolver))=server.accept().await else{break};
                            let app=app.clone();
                            requests.spawn_local(async move{
                                let _=timeout(config.request_timeout,async{
                                    let (req,mut stream)=resolver.resolve_request().await?;
                                    let (mut head,_)=req.into_parts();
                                    let reply=match app.guards_for(&head,peer){
                                        Some(reply)=>reply,
                                        None=>read_request(&app,&mut head,peer,&mut stream,config.body_limit).await?
                                    };
                                    let (parts,mut body)=reply.0.into_parts();
                                    stream.send_response(http::Response::from_parts(parts,())).await?;
                                    if head.method!=Method::HEAD{
                                        while let Some(Ok(frame))=body.frame().await{
                                            if let Ok(data)=frame.into_data(){stream.send_data(data).await?;}
                                        }
                                    }
                                    stream.finish().await
                                }).await;
                            });
                        }
                    }).await;
                });
            }
        }
    }
    endpoint.close(0u32.into(), b"shutdown");
    let _ = timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
    Ok(())
}
async fn read_request(
    app: &App,
    head: &mut Parts,
    peer: SocketAddr,
    stream: &mut h3::server::RequestStream<h3_quinn::BidiStream<Bytes>, Bytes>,
    limit: usize,
) -> Result<Reply, h3::error::StreamError> {
    let bad = || Reply::text("Invalid request").status(StatusCode::BAD_REQUEST);
    let too_large = || Reply::text("Payload too large").status(StatusCode::PAYLOAD_TOO_LARGE);
    if head.method == Method::CONNECT
        || !head.uri.path().starts_with('/')
        || head.headers.contains_key(header::TRANSFER_ENCODING)
        || head.headers.get_all(header::CONTENT_LENGTH).iter().count() > 1
    {
        return Ok(bad());
    }
    let size = match head.headers.get(header::CONTENT_LENGTH) {
        None => None,
        Some(h) => match h.to_str().ok().and_then(|v| v.parse::<usize>().ok()) {
            Some(n) if n > limit => return Ok(too_large()),
            Some(n) => Some(n),
            None => return Ok(bad()),
        },
    };
    let mut body = BytesMut::new();
    while let Some(mut chunk) = stream.recv_data().await? {
        if chunk.remaining() > limit - body.len() {
            return Ok(too_large());
        }
        while chunk.has_remaining() {
            let part = chunk.chunk();
            let len = part.len();
            body.extend_from_slice(part);
            chunk.advance(len);
        }
    }
    if size.is_some_and(|n| n != body.len()) {
        return Ok(bad());
    }
    Ok(app.execute(head, &body.freeze(), peer).await)
}
