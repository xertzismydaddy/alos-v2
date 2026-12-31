use bytes::Buf;
use futures_util::{SinkExt, StreamExt};
use std::{
    io::{BufRead, BufReader},
    net::SocketAddr,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio_rustls::rustls::{
    self,
    pki_types::{CertificateDer, pem::PemObject},
};
use tokio_tungstenite::tungstenite::Message;

struct Demo(Child, SocketAddr);
impl Drop for Demo {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn start(command: &mut Command) -> Demo {
    let mut child = command
        .arg("127.0.0.1:0")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut s = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut s)
        .unwrap();
    let addr = s
        .split_once("://")
        .unwrap_or_else(|| panic!("{s}"))
        .1
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    Demo(child, addr)
}
fn demo() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_alos-v2"));
    c.env_remove("AK_CERT")
        .env_remove("AK_CLIENT_CA")
        .env_remove("AK_TLS13_ONLY")
        .env_remove("AK_KEY")
        .env_remove("AK_BACKENDS");
    c
}
#[tokio::test(flavor = "current_thread")]
async fn websocket() {
    let app = start(&mut demo());
    tokio::time::timeout(Duration::from_secs(5), async {
        let stream = tokio::net::TcpStream::connect(app.1).await.unwrap();
        let (mut ws, resp) = tokio_tungstenite::client_async(format!("ws://{}/ws", app.1), stream)
            .await
            .unwrap();
        assert_eq!(resp.status(), 101);
        let msg = Message::text("testing");
        ws.send(msg.clone()).await.unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap(), msg);
        ws.close(None).await.unwrap();
    })
    .await
    .unwrap();
}
#[test]
fn proxy_balances() {
    use std::io::{Read, Write};
    let mut listeners = vec![];
    for name in ["one", "two"] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listeners.push(listener.local_addr().unwrap().to_string());
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&s);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                if reader.read_line(&mut headers).unwrap() == 0 {
                    return;
                }
            }
            assert!(headers.starts_with("GET /proxy/item?x=4 "));
            assert!(!headers.to_lowercase().contains("authorization:"));
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n{name}"
            )
            .unwrap();
        });
    }
    let app = start(demo().env("AK_BACKENDS", listeners.join(",")));
    for name in ["one", "two"] {
        let mut s = std::net::TcpStream::connect(app.1).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        s.write_all(b"GET /proxy/item?x=4 HTTP/1.1\r\nHost: localhost\r\nAuthorization: example\r\nConnection: close\r\n\r\n").unwrap();
        let mut data = String::new();
        s.read_to_string(&mut data).unwrap();
        assert!(data.ends_with(name), "{data}");
    }
}
#[tokio::test(flavor = "current_thread")]
#[ignore = "requires temporary test certificate, HTTP/2 curl and AK_TEST_CERT, AK_TEST_KEY"]
async fn encrypted() {
    let cert = std::env::var("AK_TEST_CERT").unwrap();
    let key = std::env::var("AK_TEST_KEY").unwrap();
    let app = start(demo().env("AK_CERT", &cert).env("AK_KEY", key));
    for (flag, version) in [("--http1.1", "1.1"), ("--http2", "2")] {
        let output = Command::new("curl")
            .args([
                "--noproxy",
                "*",
                "--max-time",
                "4",
                "--cacert",
                &cert,
                flag,
                "-fsS",
                "-w",
                "%{http_version}",
                &format!("https://{}/health", app.1),
            ])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("{{\"ok\":true}}{version}"),
            "{:?}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    tokio::time::timeout(Duration::from_secs(6), async {
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_file(cert).unwrap())
            .unwrap();
        #[allow(deprecated)]
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap();
        let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(crypto)));
        let conn = endpoint.connect(app.1, "localhost").unwrap().await.unwrap();
        let (mut driver, mut send) = h3::client::new(h3_quinn::Connection::new(conn))
            .await
            .unwrap();
        tokio::spawn(async move {
            driver.wait_idle().await;
        });
        let request = http::Request::builder()
            .uri(format!("https://{}/health", app.1))
            .body(())
            .unwrap();
        let mut stream = send.send_request(request).await.unwrap();
        stream.finish().await.unwrap();
        assert_eq!(stream.recv_response().await.unwrap().status(), 200);
        let mut output = Vec::new();
        while let Some(mut b) = stream.recv_data().await.unwrap() {
            output.extend_from_slice(&b.copy_to_bytes(b.remaining()))
        }
        assert_eq!(&output, br#"{"ok":true}"#);
    })
    .await
    .unwrap();
}
#[test]
fn incomplete_tls_configuration_is_rejected() {
    let status = demo()
        .env("AK_CERT", "unused.pem")
        .arg("127.0.0.1:0")
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
}
