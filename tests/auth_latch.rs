//! The pause after Stalwart rejected the app password, with a stand-in for
//! Stalwart. Every failed login counts toward Stalwart's ban of the server's
//! address, so the number of requests that reach it is what is asserted.

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::time::Duration;

use stalwart_mcp::caldav::{AuthLatch, CalDav, slots};
use stalwart_mcp::config::{Secret, StalwartConfig};
use stalwart_mcp::error::ToolError;
use stalwart_mcp::jmap::Jmap;

const PAUSE: Duration = Duration::from_millis(300);
/// The storm test builds twenty clients (TLS set-up included) while the latch
/// is closed; on a slow CI runner that can outlast a short pause, so it gets
/// a pause no runner outlasts.
const STORM_PAUSE: Duration = Duration::from_secs(3);

/// What discovery needs: a principal and a calendar home.
const MULTISTATUS: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:response><D:href>/p/</D:href><D:propstat><D:prop><D:current-user-principal><D:href>/p/</D:href></D:current-user-principal><C:calendar-home-set><D:href>/home/</D:href></C:calendar-home-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;

const SESSION: &str =
    r#"{"capabilities":{},"primaryAccounts":{"urn:ietf:params:jmap:mail":"c"},"apiUrl":"/jmap/"}"#;

/// A stand-in for Stalwart. Discovery (PROPFIND, the JMAP session) is
/// answered with `discovery`; everything else with `other`. Each answer
/// takes a moment, so requests sent together overlap. Status 207 and 200
/// carry a usable body.
struct StandIn {
    cfg: StalwartConfig,
    discovery: Arc<AtomicU16>,
    /// Requests answered with `discovery`.
    discoveries: Arc<AtomicUsize>,
    /// Requests answered with `other`.
    others: Arc<AtomicUsize>,
}

