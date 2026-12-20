use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use rand::rngs::OsRng;
use rand::RngCore;
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use sqlx::Row;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_rustls::TlsConnector;
use tower::ServiceExt;
use tracing_subscriber::fmt::MakeWriter;
use uuid::Uuid;

use private_photos_api::auth::PeerConnInfo;
use private_photos_api::build_app_state;
use private_photos_api::config::AppConfig;
use private_photos_api::db::{connect_pool, verify_integrity, Database};
use private_photos_api::peer::{
    parse_whois_response, resolve_over_http_stream, PeerLookupError, StubPeerResolver,
};
use private_photos_api::routes::build_router;
use private_photos_api::server::BoundTlsServer;

const TEST_HOSTNAME: &str = "photos.test.ts.net";
const TEST_ORIGIN: &str = "https://dashboard.example.test";
const OWNER_NODE: &str = "owner-laptop-node-1";
const PHONE1_NODE: &str = "phone-pixel-node-1";
const PHONE2_NODE: &str = "phone-pixel-node-2";
const OTHER_NODE: &str = "unapproved-tailnet-node";

const OWNER_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 10));
const PHONE1_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 21));
const PHONE2_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 22));
const OTHER_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 99));
const UNKNOWN_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 250));
const FORWARDED_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 55));

fn write_test_tls_certs(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf, Vec<u8>) {
    let cert = rcgen::generate_simple_self_signed(vec![TEST_HOSTNAME.to_string()])
        .expect("generate test cert");
    let cert_pem = cert.cert.pem();
    let key_pem = cert.key_pair.serialize_pem();
    let cert_der = cert.cert.der().to_vec();

    let cert_path = dir.join("server.crt.pem");
    let key_path = dir.join("server.key.pem");
    std::fs::write(&cert_path, cert_pem).expect("write cert pem");
    std::fs::write(&key_path, key_pem).expect("write key pem");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))
            .expect("chmod key pem");
    }
    (cert_path, key_path, cert_der)
}

fn make_test_config(root: &Path, cert_path: &Path, key_path: &Path, epoch: Uuid) -> AppConfig {
    let data_root = root.join("data");
    let cfg = AppConfig {
        bind_addrs: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)],
        service_hostname: TEST_HOSTNAME.to_string(),
        owner_node_id: OWNER_NODE.to_string(),
        allowed_origins: vec![TEST_ORIGIN.to_string()],
        recovery_epoch: epoch,
        db_path: data_root.join("db").join("private_photos.sqlite"),
        objects_dir: data_root.join("objects"),
        staging_dir: data_root.join("staging"),
        previews_dir: data_root.join("previews"),
        data_root,
        tls_cert_path: cert_path.to_path_buf(),
        tls_key_path: key_path.to_path_buf(),
        tailscaled_socket_path: root.join("tailscaled.sock"),
        allow_loopback_bind: true,
        allow_public_devices: false,
        allow_open_enroll: false,
        web_dist_dir: None,
    };
    cfg.validate().expect("test config valid");
    cfg
}

fn make_multi_peer_resolver() -> Arc<StubPeerResolver> {
    let resolver = Arc::new(StubPeerResolver::new());
    resolver.insert_peer(OWNER_IP, OWNER_NODE);
    resolver.insert_peer(PHONE1_IP, PHONE1_NODE);
    resolver.insert_peer(PHONE2_IP, PHONE2_NODE);
    resolver.insert_peer(OTHER_IP, OTHER_NODE);
    resolver.insert_forwarded_peer(FORWARDED_IP, OWNER_NODE, OWNER_IP);
    resolver
}

fn random_b64_32() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

async fn send_router_req(
    router: &axum::Router,
    peer_ip: IpAddr,
    method: Method,
    uri: &str,
    headers: Vec<(&str, &str)>,
    body: Option<Value>,
) -> (StatusCode, http::HeaderMap, Value) {
    let body_bytes = match body {
        Some(v) => Bytes::from(serde_json::to_vec(&v).unwrap()),
        None => Bytes::new(),
    };
    send_router_raw(router, peer_ip, method, uri, headers, body_bytes).await
}

async fn send_router_raw(
    router: &axum::Router,
    peer_ip: IpAddr,
    method: Method,
    uri: &str,
    headers: Vec<(&str, &str)>,
    body_bytes: Bytes,
) -> (StatusCode, http::HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let has_host = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("host"));
    if !has_host {
        builder = builder.header("Host", TEST_HOSTNAME);
    }
    let has_content_type = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    if !body_bytes.is_empty() && !has_content_type {
        builder = builder.header("Content-Type", "application/json");
    }
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let mut req = builder
        .body(axum::body::Body::from(body_bytes))
        .expect("build request");
    req.extensions_mut()
        .insert(PeerConnInfo(SocketAddr::new(peer_ip, 44444)));

    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let raw_body = resp.into_body().collect().await.unwrap().to_bytes();
    let json_val = if raw_body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw_body).unwrap_or(Value::String(
            String::from_utf8_lossy(&raw_body).to_string(),
        ))
    };
    (status, resp_headers, json_val)
}

async fn send_tls_req(
    addr: SocketAddr,
    cert_der: &[u8],
    method: Method,
    uri: &str,
    headers: Vec<(&str, &str)>,
    body: Option<Value>,
) -> (StatusCode, http::HeaderMap, Value) {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(cert_der.to_vec()))
        .expect("add root cert");
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let client_cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(client_cfg));

    let tcp = TcpStream::connect(addr).await.expect("tcp connect");
    let sni = ServerName::try_from(TEST_HOSTNAME.to_string()).unwrap();
    let tls = connector.connect(sni, tcp).await.expect("tls handshake");
    let io = hyper_util::rt::TokioIo::new(tls);

    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("http1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let body_bytes = match body {
        Some(v) => Bytes::from(serde_json::to_vec(&v).unwrap()),
        None => Bytes::new(),
    };
    let mut builder = Request::builder().method(method).uri(uri);
    builder = builder.header("Host", format!("{TEST_HOSTNAME}:{}", addr.port()));
    if !body_bytes.is_empty() {
        builder = builder.header("Content-Type", "application/json");
    }
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let req = builder.body(Full::new(body_bytes)).unwrap();
    let resp = sender.send_request(req).await.expect("send tls req");
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json_val = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("json response")
    };
    (status, resp_headers, json_val)
}

