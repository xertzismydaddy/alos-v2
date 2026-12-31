#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;
use alos_v2::{App, Reply, Server};
#[derive(serde::Serialize)]
struct User<'a> {
    id: &'a str,
}
fn main() -> std::io::Result<()> {
    let app = App::new()
        .get("/", |_| "Hello, World!")
        .get("/users/{id}", |r| {
            Reply::json(User {
                id: r.param("id").unwrap(),
            })
        });
    let server = Server {
        workers: std::env::var("AK_WORKERS").ok().map(|v| v.parse::<usize>()).transpose().map_err(std::io::Error::other)?.unwrap_or(Server::default().workers.min(4)),
        pin_workers: true,
        ..Default::default()
    };
    let addr = "127.0.0.1:18191".parse().unwrap();
    match (std::env::var_os("AK_CERT"), std::env::var_os("AK_KEY")) {
        (Some(cert), Some(key)) => {
            let cfg = alos_v2::TlsConfig::new(cert, key);
            let cfg = if std::env::var_os("AK_TLS13_ONLY").as_deref() == Some(std::ffi::OsStr::new("1")) { cfg.tls13_only() } else { cfg };
            server.run_secure(addr, app, cfg)
        },
        (None, None) => server.run(addr, app),
        _ => Err(std::io::Error::other("incomplete TLS settings")),
    }
}