impl StandIn {
    async fn start(discovery: u16, other: u16) -> StandIn {
        let discovery = Arc::new(AtomicU16::new(discovery));
        let other = Arc::new(AtomicU16::new(other));
        let discoveries = Arc::new(AtomicUsize::new(0));
        let others = Arc::new(AtomicUsize::new(0));
        let state = (
            discovery.clone(),
            other.clone(),
            discoveries.clone(),
            others.clone(),
        );
        let app = axum::Router::new().fallback(
            move |method: axum::http::Method, uri: axum::http::Uri| {
                let (discovery, other, discoveries, others) = state.clone();
                async move {
                    let is_discovery =
                        method.as_str() == "PROPFIND" || uri.path() == "/jmap/session";
                    let (status, counter) = if is_discovery {
                        (discovery.load(Ordering::SeqCst), discoveries)
                    } else {
                        (other.load(Ordering::SeqCst), others)
                    };
                    counter.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    let body = match (status, method.as_str()) {
                        (207, _) => MULTISTATUS,
                        (200, "GET") if is_discovery => SESSION,
                        _ => "",
                    };
                    (axum::http::StatusCode::from_u16(status).unwrap(), body)
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        StandIn {
            cfg: StalwartConfig {
                url: url::Url::parse(&format!("http://{addr}")).unwrap(),
                username: "alice@example.com".into(),
                password: Secret::new("wrong".into()),
            },
            discovery,
            discoveries,
            others,
        }
    }

    fn hits(&self) -> usize {
        self.discoveries.load(Ordering::SeqCst) + self.others.load(Ordering::SeqCst)
    }
}

/// Ten JMAP and ten CalDAV connection attempts at once, sharing `latch`.
/// Returns how many did not end as `upstream_auth`.
async fn storm(s: &StandIn, latch: &Arc<AuthLatch>) -> usize {
    let mut tasks = Vec::new();
    for i in 0..20 {
        let (cfg, latch) = (s.cfg.clone(), latch.clone());
        tasks.push(tokio::spawn(async move {
            if i % 2 == 0 {
                Jmap::connect_with(&cfg, latch).await.err()
            } else {
                CalDav::connect_with(&cfg, latch, slots()).await.err()
            }
        }));
    }
    let mut other = 0;
    for t in tasks {
        if t.await.unwrap() != Some(ToolError::UpstreamAuth) {
            other += 1;
        }
    }
    other
}

#[tokio::test]
async fn after_the_pause_exactly_one_request_probes() {
    let s = StandIn::start(401, 401).await;
    let latch = Arc::new(AuthLatch::with_pause(STORM_PAUSE));
    let first = Jmap::connect_with(&s.cfg, latch.clone()).await;
    assert_eq!(first.err(), Some(ToolError::UpstreamAuth));
    assert_eq!(s.hits(), 1);
    // During the pause nothing is sent.
    assert_eq!(storm(&s, &latch).await, 0);
    assert_eq!(s.hits(), 1);
    // After it, one request of the twenty finds out; it is rejected, and the
    // pause starts again.
    for round in 2..=3 {
        tokio::time::sleep(STORM_PAUSE + Duration::from_millis(100)).await;
        assert_eq!(storm(&s, &latch).await, 0);
        assert_eq!(s.hits(), round, "one probe per pause");
        assert!(latch.tripped());
    }
}

#[tokio::test]
async fn a_probe_that_is_accepted_opens_the_latch() {
    let s = StandIn::start(401, 401).await;
    let latch = Arc::new(AuthLatch::with_pause(PAUSE));
    let _ = CalDav::connect_with(&s.cfg, latch.clone(), slots()).await;
    assert_eq!(s.hits(), 1);
    assert!(latch.tripped());
    // The password is put right; after the pause the probe is accepted.
    s.discovery.store(207, Ordering::SeqCst);
    tokio::time::sleep(PAUSE + Duration::from_millis(100)).await;
    let dav = CalDav::connect_with(&s.cfg, latch.clone(), slots()).await;
    assert!(dav.is_ok(), "{:?}", dav.err());
    assert!(!latch.tripped());
    // And everything goes through again, at once.
    let before = s.hits();
    s.discovery.store(200, Ordering::SeqCst);
    let mut tasks = Vec::new();
    for _ in 0..5 {
        let (cfg, latch) = (s.cfg.clone(), latch.clone());
        tasks.push(tokio::spawn(async move {
            Jmap::connect_with(&cfg, latch).await.is_ok()
        }));
    }
    for t in tasks {
        assert!(t.await.unwrap());
    }
    assert_eq!(s.hits(), before + 5);
}

/// A probe that proves nothing (Stalwart down) neither opens the latch nor
/// uses up the chance to probe.
#[tokio::test]
async fn a_probe_without_an_answer_about_the_password_is_repeated() {
    let s = StandIn::start(401, 401).await;
    let latch = Arc::new(AuthLatch::with_pause(PAUSE));
    let _ = Jmap::connect_with(&s.cfg, latch.clone()).await;
    s.discovery.store(503, Ordering::SeqCst);
    tokio::time::sleep(PAUSE + Duration::from_millis(100)).await;
    // One request at a time is let through until one gets an answer.
    let before = s.hits();
    assert_eq!(
        Jmap::connect_with(&s.cfg, latch.clone()).await.err(),
        Some(ToolError::Upstream)
    );
    assert_eq!(s.hits(), before + 1);
    let unanswered = storm(&s, &latch).await;
    assert!(unanswered >= 1, "at least one request probed");
    // Requests sent together do not all probe: far fewer than twenty went.
    // (CalDAV retries a 503 itself, so one probe can be several requests.)
    assert!(s.hits() - before - 1 <= 8, "{}", s.hits() - before - 1);
    s.discovery.store(200, Ordering::SeqCst);
    assert!(Jmap::connect_with(&s.cfg, latch.clone()).await.is_ok());
    assert!(!latch.tripped());
}

/// Requests already waiting for a free slot when the password is rejected
/// must not be sent after it: with ten calls on one client, only the ones in
/// flight (two for CalDAV, one for JMAP) reach Stalwart.
#[tokio::test]
async fn waiting_requests_are_not_sent_after_a_rejection() {
    let s = StandIn::start(207, 401).await;
    let latch = Arc::new(AuthLatch::with_pause(PAUSE));
    let dav = Arc::new(
        CalDav::connect_with(&s.cfg, latch.clone(), slots())
            .await
            .unwrap(),
    );
    let mut tasks = Vec::new();
    for i in 0..10 {
        let dav = dav.clone();
        tasks.push(tokio::spawn(async move {
            dav.get(&format!("/home/default/{i}.ics")).await.err()
        }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap(), Some(ToolError::UpstreamAuth));
    }
    let sent = s.others.load(Ordering::SeqCst);
    assert!((1..=2).contains(&sent), "{sent} requests were rejected");

    let s = StandIn::start(200, 401).await;
    let latch = Arc::new(AuthLatch::with_pause(PAUSE));
    let jmap = Arc::new(Jmap::connect_with(&s.cfg, latch.clone()).await.unwrap());
    let mut tasks = Vec::new();
    for _ in 0..10 {
        let jmap = jmap.clone();
        tasks.push(tokio::spawn(async move {
            jmap.call(vec![("Mailbox/get", serde_json::json!({}))])
                .await
                .err()
        }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap(), Some(ToolError::UpstreamAuth));
    }
    assert_eq!(s.others.load(Ordering::SeqCst), 1);
}
