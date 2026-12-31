use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    process::{Child, Command, Stdio},
    time::Duration,
};
struct Live(Child, SocketAddr);
impl Drop for Live {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Live {
    fn start() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_alos-v2"))
            .env_remove("AK_CERT")
            .env_remove("AK_KEY")
            .env_remove("AK_TLS13_ONLY")
            .env_remove("AK_CLIENT_CA")
            .env_remove("AK_BACKENDS")
            .arg("127.0.0.1:0")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let addr = line
            .split("http://")
            .nth(1)
            .unwrap_or_else(|| panic!("{line}"))
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        Self(child, addr)
    }
    fn send(&self, s: &str) -> String {
        let mut stream = TcpStream::connect_timeout(&self.1, Duration::from_secs(2)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(s.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }
    fn request(&self, first: &str, rest: &str) -> String {
        self.send(&format!(
            "{first} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{rest}\r\n"
        ))
    }
}
#[test]
fn routing_and_query() {
    let app = Live::start();
    let result = app.request("GET /users/43?name=Win+%26+Go", "");
    assert!(
        result.ends_with(r#"{"id":"43","name":"Win & Go"}"#),
        "{result}"
    );
    assert!(app.request("GET /missing", "").starts_with("HTTP/1.1 404"));
    assert!(app.request("GET /async/borrowed", "").ends_with("borrowed"));
    assert!(
        app.request(&format!("GET /{}", "a".repeat(2050)), "")
            .starts_with("HTTP/1.1 414")
    );
}
#[test]
fn head_and_method_negotiation() {
    let app = Live::start();
    let head = app.request("HEAD /", "");
    assert!(head.starts_with("HTTP/1.1 200") && head.ends_with("\r\n\r\n"));
    let method = app.request("DELETE /", "");
    assert!(
        method.starts_with("HTTP/1.1 405") && method.contains("allow: GET, HEAD"),
        "{method}"
    );
}
#[test]
fn json_and_chunked_body() {
    let app = Live::start();
    let response=app.send("POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n10\r\n{\"message\":\"ok\"}\r\n0\r\n\r\n");
    assert!(response.ends_with(r#"{"message":"ok"}"#), "{response}");
    assert!(
        app.request("POST /echo", "Content-Type: application/json\r\n")
            .starts_with("HTTP/1.1 400")
    );
    assert!(app.request("POST /echo", "").starts_with("HTTP/1.1 415"));
}
#[test]
fn bounded_body() {
    let app = Live::start();
    assert!(
        app.request("POST /echo", "Content-Length: 1048577\r\n")
            .starts_with("HTTP/1.1 413")
    );
}
#[test]
fn host_and_framing() {
    let app = Live::start();
    for malformed in [
        "GET / HTTP/1.1\r\nConnection: close\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\nConnection: close\r\n\r\n",
        "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\nContent-Length: 2\r\nConnection: close\r\n\r\nxx",
    ] {
        let response = app.send(malformed);
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    }
}
#[test]
fn keepalive_preserves_pipeline_order() {
    let app = Live::start();
    let response=app.send("GET /plaintext HTTP/1.1\r\nHost: localhost\r\n\r\nGET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    assert_eq!(response.matches("HTTP/1.1 200").count(), 2);
    assert!(
        response.contains("Hello, World!HTTP/1.1 200") && response.ends_with(r#"{"ok":true}"#),
        "{response}"
    );
}

#[test]
fn dashboard_compression_and_opt_out() {
    let app = Live::start();
    let body = app.request("GET /", "Accept-Encoding: gzip;q=0\r\n");
    assert!(body.contains("Request lab"));
    assert!(!body.contains("content-encoding: gzip"));
    let mut s = TcpStream::connect(app.1).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    s.write_all(
        b"GET / HTTP/1.1\r\nHost: localhost\r\nAccept-Encoding: gzip\r\nConnection: close\r\n\r\n",
    )
    .unwrap();
    let mut data = Vec::new();
    s.read_to_end(&mut data).unwrap();
    let k = data.windows(4).position(|s| s == b"\r\n\r\n").unwrap();
    assert!(String::from_utf8_lossy(&data[..k]).contains("content-encoding: gzip"));
    let mut html = String::new();
    flate2::read::GzDecoder::new(&data[k + 4..])
        .read_to_string(&mut html)
        .unwrap();
    assert_eq!(html, body.split_once("\r\n\r\n").unwrap().1);
}
#[test]
fn events_and_metrics() {
    let app = Live::start();
    let data = app.request("GET /events", "");
    assert!(data.contains("text/event-stream") && data.contains("data: 5"));
    let state = app.request("GET /metrics", "");
    assert!(state.contains("\"requests\":1"), "{state}");
}

#[test]
fn malformed_host_and_unsupported_encoding() {
    let app = Live::start();
    for request in [
        "GET / HTTP/1.1\r\nHost: bad host\r\nConnection: close\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: user@host\r\nConnection: close\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: \r\nConnection: close\r\n\r\n",
        "POST /echo HTTP/1.1\r\nHost: example\r\nTransfer-Encoding: gzip, chunked\r\nConnection: close\r\n\r\n0\r\n\r\n",
    ] {
        assert!(app.send(request).starts_with("HTTP/1.1 400"));
    }
}
#[test]
fn body_split_across_reads_and_pipelined_get() {
    let app = Live::start();
    let mut s = TcpStream::connect(app.1).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    s.write_all(b"POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 16\r\n\r\n{\"message\":").unwrap();
    std::thread::sleep(Duration::from_millis(40));
    s.write_all(b"\"ok\"}GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut body = String::new();
    s.read_to_string(&mut body).unwrap();
    assert!(body.contains("{\"message\":\"ok\"}HTTP/1.1 200"));
}
#[test]
fn websocket_requires_upgrade() {
    let app = Live::start();
    assert!(app.request("GET /ws", "").starts_with("HTTP/1.1 400"));
}