async fn enroll_device(
    router: &axum::Router,
    peer_ip: IpAddr,
    peer_id: &str,
    display_name: &str,
) -> (String, String) {
    let (status, _, inv_json) = send_router_req(
        router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({ "peer_id": peer_id })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "invite issuance failed: {inv_json}");
    let invite = inv_json["invite"].as_str().unwrap().to_string();

    let device_id = Uuid::new_v4().hyphenated().to_string();
    let secret = random_b64_32();
    let auth_header = format!("Invite {invite}");
    let (status, _, enroll_json) = send_router_req(
        router,
        peer_ip,
        Method::POST,
        "/api/v1/enroll",
        vec![("Authorization", &auth_header)],
        Some(json!({
            "id": device_id,
            "device_secret": secret,
            "display_name": display_name,
            "android_version": "15",
            "app_version": "0.1.0"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "enroll failed: {enroll_json}");
    assert_eq!(enroll_json["id"], device_id);
    (device_id, secret)
}

#[tokio::test]
async fn vertical_tls_pairing_status_and_admin_denial() {
    let _ = shared_log_buffer();
    let dir = TempDir::new().unwrap();
    let (cert_path, key_path, cert_der) = write_test_tls_certs(dir.path());
    let epoch = Uuid::new_v4();
    let cfg = make_test_config(dir.path(), &cert_path, &key_path, epoch);

    let resolver = Arc::new(StubPeerResolver::new());
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    resolver.insert_peer(loopback, OWNER_NODE);

    let state = build_app_state(cfg, resolver.clone()).await.unwrap();
    let router = build_router(state.clone());
    let server = BoundTlsServer::bind(state, router).await.unwrap();
    let addr = server.local_addrs[0];

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let srv_handle = tokio::spawn(async move {
        server.serve(shutdown_rx).await;
    });

    // 1. Laptop issues an invitation over private TLS
    let (status, headers, inv_json) = send_tls_req(
        addr,
        &cert_der,
        Method::POST,
        "/api/v1/admin/invitations",
        vec![
            ("X-Private-Photos-Client", "admin-v1"),
            ("Origin", TEST_ORIGIN),
        ],
        Some(json!({ "peer_id": PHONE1_NODE })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(headers.get("cache-control").unwrap(), "no-store");
    assert_eq!(headers.get("access-control-allow-origin").unwrap(), TEST_ORIGIN);
    let invite = inv_json["invite"].as_str().unwrap().to_string();
    assert_eq!(inv_json["peer_id"], PHONE1_NODE);

    // 2. Intended phone redeems invitation over TLS
    resolver.insert_peer(loopback, PHONE1_NODE);
    let phone_id = Uuid::new_v4().hyphenated().to_string();
    let phone_secret = random_b64_32();
    let invite_auth = format!("Invite {invite}");
    let (status, _, enroll_json) = send_tls_req(
        addr,
        &cert_der,
        Method::POST,
        "/api/v1/enroll",
        vec![("Authorization", &invite_auth)],
        Some(json!({
            "id": phone_id,
            "device_secret": phone_secret,
            "display_name": "Owner Pixel 8",
            "android_version": "15",
            "app_version": "0.1.0"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(enroll_json["id"], phone_id);

    // 3. Phone reads its own status over TLS
    let bearer = format!("Bearer {phone_id}.{phone_secret}");
    let (status, headers, status_json) = send_tls_req(
        addr,
        &cert_der,
        Method::GET,
        "/api/v1/device/status",
        vec![("Authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("cache-control").unwrap(), "no-store");
    assert_eq!(status_json["id"], phone_id);
    assert_eq!(status_json["completed_count"], 0);
    assert_eq!(status_json["accepting"], true);
    assert_eq!(status_json["reason"], "ok");
    assert_eq!(status_json["recovery_epoch"], epoch.hyphenated().to_string());

    // 4. Server denies that phone access to admin routes (even if client sends admin header + bearer)
    for (method, path, body) in [
        (Method::GET, "/api/v1/admin/devices", None),
        (Method::GET, "/api/v1/admin/overview", None),
        (Method::GET, "/api/v1/admin/settings", None),
        (
            Method::POST,
            "/api/v1/admin/invitations",
            Some(json!({ "peer_id": PHONE2_NODE })),
        ),
        (Method::GET, "/api/v1/admin/gallery", None),
    ] {
        let (st, _, err_json) = send_tls_req(
            addr,
            &cert_der,
            method,
            path,
            vec![
                ("Authorization", &bearer),
                ("X-Private-Photos-Client", "admin-v1"),
            ],
            body,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "expected 403 on {path}");
        assert_eq!(err_json["error"]["code"], "forbidden");
    }

    // 5. Unknown tailnet peer is denied on /health and admin/device routes
    resolver.remove_peer(loopback);
    let (st, _, _) = send_tls_req(
        addr,
        &cert_der,
        Method::GET,
        "/api/v1/health",
        vec![("Authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let _ = shutdown_tx.send(true);
    let _ = srv_handle.await;
}

#[test]
fn config_rejects_wildcard_public_and_unsafe_settings() {
    let dir = TempDir::new().unwrap();
    let (cert_path, key_path, _) = write_test_tls_certs(dir.path());
    let base = make_test_config(dir.path(), &cert_path, &key_path, Uuid::new_v4());

    // Wildcard IPv4
    let mut cfg = base.clone();
    cfg.bind_addrs = vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8443)];
    assert!(cfg.validate().is_err());

    // Wildcard IPv6
    let mut cfg = base.clone();
    cfg.bind_addrs = vec![SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 8443)];
    assert!(cfg.validate().is_err());

    // Public IPv4
    let mut cfg = base.clone();
    cfg.allow_loopback_bind = false;
    cfg.bind_addrs = vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 8443)];
    assert!(cfg.validate().is_err());

    // Loopback disallowed in prod mode
    let mut cfg = base.clone();
    cfg.allow_loopback_bind = false;
    cfg.bind_addrs = vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8443)];
    assert!(cfg.validate().is_err());

    // Valid Tailscale CGNAT & ULA accepted
    let mut cfg = base.clone();
    cfg.allow_loopback_bind = false;
    cfg.bind_addrs = vec![
        "100.64.0.42:8443".parse().unwrap(),
        "[fd7a:115c:a1e0::42]:8443".parse().unwrap(),
    ];
    assert!(cfg.validate().is_ok());

    // Disallowed origins
    for bad_origin in ["*", "null", "http://dashboard.example.test", "https://dashboard.example.test/"] {
        let mut cfg = base.clone();
        cfg.allowed_origins = vec![bad_origin.to_string()];
        assert!(cfg.validate().is_err(), "expected origin {bad_origin} to fail");
    }

    // Parent traversal in paths
    let mut cfg = base.clone();
    cfg.objects_dir = cfg.data_root.join("..").join("escape");
    assert!(cfg.validate().is_err());
}

#[tokio::test]
async fn migrations_clean_install_upgrade_and_exclusive_lock() {
    let dir = TempDir::new().unwrap();
    let (cert_path, key_path, _) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert_path, &key_path, Uuid::new_v4());

    // Clean install via Database::open_and_migrate
    let db = Database::open_and_migrate(&cfg).await.unwrap();
    let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(journal.to_ascii_lowercase(), "wal");
    let sync_mode: i64 = sqlx::query_scalar("PRAGMA synchronous")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(sync_mode, 2); // FULL
    let fk_on: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(fk_on, 1);
    let sqlite_ver: String = sqlx::query_scalar("SELECT sqlite_version()")
        .fetch_one(db.pool())
        .await
        .unwrap();
    let parts: Vec<u32> = sqlite_ver
        .split('.')
        .map(|p| p.parse::<u32>().expect("numeric sqlite version part"))
        .collect();
    assert!(
        parts.len() >= 3 && (parts[0], parts[1], parts[2]) >= (3, 51, 3),
        "expected SQLite >= 3.51.3 with WAL-reset fix, got {sqlite_ver}"
    );

    // Exclusive data root lock rejects a second writer process
    assert!(Database::open_and_migrate(&cfg).await.is_err());
    drop(db);

    // Upgrade test: apply migration 0001 only, insert synthetic data, then apply full migrations
    let upgrade_dir = TempDir::new().unwrap();
    let upgrade_db_path = upgrade_dir.path().join("upgrade.sqlite");
    let pool = connect_pool(&upgrade_db_path).await.unwrap();

    let m1 = include_str!("../migrations/0001_initial_schema.sql");
    sqlx::raw_sql(m1).execute(&pool).await.unwrap();

    let dev_id = Uuid::new_v4().hyphenated().to_string();
    let digest = [7u8; 32];
    sqlx::query(
        "INSERT INTO devices (
            id, peer_id, token_digest, display_name, android_version, app_version,
            enrolled_ms, last_seen_ms, last_success_ms, auth_status, revoked_ms
         ) VALUES (?1, ?2, ?3, 'Upgrade Phone', '14', '0.1.0', 1000, 1000, NULL, 'active', NULL)",
    )
    .bind(&dev_id)
    .bind(PHONE1_NODE)
    .bind(&digest[..])
    .execute(&pool)
    .await
    .unwrap();

    let m2 = include_str!("../migrations/0002_query_indexes.sql");
    sqlx::raw_sql(m2).execute(&pool).await.unwrap();
    verify_integrity(&pool).await.unwrap();

    // Verify partial unique index enforces single active enrollment per peer_id
    let dev_id_2 = Uuid::new_v4().hyphenated().to_string();
    let digest2 = [8u8; 32];
    let dup_res = sqlx::query(
        "INSERT INTO devices (
            id, peer_id, token_digest, display_name, android_version, app_version,
            enrolled_ms, last_seen_ms, last_success_ms, auth_status, revoked_ms
         ) VALUES (?1, ?2, ?3, 'Dup Phone', '14', '0.1.0', 2000, 2000, NULL, 'active', NULL)",
    )
    .bind(&dev_id_2)
    .bind(PHONE1_NODE)
    .bind(&digest2[..])
    .execute(&pool)
    .await;
    assert!(dup_res.is_err());

    let row = sqlx::query("SELECT quota_bytes, reserve_bytes, max_file_bytes, accepting, version FROM server_settings WHERE id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.get::<i64, _>("quota_bytes"), 18_000_000_000);
    assert_eq!(row.get::<i64, _>("reserve_bytes"), 4_000_000_000);
    assert_eq!(row.get::<i64, _>("max_file_bytes"), 67_108_864);
    assert_eq!(row.get::<i64, _>("accepting"), 1);
    assert_eq!(row.get::<i64, _>("version"), 1);
}

#[tokio::test]
async fn role_matrix_cors_host_fetch_metadata_and_validation() {
    let dir = TempDir::new().unwrap();
    let (cert_path, key_path, _) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert_path, &key_path, Uuid::new_v4());
    let resolver = make_multi_peer_resolver();
    let state = build_app_state(cfg, resolver).await.unwrap();
    let router = build_router(state);

    let (p1_id, p1_secret) = enroll_device(&router, PHONE1_IP, PHONE1_NODE, "Pixel 1").await;
    let p1_bearer = format!("Bearer {p1_id}.{p1_secret}");
    let (p2_id, p2_secret) = enroll_device(&router, PHONE2_IP, PHONE2_NODE, "Pixel 2").await;
    let p2_bearer = format!("Bearer {p2_id}.{p2_secret}");

    // 1. Admin routes require Owner + X-Private-Photos-Client: admin-v1
    let (st, _, _) = send_router_req(&router, OWNER_IP, Method::GET, "/api/v1/admin/devices", vec![], None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Owner with Sec-Fetch-Site: cross-site and no Origin -> rejected
    let (st, _, _) = send_router_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/devices",
        vec![
            ("X-Private-Photos-Client", "admin-v1"),
            ("Sec-Fetch-Site", "cross-site"),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Bad Host -> rejected
    let (st, _, _) = send_router_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/devices",
        vec![
            ("Host", "evil.example.com"),
            ("X-Private-Photos-Client", "admin-v1"),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Disallowed Origin -> 403 and NO ACAO header
    let (st, hdrs, _) = send_router_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/devices",
        vec![
            ("X-Private-Photos-Client", "admin-v1"),
            ("Origin", "https://evil.example"),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(hdrs.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());

    // Valid Origin on OPTIONS preflight -> 204 with exact CORS headers
    let (st, hdrs, _) = send_router_req(
        &router,
        OWNER_IP,
        Method::OPTIONS,
        "/api/v1/admin/devices",
        vec![
            ("Origin", TEST_ORIGIN),
            ("Access-Control-Request-Method", "GET"),
            ("Access-Control-Request-Headers", "X-Private-Photos-Client"),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(hdrs.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(), TEST_ORIGIN);
    assert_eq!(hdrs.get(header::VARY).unwrap(), "Origin");

    // Error response for allowed Origin still includes CORS headers
    let (st, hdrs, _) = send_router_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/devices",
        vec![("Origin", TEST_ORIGIN)], // missing admin header -> 403
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(hdrs.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(), TEST_ORIGIN);

    // Cross-origin access on device/enroll routes is denied
    let (st, hdrs, _) = send_router_req(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status",
        vec![
            ("Authorization", &p1_bearer),
            ("Origin", TEST_ORIGIN),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(hdrs.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());

    // 2. Role & peer isolation matrix
    // Cross-peer bearer usage (Phone 1 presenting Phone 2's bearer token) -> 403
    let (st, _, _) = send_router_req(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status",
        vec![("Authorization", &p2_bearer)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Phone cannot access admin endpoints or fallback routes
    for path in [
        "/api/v1/admin/devices",
        "/api/v1/admin/overview",
        "/api/v1/admin/settings",
        "/api/v1/admin/gallery",
        "/api/v1/admin/storage",
    ] {
        let (st, _, _) = send_router_req(
            &router,
            PHONE1_IP,
            Method::GET,
            path,
            vec![
                ("Authorization", &p1_bearer),
                ("X-Private-Photos-Client", "admin-v1"),
            ],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "phone succeeded on {path}");
    }

    // Owner laptop cannot call device endpoints with a phone bearer token (wrong peer)
    let (st, _, _) = send_router_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/device/status",
        vec![("Authorization", &p1_bearer)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Unknown peer, unapproved peer, and forwarded peer denied across health/device/admin
    for peer in [UNKNOWN_IP, OTHER_IP, FORWARDED_IP] {
        let (st, _, _) = send_router_req(
            &router,
            peer,
            Method::GET,
            "/api/v1/health",
            vec![("X-Private-Photos-Client", "admin-v1")],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let (st, _, _) = send_router_req(
            &router,
            peer,
            Method::GET,
            "/api/v1/admin/devices",
            vec![("X-Private-Photos-Client", "admin-v1")],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }

    // Both Owner and Phone can call GET /health with their own credentials
    let (st, _, health_o) = send_router_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/health",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health_o["state"], "ready");

    let (st, _, health_d) = send_router_req(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/health",
        vec![("Authorization", &p1_bearer)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health_d["state"], "ready");

    // 3. Input validation: GET with body, form content-type, unknown JSON fields, bad query params
    let (st, _, _) = send_router_raw(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status",
        vec![("Authorization", &p1_bearer), ("Content-Length", "2")],
        Bytes::from_static(b"{}"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _, _) = send_router_raw(
        &router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        vec![
            ("X-Private-Photos-Client", "admin-v1"),
            ("Content-Type", "application/x-www-form-urlencoded"),
        ],
        Bytes::from_static(b"peer_id=phone-pixel-node-1"),
    )
    .await;
    assert_eq!(st, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let (st, _, _) = send_router_req(
        &router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({ "peer_id": OTHER_NODE, "extra": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let (st, _, _) = send_router_req(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status?unknown=1",
        vec![("Authorization", &p1_bearer)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn invite_concurrency_limits_replacement_and_restart_persistence() {
    let dir = TempDir::new().unwrap();
    let (cert_path, key_path, _) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert_path, &key_path, Uuid::new_v4());
    let resolver = make_multi_peer_resolver();

    let (p1_id, p1_secret, stale_invite) = {
        let state = build_app_state(cfg.clone(), resolver.clone()).await.unwrap();
        let router = build_router(state);

        // Replacement: second invite for same peer invalidates the first
        let (_, _, inv1) = send_router_req(
            &router,
            OWNER_IP,
            Method::POST,
            "/api/v1/admin/invitations",
            vec![("X-Private-Photos-Client", "admin-v1")],
            Some(json!({ "peer_id": PHONE1_NODE })),
        )
        .await;
        let first_secret = inv1["invite"].as_str().unwrap().to_string();

        let (_, _, inv2) = send_router_req(
            &router,
            OWNER_IP,
            Method::POST,
            "/api/v1/admin/invitations",
            vec![("X-Private-Photos-Client", "admin-v1")],
            Some(json!({ "peer_id": PHONE1_NODE })),
        )
        .await;
        let second_secret = inv2["invite"].as_str().unwrap().to_string();
        assert_ne!(first_secret, second_secret);

        // Old invite fails 401
        let (st, _, _) = send_router_req(
            &router,
            PHONE1_IP,
            Method::POST,
            "/api/v1/enroll",
            vec![("Authorization", &format!("Invite {first_secret}"))],
            Some(json!({
                "id": Uuid::new_v4().hyphenated().to_string(),
                "device_secret": random_b64_32(),
                "display_name": "P1",
                "android_version": "15",
                "app_version": "0.1.0"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        // Wrong peer trying valid invite gets 403, and invite remains valid for intended peer
        let (st, _, _) = send_router_req(
            &router,
            PHONE2_IP,
            Method::POST,
            "/api/v1/enroll",
            vec![("Authorization", &format!("Invite {second_secret}"))],
            Some(json!({
                "id": Uuid::new_v4().hyphenated().to_string(),
                "device_secret": random_b64_32(),
                "display_name": "Wrong",
                "android_version": "15",
                "app_version": "0.1.0"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // Concurrent invite redemption: 4 concurrent tasks with same invite -> 1 wins (201), 3 lose (401)
        let mut tasks = Vec::new();
        let mut creds = Vec::new();
        for i in 0..4 {
            let r = router.clone();
            let sec = second_secret.clone();
            let dev_id = Uuid::new_v4().hyphenated().to_string();
            let dev_sec = random_b64_32();
            creds.push((dev_id.clone(), dev_sec.clone()));
            tasks.push(tokio::spawn(async move {
                let auth = format!("Invite {sec}");
                let (st, _, _) = send_router_req(
                    &r,
                    PHONE1_IP,
                    Method::POST,
                    "/api/v1/enroll",
                    vec![("Authorization", &auth)],
                    Some(json!({
                        "id": dev_id,
                        "device_secret": dev_sec,
                        "display_name": format!("Concurrent {i}"),
                        "android_version": "15",
                        "app_version": "0.1.0"
                    })),
                )
                .await;
                (st, i)
            }));
        }
        let mut created_idx = None;
        let mut rejected = 0;
        for t in tasks {
            let (st, idx) = t.await.unwrap();
            if st == StatusCode::CREATED {
                assert!(created_idx.is_none(), "multiple concurrent enrollments succeeded");
                created_idx = Some(idx);
            } else {
                assert_eq!(st, StatusCode::UNAUTHORIZED);
                rejected += 1;
            }
        }
        let winner = created_idx.expect("one enrollment must succeed");
        assert_eq!(rejected, 3);

        // Enrolling rate limit: 6th attempt from PHONE1_IP within 1 min hits 429 + Retry-After
        // (we already made 1 + 4 = 5 attempts on PHONE1_IP)
        let (st, hdrs, _) = send_router_req(
            &router,
            PHONE1_IP,
            Method::POST,
            "/api/v1/enroll",
            vec![("Authorization", &format!("Invite {second_secret}"))],
            Some(json!({
                "id": Uuid::new_v4().hyphenated().to_string(),
                "device_secret": random_b64_32(),
                "display_name": "Rate Limited",
                "android_version": "15",
                "app_version": "0.1.0"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
        assert!(hdrs.get(header::RETRY_AFTER).is_some());

        // Max 8 live grants limit
        for k in 0..8 {
            let (st, _, _) = send_router_req(
                &router,
                OWNER_IP,
                Method::POST,
                "/api/v1/admin/invitations",
                vec![("X-Private-Photos-Client", "admin-v1")],
                Some(json!({ "peer_id": format!("extra-peer-{k}") })),
            )
            .await;
            assert_eq!(st, StatusCode::CREATED);
        }
        let (st, hdrs, _) = send_router_req(
            &router,
            OWNER_IP,
            Method::POST,
            "/api/v1/admin/invitations",
            vec![("X-Private-Photos-Client", "admin-v1")],
            Some(json!({ "peer_id": "extra-peer-9th" })),
        )
        .await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
        assert!(hdrs.get(header::RETRY_AFTER).is_some());

        // Issue a pending invite for PHONE2_NODE before simulated restart
        let (st, _, pending_inv) = send_router_req(
            &router,
            OWNER_IP,
            Method::POST,
            "/api/v1/admin/invitations",
            vec![("X-Private-Photos-Client", "admin-v1")],
            Some(json!({ "peer_id": "extra-peer-0" })), // replacing existing slot succeeds
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);

        // Also issue invite for PHONE2? We have 8 live slots full; wait: let's issue for PHONE2 by replacing one
        let (p_id, p_sec) = creds[winner].clone();
        (p_id, p_sec, pending_inv["invite"].as_str().unwrap().to_string())
    };

    // Simulated server restart on same data_root
    let resolver2 = make_multi_peer_resolver();
    resolver2.insert_peer(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 77)), "extra-peer-0");
    let state2 = build_app_state(cfg, resolver2).await.unwrap();
    let router2 = build_router(state2);

    // Enrolled device credential persists across restart
    let (st, _, _) = send_router_req(
        &router2,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status",
        vec![("Authorization", &format!("Bearer {p1_id}.{p1_secret}"))],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Unredeemed invitation is invalidated across restart
    let (st, _, _) = send_router_req(
        &router2,
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 77)),
        Method::POST,
        "/api/v1/enroll",
        vec![("Authorization", &format!("Invite {stale_invite}"))],
        Some(json!({
            "id": Uuid::new_v4().hyphenated().to_string(),
            "device_secret": random_b64_32(),
            "display_name": "Post Restart",
            "android_version": "15",
            "app_version": "0.1.0"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn revocation_replay_report_pagination_overview_and_settings() {
    let dir = TempDir::new().unwrap();
    let (cert_path, key_path, _) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert_path, &key_path, Uuid::new_v4());
    let resolver = make_multi_peer_resolver();
    let state = build_app_state(cfg, resolver).await.unwrap();
    let router = build_router(state);

    let (p1_id, p1_secret) = enroll_device(&router, PHONE1_IP, PHONE1_NODE, "Phone One").await;
    let p1_bearer = format!("Bearer {p1_id}.{p1_secret}");
    let (_p2_id, _p2_secret) = enroll_device(&router, PHONE2_IP, PHONE2_NODE, "Phone Two").await;

    // Device report updates DB
    let (st, _, _) = send_router_req(
        &router,
        PHONE1_IP,
        Method::PUT,
        "/api/v1/device/report",
        vec![("Authorization", &p1_bearer)],
        Some(json!({
            "state": "enabled",
            "pending": 12,
            "blocked": 1,
            "last_error": "permission",
            "android_version": "15",
            "app_version": "0.1.1"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Pagination on /admin/devices (limit=1 across 2 devices)
    let (st, _, page1) = send_router_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/devices?limit=1",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(page1["items"].as_array().unwrap().len(), 1);
    let cursor = page1["next_cursor"].as_str().unwrap();

    let (st, _, page2) = send_router_req(
        &router,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/devices?limit=1&cursor={cursor}"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(page2["items"].as_array().unwrap().len(), 1);
    assert_ne!(page1["items"][0]["id"], page2["items"][0]["id"]);
    assert!(page2["next_cursor"].is_null());

    // Find Phone One in devices and confirm report snapshot persisted
    let p1_row = page1["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(page2["items"].as_array().unwrap().iter())
        .find(|d| d["id"] == p1_id)
        .unwrap();
    assert_eq!(p1_row["reported_state"], "enabled");
    assert_eq!(p1_row["reported_pending"], 12);
    assert_eq!(p1_row["reported_blocked"], 1);
    assert_eq!(p1_row["reported_error"], "permission");
    assert_eq!(p1_row["app_version"], "0.1.1");

    // Overview reflects 2 active recent devices
    let (st, _, ov) = send_router_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/overview",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ov["device_count"], 2);
    assert_eq!(ov["recent_device_count"], 2);
    assert_eq!(ov["health"], "ready");

    // Revoke Phone One (requires empty object `{}`)
    let (st, _, _) = send_router_req(
        &router,
        OWNER_IP,
        Method::PUT,
        &format!("/api/v1/admin/devices/{p1_id}/revocation"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({ "unexpected": true })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let (st, _, rev1) = send_router_req(
        &router,
        OWNER_IP,
        Method::PUT,
        &format!("/api/v1/admin/devices/{p1_id}/revocation"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rev1["auth_status"], "revoked");
    let first_revoked_at = rev1["revoked_at"].as_str().unwrap().to_string();

    // Replaying revocation preserves original revoked_at timestamp
    let (st, _, rev2) = send_router_req(
        &router,
        OWNER_IP,
        Method::PUT,
        &format!("/api/v1/admin/devices/{p1_id}/revocation"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rev2["revoked_at"], first_revoked_at);

    // Revoked phone replays bearer token -> 403 revoked across device & health routes
    for (method, path, body) in [
        (Method::GET, "/api/v1/device/status", None),
        (
            Method::PUT,
            "/api/v1/device/report",
            Some(json!({
                "state": "enabled",
                "pending": 0,
                "blocked": 0,
                "android_version": "15",
                "app_version": "0.1.1"
            })),
        ),
        (Method::GET, "/api/v1/health", None),
    ] {
        let (st, _, err_json) = send_router_req(
            &router,
            PHONE1_IP,
            method,
            path,
            vec![("Authorization", &p1_bearer)],
            body,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(err_json["error"]["code"], "revoked");
    }

    // Revoked peer can re-enroll with a new invite, ID, and secret
    let (p1_new_id, p1_new_secret) =
        enroll_device(&router, PHONE1_IP, PHONE1_NODE, "Phone One Re-enrolled").await;
    assert_ne!(p1_new_id, p1_id);
    let p1_new_bearer = format!("Bearer {p1_new_id}.{p1_new_secret}");

    // Settings concurrency & device status evaluation
    let (st, _, settings) = send_router_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/settings",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(settings["version"], 1);

    let (st, _, updated) = send_router_req(
        &router,
        OWNER_IP,
        Method::PUT,
        "/api/v1/admin/settings",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({
            "quota_bytes": 18_000_000_000_i64,
            "reserve_bytes": 4_000_000_000_i64,
            "max_file_bytes": 10_000_000_i64,
            "accepting": false,
            "version": 1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(updated["version"], 2);
    assert_eq!(updated["accepting"], false);

    // Stale version update returns 409 version_conflict
    let (st, _, conflict) = send_router_req(
        &router,
        OWNER_IP,
        Method::PUT,
        "/api/v1/admin/settings",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({
            "quota_bytes": 18_000_000_000_i64,
            "reserve_bytes": 4_000_000_000_i64,
            "max_file_bytes": 10_000_000_i64,
            "accepting": true,
            "version": 1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(conflict["error"]["code"], "version_conflict");

    // Phone status reflects owner_paused
    let (st, _, dev_st) = send_router_req(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status",
        vec![("Authorization", &p1_new_bearer)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dev_st["accepting"], false);
    assert_eq!(dev_st["reason"], "owner_paused");

    // Re-enable accepting, then check size_bytes > max_file_bytes -> reason too_large
    let (st, _, _) = send_router_req(
        &router,
        OWNER_IP,
        Method::PUT,
        "/api/v1/admin/settings",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({
            "quota_bytes": 18_000_000_000_i64,
            "reserve_bytes": 4_000_000_000_i64,
            "max_file_bytes": 10_000_000_i64,
            "accepting": true,
            "version": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, dev_st_large) = send_router_req(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status?size_bytes=20000000",
        vec![("Authorization", &p1_new_bearer)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dev_st_large["accepting"], false);
    assert_eq!(dev_st_large["reason"], "too_large");

    // size_bytes above hard cap 67108864 -> 400
    let (st, _, _) = send_router_req(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status?size_bytes=70000000",
        vec![("Authorization", &p1_new_bearer)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tailscale_localapi_whois_parser_and_http_stream_client() {
    let valid_json = br#"{
        "Node": {
            "ID": 123456,
            "StableID": "nAbCdEf12345",
            "Name": "pixel.tailnet.ts.net.",
            "Addresses": ["100.64.0.21/32", "fd7a:115c:a1e0::21/128"]
        },
        "UserProfile": { "ID": 99, "LoginName": "owner@example.com" },
        "CapMap": {}
    }"#;

    let v4_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 21)), 51234);
    let info = parse_whois_response(valid_json, v4_peer).unwrap();
    assert_eq!(info.stable_id, "nAbCdEf12345");

    let v6_peer = SocketAddr::new(
        IpAddr::V6("fd7a:115c:a1e0::21".parse::<Ipv6Addr>().unwrap()),
        51234,
    );
    let info_v6 = parse_whois_response(valid_json, v6_peer).unwrap();
    assert_eq!(info_v6.stable_id, "nAbCdEf12345");

    // Subnet-router / forwarded IP not in Node.Addresses must fail
    let forwarded_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 55)), 51234);
    let err = parse_whois_response(valid_json, forwarded_peer).unwrap_err();
    assert!(matches!(err, PeerLookupError::ForwardedOrUnboundPeer));

    // Exercise resolve_over_http_stream with chunked HTTP/1.1 LocalAPI response
    let (client_io, mut server_io) = tokio::io::duplex(4096);
    let body = String::from_utf8_lossy(valid_json);
    let chunk_hex = format!("{:x}", body.len());
    let server_task = tokio::spawn(async move {
        let mut req_buf = [0u8; 512];
        let _ = tokio::io::AsyncReadExt::read(&mut server_io, &mut req_buf).await.unwrap();
        let req_str = String::from_utf8_lossy(&req_buf);
        assert!(req_str.starts_with("GET /localapi/v0/whois?addr=100.64.0.21%3A51234 HTTP/1.1"));
        assert!(req_str.contains("Host: local-tailscaled.sock"));
        let resp = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{chunk_hex}\r\n{body}\r\n0\r\n\r\n"
        );
        server_io.write_all(resp.as_bytes()).await.unwrap();
        server_io.shutdown().await.unwrap();
    });

    let resolved = resolve_over_http_stream(client_io, v4_peer).await.unwrap();
    assert_eq!(resolved.stable_id, "nAbCdEf12345");
    server_task.await.unwrap();
}

#[derive(Clone)]
struct BufferWriter(Arc<Mutex<Vec<u8>>>);

impl<'a> MakeWriter<'a> for BufferWriter {
    type Writer = BufferGuard;

    fn make_writer(&'a self) -> Self::Writer {
        BufferGuard(self.0.clone())
    }
}

struct BufferGuard(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for BufferGuard {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn shared_log_buffer() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOG_BUF: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOG_BUF.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(BufferWriter(buf.clone()))
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        buf
    })
}

#[tokio::test]
async fn tracing_logs_and_errors_redact_secrets() {
    let log_buf = shared_log_buffer();
    let start_offset = log_buf.lock().unwrap().len();

    let dir = TempDir::new().unwrap();
    let (cert_path, key_path, _) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert_path, &key_path, Uuid::new_v4());
    let resolver = make_multi_peer_resolver();
    let state = build_app_state(cfg, resolver).await.unwrap();
    let router = build_router(state);

    let (_, _, inv_json) = send_router_req(
        &router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({ "peer_id": PHONE1_NODE })),
    )
    .await;
    let invite_secret = inv_json["invite"].as_str().unwrap().to_string();

    let device_id = Uuid::new_v4().hyphenated().to_string();
    let device_secret = random_b64_32();
    let _ = send_router_req(
        &router,
        PHONE1_IP,
        Method::POST,
        "/api/v1/enroll",
        vec![("Authorization", &format!("Invite {invite_secret}"))],
        Some(json!({
            "id": device_id,
            "device_secret": device_secret,
            "display_name": "SecretNameCheck",
            "android_version": "15",
            "app_version": "0.1.0"
        })),
    )
    .await;

    let _ = send_router_req(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status?size_bytes=1234",
        vec![("Authorization", &format!("Bearer {device_id}.{device_secret}"))],
        None,
    )
    .await;

    // Trigger an error and verify error envelope structure & redaction
    let (err_st, _, err_json) = send_router_req(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status",
        vec![("Authorization", "Bearer bad-token-value")],
        None,
    )
    .await;
    assert_eq!(err_st, StatusCode::UNAUTHORIZED);
    assert_eq!(err_json["error"]["code"], "invalid_credential");
    assert!(Uuid::parse_str(err_json["error"]["request_id"].as_str().unwrap()).is_ok());
    let err_str = serde_json::to_string(&err_json).unwrap();
    assert!(!err_str.contains("bad-token-value"));
    assert!(!err_str.contains(&dir.path().display().to_string()));

    let logs = {
        let guard = log_buf.lock().unwrap();
        String::from_utf8(guard[start_offset..].to_vec()).unwrap()
    };
    assert!(!logs.contains(&invite_secret), "invite secret leaked in logs");
    assert!(!logs.contains(&device_secret), "device secret leaked in logs");
    assert!(!logs.contains("SecretNameCheck"), "display name leaked in logs");
    assert!(!logs.contains("size_bytes=1234"), "query string leaked in logs");
    assert!(!logs.contains("bad-token-value"), "bearer token leaked in logs");
    assert!(logs.contains("http_request"));
    assert!(logs.contains("request_id"));
}

#[tokio::test]
async fn config_file_loading_and_edge_error_cases() {
    let _ = shared_log_buffer();
    let dir = TempDir::new().unwrap();
    let (cert_path, key_path, _) = write_test_tls_certs(dir.path());
    let data_root = dir.path().join("data");
    let config_file = dir.path().join("config.json");
    std::fs::write(
        &config_file,
        serde_json::to_vec(&json!({
            "bind_addrs": ["100.64.0.50:8443"],
            "service_hostname": TEST_HOSTNAME,
            "owner_node_id": OWNER_NODE,
            "allowed_origins": [TEST_ORIGIN],
            "recovery_epoch": Uuid::new_v4().hyphenated().to_string(),
            "data_root": data_root,
            "tls_cert_path": cert_path,
            "tls_key_path": key_path,
            "allow_loopback_bind": false
        }))
        .unwrap(),
    )
    .unwrap();
    let loaded = AppConfig::from_json_file(&config_file).unwrap();
    assert_eq!(loaded.bind_addrs[0].port(), 8443);

    // Reject unknown field in config.json
    let bad_config_file = dir.path().join("bad_config.json");
    std::fs::write(
        &bad_config_file,
        serde_json::to_vec(&json!({
            "bind_addrs": ["0.0.0.0:8443"],
            "service_hostname": TEST_HOSTNAME,
            "owner_node_id": OWNER_NODE,
            "allowed_origins": [TEST_ORIGIN],
            "recovery_epoch": Uuid::new_v4().hyphenated().to_string(),
            "data_root": dir.path().join("bad_data"),
            "tls_cert_path": cert_path,
            "tls_key_path": key_path
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(AppConfig::from_json_file(&bad_config_file).is_err());

    let cfg = make_test_config(dir.path(), &cert_path, &key_path, Uuid::new_v4());
    let resolver = make_multi_peer_resolver();
    let state = build_app_state(cfg, resolver).await.unwrap();
    let router = build_router(state);

    // Owner cannot invite itself
    let (st, _, _) = send_router_req(
        &router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({ "peer_id": OWNER_NODE })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Enroll Phone 1, then inviting Phone 1 again gives 409 already_enrolled
    let (_p1_id, _) = enroll_device(&router, PHONE1_IP, PHONE1_NODE, "Phone One").await;
    let (st, _, err_json) = send_router_req(
        &router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({ "peer_id": PHONE1_NODE })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(err_json["error"]["code"], "already_enrolled");

    // Revoking unknown UUID returns 404 not_found
    let missing_id = Uuid::new_v4().hyphenated().to_string();
    let (st, _, _) = send_router_req(
        &router,
        OWNER_IP,
        Method::PUT,
        &format!("/api/v1/admin/devices/{missing_id}/revocation"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Settings below MVP reserve floor (4_000_000_000) fail with 422 invalid_policy
    let (st, _, err_json) = send_router_req(
        &router,
        OWNER_IP,
        Method::PUT,
        "/api/v1/admin/settings",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({
            "quota_bytes": 18_000_000_000_i64,
            "reserve_bytes": 1_000_000_000_i64,
            "max_file_bytes": 67_108_864_i64,
            "accepting": true,
            "version": 1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err_json["error"]["code"], "invalid_policy");
}

#[tokio::test]
async fn http_json_bounds_405_isolation_fetch_mode_and_cursor_validation() {
    let _ = shared_log_buffer();
    let dir = TempDir::new().unwrap();
    let (cert_path, key_path, _) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert_path, &key_path, Uuid::new_v4());
    let resolver = make_multi_peer_resolver();
    let state = build_app_state(cfg, resolver).await.unwrap();
    let router = build_router(state);

    let (p1_id, p1_secret) = enroll_device(&router, PHONE1_IP, PHONE1_NODE, "Pixel 1").await;
    let p1_bearer = format!("Bearer {p1_id}.{p1_secret}");

    // 1. 8 KiB JSON body cap -> 413 too_large
    let oversized_name = "a".repeat(9000);
    let oversized_body = Bytes::from(
        serde_json::to_vec(&json!({ "peer_id": oversized_name })).unwrap(),
    );
    let (st, _, err_json) = send_router_raw(
        &router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        vec![
            ("X-Private-Photos-Client", "admin-v1"),
            ("Content-Type", "application/json"),
        ],
        oversized_body,
    )
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(err_json["error"]["code"], "too_large");

    // 2. Malformed JSON syntax -> 400 bad_request
    let (st, _, err_json) = send_router_raw(
        &router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        vec![
            ("X-Private-Photos-Client", "admin-v1"),
            ("Content-Type", "application/json"),
        ],
        Bytes::from_static(b"{not-valid-json"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err_json["error"]["code"], "bad_request");

    // 3. Method not allowed isolation:
    // Authorized owner gets 405 JSON envelope on unsupported method; unauthorized phone gets 403 forbidden
    let (st, _, err_json) = send_router_req(
        &router,
        OWNER_IP,
        Method::DELETE,
        "/api/v1/admin/devices",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(err_json["error"]["code"], "method_not_allowed");

    let (st, _, err_json) = send_router_req(
        &router,
        PHONE1_IP,
        Method::DELETE,
        "/api/v1/admin/devices",
        vec![
            ("Authorization", &p1_bearer),
            ("X-Private-Photos-Client", "admin-v1"),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(err_json["error"]["code"], "forbidden");

    let (st, _, err_json) = send_router_req(
        &router,
        PHONE1_IP,
        Method::POST,
        "/api/v1/device/status",
        vec![("Authorization", &p1_bearer)],
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(err_json["error"]["code"], "method_not_allowed");

    let (st, _, err_json) = send_router_req(
        &router,
        OTHER_IP,
        Method::POST,
        "/api/v1/device/status",
        vec![],
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(err_json["error"]["code"], "invalid_credential");

    // Unauthorized DELETE on /health and /enroll must fail auth before 405
    let (st, _, _) = send_router_req(&router, OTHER_IP, Method::DELETE, "/api/v1/health", vec![], None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send_router_req(&router, OTHER_IP, Method::DELETE, "/api/v1/enroll", vec![], None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 4. Sec-Fetch-Mode navigate / no-cors rejected when Origin omitted
    for mode in ["navigate", "no-cors"] {
        let (st, _, _) = send_router_req(
            &router,
            OWNER_IP,
            Method::GET,
            "/api/v1/admin/devices",
            vec![
                ("X-Private-Photos-Client", "admin-v1"),
                ("Sec-Fetch-Site", "same-origin"),
                ("Sec-Fetch-Mode", mode),
            ],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }

    // Sec-Fetch-Site same-origin with cors mode allowed
    let (st, _, _) = send_router_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/devices",
        vec![
            ("X-Private-Photos-Client", "admin-v1"),
            ("Sec-Fetch-Site", "same-origin"),
            ("Sec-Fetch-Mode", "cors"),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 5. Cursor / limit bounds and negative report fields
    for bad_q in ["limit=0", "limit=101", "cursor=not_valid_base64!"] {
        let (st, _, _) = send_router_req(
            &router,
            OWNER_IP,
            Method::GET,
            &format!("/api/v1/admin/devices?{bad_q}"),
            vec![("X-Private-Photos-Client", "admin-v1")],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 on {bad_q}");
    }

    let (st, _, _) = send_router_req(
        &router,
        PHONE1_IP,
        Method::PUT,
        "/api/v1/device/report",
        vec![("Authorization", &p1_bearer)],
        Some(json!({
            "state": "enabled",
            "pending": -1,
            "blocked": 0,
            "android_version": "15",
            "app_version": "0.1.0"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn device_and_admin_rate_limits_enforced_with_retry_after() {
    let _ = shared_log_buffer();
    let dir = TempDir::new().unwrap();
    let (cert_path, key_path, _) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert_path, &key_path, Uuid::new_v4());
    let resolver = make_multi_peer_resolver();
    let state = build_app_state(cfg, resolver).await.unwrap();
    let router = build_router(state);

    let (p1_id, p1_secret) = enroll_device(&router, PHONE1_IP, PHONE1_NODE, "Rate Phone").await;
    let p1_bearer = format!("Bearer {p1_id}.{p1_secret}");

    // Device bucket allows 60/min; 61st returns 429 + Retry-After
    for _ in 0..60 {
        let (st, _, _) = send_router_req(
            &router,
            PHONE1_IP,
            Method::GET,
            "/api/v1/device/status",
            vec![("Authorization", &p1_bearer)],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, hdrs, err_json) = send_router_req(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status",
        vec![("Authorization", &p1_bearer)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(err_json["error"]["code"], "rate_limited");
    assert!(hdrs.get(header::RETRY_AFTER).is_some());

    // Admin bucket allows 120/min (note: 1 POST /admin/invitations was already used above by enroll_device)
    for _ in 0..119 {
        let (st, _, _) = send_router_req(
            &router,
            OWNER_IP,
            Method::GET,
            "/api/v1/admin/settings",
            vec![("X-Private-Photos-Client", "admin-v1")],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, hdrs, err_json) = send_router_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/settings",
        vec![
            ("X-Private-Photos-Client", "admin-v1"),
            ("Origin", TEST_ORIGIN),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(err_json["error"]["code"], "rate_limited");
    assert!(hdrs.get(header::RETRY_AFTER).is_some());
    assert_eq!(hdrs.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(), TEST_ORIGIN);
}

#[tokio::test]
async fn tls_http2_and_invalid_host_rejected_over_network() {
    let _ = shared_log_buffer();
    let dir = TempDir::new().unwrap();
    let (cert_path, key_path, cert_der) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert_path, &key_path, Uuid::new_v4());
    let resolver = Arc::new(StubPeerResolver::new());
    resolver.insert_peer(IpAddr::V4(Ipv4Addr::LOCALHOST), OWNER_NODE);

    let state = build_app_state(cfg, resolver).await.unwrap();
    let router = build_router(state.clone());
    let server = BoundTlsServer::bind(state, router).await.unwrap();
    let addr = server.local_addrs[0];

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let srv_handle = tokio::spawn(async move {
        server.serve(shutdown_rx).await;
    });

    // Connect using TLS ALPN h2 + hyper HTTP/2 client
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(cert_der))
        .unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut client_cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client_cfg.alpn_protocols = vec![b"h2".to_vec()];
    let connector = TlsConnector::from(Arc::new(client_cfg));

    let tcp = TcpStream::connect(addr).await.unwrap();
    let sni = ServerName::try_from(TEST_HOSTNAME.to_string()).unwrap();
    let tls = connector.connect(sni, tcp).await.unwrap();
    let io = hyper_util::rt::TokioIo::new(tls);

    let (mut sender, conn) =
        hyper::client::conn::http2::handshake(hyper_util::rt::TokioExecutor::new(), io)
            .await
            .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });

    // Valid HTTP/2 request
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("https://{TEST_HOSTNAME}:{}/api/v1/health", addr.port()))
        .header("X-Private-Photos-Client", "admin-v1")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Invalid authority/host rejected over HTTP/2
    let bad_req = Request::builder()
        .method(Method::GET)
        .uri(format!("https://evil.example:{}/api/v1/health", addr.port()))
        .header("X-Private-Photos-Client", "admin-v1")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let bad_resp = sender.send_request(bad_req).await.unwrap();
    assert_eq!(bad_resp.status(), StatusCode::FORBIDDEN);

    // HTTP/2 GET with non-empty body rejected with 400
    let body_get_req = Request::builder()
        .method(Method::GET)
        .uri(format!("https://{TEST_HOSTNAME}:{}/api/v1/health", addr.port()))
        .header("X-Private-Photos-Client", "admin-v1")
        .body(Full::new(Bytes::from_static(b"x")))
        .unwrap();
    let body_get_resp = sender.send_request(body_get_req).await.unwrap();
    assert_eq!(body_get_resp.status(), StatusCode::BAD_REQUEST);

    let _ = shutdown_tx.send(true);
    let _ = srv_handle.await;
}
