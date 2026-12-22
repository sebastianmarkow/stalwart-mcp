//! How long a connection stays open, over HTTP/1.1 and HTTP/2. Every one
//! holds one of a limited number of slots, so none may be kept without a
//! request on it that has a valid key.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// In place of `http::IDLE_TIMEOUT`.
const IDLE: Duration = Duration::from_millis(300);

/// How long the stand-in for Stalwart takes for an answer: longer than an
/// idle connection has in all.
const SLOW: Duration = Duration::from_millis(1500);

struct Server {
    addr: SocketAddr,
    key: String,
    _dir: tempfile::TempDir,
}

async fn listen() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr)
}

async fn server() -> Server {
    let (upstream, upstream_addr) = listen().await;
    let slow = axum::Router::new().fallback(|| async {
        tokio::time::sleep(SLOW).await;
        axum::http::StatusCode::NOT_FOUND
    });
    tokio::spawn(async move { axum::serve(upstream, slow).await.unwrap() });
    let (listener, addr) = listen().await;
    let dir = tempfile::tempdir().unwrap();
    let (key, hash) = stalwart_mcp::keys::generate();
    std::fs::write(dir.path().join("pw"), "unused").unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        format!(
            "listen = \"{addr}\"\ndefault_timezone = \"UTC\"\n\
             [stalwart]\nurl = \"http://{upstream_addr}\"\nusername = \"alice@example.com\"\n\
             password_file = \"pw\"\nallow_insecure_http = true\n\
             [[keys]]\nname = \"k\"\nsha256 = \"{hash}\"\ncalendar = \"read\"\n"
        ),
    )
    .unwrap();
    let cfg = stalwart_mcp::config::Config::load(&dir.path().join("config.toml")).unwrap();
    let app = stalwart_mcp::http::router(Arc::new(cfg));
    tokio::spawn(stalwart_mcp::http::serve_with(
        listener,
        app,
        std::future::pending(),
        IDLE,
    ));
    Server {
        addr,
        key,
        _dir: dir,
    }
}

fn http1() -> reqwest::Client {
    reqwest::Client::builder().http1_only().build().unwrap()
}

fn http2() -> reqwest::Client {
    reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .unwrap()
}

fn post(
    s: &Server,
    client: &reqwest::Client,
    message: serde_json::Value,
) -> reqwest::RequestBuilder {
    client
        .post(format!("http://{}/mcp", s.addr))
        .bearer_auth(&s.key)
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2025-06-18")
        .json(&message)
}

#[tokio::test]
async fn both_versions_of_http_are_spoken() {
    let s = server().await;
    let list = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
    for (client, version) in [
        (http1(), http::Version::HTTP_11),
        (http2(), http::Version::HTTP_2),
    ] {
        let r = post(&s, &client, list.clone()).send().await.unwrap();
        assert_eq!((r.version(), r.status().as_u16()), (version, 200));
        assert!(r.text().await.unwrap().contains("list_events"));
    }
}

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const SETTINGS: &[u8] = b"\0\0\0\x04\0\0\0\0\0";
/// Settings that allow the server not one byte of a response body.
const NO_WINDOW: &[u8] = b"\0\0\x06\x04\0\0\0\0\0\0\x04\0\0\0\0";
const GET_HEALTHZ: &[u8] = b"\0\0\x17\x01\x05\0\0\0\x01\x82\x86\x04\x08/healthz\x01\x09127.0.0.1";
const PING: &[u8] = b"\0\0\x08\x06\0\0\0\0\0pingpong";

#[tokio::test]
async fn the_start_of_http2_may_arrive_in_pieces() {
    let s = server().await;
    for split in 1..PREFACE.len() {
        let mut conn = TcpStream::connect(s.addr).await.unwrap();
        conn.write_all(&PREFACE[..split]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        conn.write_all(&[&PREFACE[split..], SETTINGS].concat())
            .await
            .unwrap();
        let mut frame = [0; 9];
        conn.read_exact(&mut frame).await.unwrap();
        assert_eq!(
            frame[3], 4,
            "no SETTINGS frame, split at {split}: {frame:?}"
        );
    }
}

/// None of these answers the server's `GOAWAY`, as a client should.
#[tokio::test]
async fn a_connection_without_a_valid_request_is_closed() {
    let s = server().await;
    // What the client sends first, and then again and again.
    let cases: [(&str, Vec<u8>, &[u8]); 10] = [
        ("nothing sent", vec![], b""),
        (
            "half of the headers",
            b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n".to_vec(),
            b"",
        ),
        (
            "a header without an end",
            b"POST /mcp HTTP/1.1\r\nX: ".to_vec(),
            b"x",
        ),
        (
            "idle after a request",
            b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec(),
            b"",
        ),
        (
            "requests without a key",
            vec![],
            b"GET /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        ),
        (
            "no key, and a body that never comes",
            b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 9\r\n\r\n".to_vec(),
            b"",
        ),
        ("half of an HTTP/2 preface", PREFACE[..9].to_vec(), b""),
        ("HTTP/2, no request", [PREFACE, SETTINGS].concat(), b""),
        ("HTTP/2, pings", [PREFACE, SETTINGS].concat(), PING),
        (
            "HTTP/2, a response that is not taken",
            [PREFACE, NO_WINDOW, GET_HEALTHZ].concat(),
            b"",
        ),
    ];
    let mut open = tokio::task::JoinSet::new();
    for (name, first, again) in cases {
        let (mut from, mut to) = TcpStream::connect(s.addr).await.unwrap().into_split();
        open.spawn(async move {
            let start = Instant::now();
            to.write_all(&first).await.unwrap();
            let send = async {
                while !again.is_empty() && to.write_all(again).await.is_ok() {
                    tokio::time::sleep(IDLE / 6).await;
                }
                std::future::pending::<()>().await
            };
            // Until the end of the stream; a reset is a closed connection too.
            let mut answer = Vec::new();
            let closed = tokio::select! {
                _ = from.read_to_end(&mut answer) => true,
                _ = send => unreachable!(),
                _ = tokio::time::sleep(2 * IDLE + Duration::from_secs(5)) => false,
            };
            (name, closed, start.elapsed())
        });
    }
    let kept: Vec<_> = open
        .join_all()
        .await
        .into_iter()
        .filter(|(_, closed, _)| !closed)
        .collect();
    assert!(kept.is_empty(), "still open: {kept:?}");
}

/// Also when it takes longer than an idle connection has.
#[tokio::test]
async fn a_request_with_a_valid_key_is_answered_to_its_end() {
    let s = server().await;
    let slow = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "list_collections", "arguments": {}}});
    for client in [http1(), http2()] {
        let start = Instant::now();
        let r = post(&s, &client, slow.clone()).send().await.unwrap();
        let text = r.text().await.unwrap();
        assert!(text.contains("\"isError\":true"), "{text}");
        assert!(start.elapsed() >= SLOW, "the stand-in was asked");
    }
}

#[tokio::test]
async fn a_connection_in_use_stays_open() {
    let s = server().await;
    let mut tcp = TcpStream::connect(s.addr).await.unwrap();
    let request = format!(
        "GET /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {}\r\n\r\n",
        s.key
    );
    let start = Instant::now();
    let mut answer = [0; 4096];
    while start.elapsed() < 4 * IDLE {
        tcp.write_all(request.as_bytes()).await.unwrap();
        let n = tcp.read(&mut answer).await.unwrap();
        assert!(n > 0, "closed after {:?}", start.elapsed());
        tokio::time::sleep(IDLE / 6).await;
    }
}
