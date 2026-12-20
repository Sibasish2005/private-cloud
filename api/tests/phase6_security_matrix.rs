use std::io::Cursor;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use http::{header, Method, Request, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Bytes;
use image::{ImageBuffer, ImageFormat, Rgb, RgbImage};
use rand::rngs::OsRng;
use rand::RngCore;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tower::ServiceExt;
use tracing_subscriber::fmt::MakeWriter;
use uuid::Uuid;

use private_photos_api::auth::PeerConnInfo;
use private_photos_api::build_app_state;
use private_photos_api::config::AppConfig;
use private_photos_api::models::{encode_sha256_lowercase_hex, now_utc_ms};
use private_photos_api::peer::StubPeerResolver;
use private_photos_api::recovery::{
    export_recovery_set, restore_from_recovery_set, scrub_storage, RestoreOptions,
};
use private_photos_api::routes::build_router;
use private_photos_api::storage::derive_storage_key;

const TEST_HOSTNAME: &str = "photos.test.ts.net";
const TEST_ORIGIN: &str = "https://dashboard.example.test";
const OWNER_NODE: &str = "owner-laptop-node-1";
const PHONE1_NODE: &str = "phone-pixel-node-1";
const PHONE2_NODE: &str = "phone-pixel-node-2";
const OTHER_NODE: &str = "unapproved-node-1";

const OWNER_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 10));
const PHONE1_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 21));
const PHONE2_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 22));
const OTHER_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 99));
const UNKNOWN_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 200));
const DAEMON_FAIL_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 201));
const FORWARDED_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 77));

fn write_test_certs(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let cert = rcgen::generate_simple_self_signed(vec![TEST_HOSTNAME.to_string()]).unwrap();
    let cert_path = dir.join("server.crt.pem");
    let key_path = dir.join("server.key.pem");
    std::fs::write(&cert_path, cert.cert.pem()).unwrap();
    std::fs::write(&key_path, cert.key_pair.serialize_pem()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    (cert_path, key_path)
}

fn make_config(root: &Path, epoch: Uuid, web_dir: Option<&Path>) -> AppConfig {
    let (cert_path, key_path) = write_test_certs(root);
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
        tls_cert_path: cert_path,
        tls_key_path: key_path,
        tailscaled_socket_path: root.join("tailscaled.sock"),
        allow_loopback_bind: true,
        allow_public_devices: false,
        allow_open_enroll: false,
        web_dist_dir: web_dir.map(Path::to_path_buf),
    };
    cfg.validate().unwrap();
    cfg
}

fn make_resolver() -> Arc<StubPeerResolver> {
    let r = Arc::new(StubPeerResolver::new());
    r.insert_peer(OWNER_IP, OWNER_NODE);
    r.insert_peer(PHONE1_IP, PHONE1_NODE);
    r.insert_peer(PHONE2_IP, PHONE2_NODE);
    r.insert_peer(OTHER_IP, OTHER_NODE);
    r.set_unavailable(DAEMON_FAIL_IP);
    r.insert_forwarded_peer(FORWARDED_IP, OWNER_NODE, OWNER_IP);
    r
}

fn random_b64_32() -> String {
    let mut b = [0u8; 32];
    OsRng.fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

fn make_png(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let img: RgbImage = ImageBuffer::from_fn(w, h, |x, y| {
        Rgb([seed, (x % 256) as u8, (y % 256) as u8])
    });
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png).unwrap();
    out.into_inner()
}

fn make_jpeg(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let img: RgbImage = ImageBuffer::from_fn(w, h, |x, y| {
        Rgb([(x as u8).wrapping_add(seed), (y % 256) as u8, seed])
    });
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

fn build_multipart_body(boundary: &str, parts: Vec<(&str, Option<&str>, &[u8])>) -> Bytes {
    let mut buf = Vec::new();
    for (name, content_type, data) in parts {
        buf.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        buf.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n").as_bytes(),
        );
        if let Some(ct) = content_type {
            buf.extend_from_slice(format!("Content-Type: {ct}\r\n").as_bytes());
        }
        buf.extend_from_slice(b"\r\n");
        buf.extend_from_slice(data);
        buf.extend_from_slice(b"\r\n");
    }
    buf.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    Bytes::from(buf)
}

async fn send_req(
    router: &axum::Router,
    peer_ip: IpAddr,
    method: Method,
    uri: &str,
    headers: Vec<(&str, &str)>,
    body: Bytes,
) -> (StatusCode, http::HeaderMap, Bytes) {
    let mut builder = Request::builder().method(method).uri(uri);
    let has_host = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host"));
    if !has_host {
        builder = builder.header("Host", TEST_HOSTNAME);
    }
    let has_ct = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    if !body.is_empty() && !has_ct {
        builder = builder.header("Content-Type", "application/json");
    }
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let mut req = builder.body(axum::body::Body::from(body)).unwrap();
    req.extensions_mut()
        .insert(PeerConnInfo(SocketAddr::new(peer_ip, 50500)));
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let hdrs = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, hdrs, bytes)
}

async fn send_json(
    router: &axum::Router,
    peer_ip: IpAddr,
    method: Method,
    uri: &str,
    headers: Vec<(&str, &str)>,
    body: Option<Value>,
) -> (StatusCode, http::HeaderMap, Value) {
    let bytes = match body {
        Some(v) => Bytes::from(serde_json::to_vec(&v).unwrap()),
        None => Bytes::new(),
    };
    let (st, hdrs, raw) = send_req(router, peer_ip, method, uri, headers, bytes).await;
    let val = if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).to_string()))
    };
    (st, hdrs, val)
}

async fn enroll(router: &axum::Router, ip: IpAddr, peer_id: &str, name: &str) -> (String, String) {
    let (st, _, inv) = send_json(
        router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({ "peer_id": peer_id })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let invite = inv["invite"].as_str().unwrap().to_string();

    let id = Uuid::new_v4().hyphenated().to_string();
    let secret = random_b64_32();
    let (st, _, _) = send_json(
        router,
        ip,
        Method::POST,
        "/api/v1/enroll",
        vec![("Authorization", &format!("Invite {invite}"))],
        Some(json!({
            "id": id,
            "device_secret": secret,
            "display_name": name,
            "android_version": "15",
            "app_version": "0.1.0",
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    (id.clone(), format!("Bearer {id}.{secret}"))
}

#[allow(clippy::too_many_arguments)]
async fn upload_photo(
    router: &axum::Router,
    ip: IpAddr,
    bearer: &str,
    source_key: &str,
    filename: &str,
    folder: &str,
    mime_type: &str,
    bytes: &[u8],
) -> (StatusCode, Value) {
    let sha = encode_sha256_lowercase_hex(&Sha256::digest(bytes));
    let meta = serde_json::to_vec(&json!({
        "filename": filename,
        "folder": folder,
        "captured_at": "2026-12-01T10:00:00Z",
        "size_bytes": bytes.len(),
        "sha256": sha,
        "mime_type": mime_type,
    }))
    .unwrap();
    let boundary = "phase6boundary";
    let body = build_multipart_body(
        boundary,
        vec![
            ("meta", Some("application/json"), &meta),
            ("file", Some(mime_type), bytes),
        ],
    );
    let ct = format!("multipart/form-data; boundary={boundary}");
    let path = format!("/api/v1/device/backups/{source_key}");
    let (st, _, raw) = send_req(
        router,
        ip,
        Method::PUT,
        &path,
        vec![("Authorization", bearer), ("Content-Type", &ct)],
        body,
    )
    .await;
    let val = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (st, val)
}

#[derive(Clone)]
struct SharedBufferWriter(Arc<Mutex<Vec<u8>>>);

impl<'a> MakeWriter<'a> for SharedBufferWriter {
    type Writer = BufferGuard;
    fn make_writer(&'a self) -> Self::Writer {
        BufferGuard(Arc::clone(&self.0))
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
        let writer = SharedBufferWriter(Arc::clone(&buf));
        let _ = tracing_subscriber::fmt()
            .json()
            .with_writer(writer)
            .with_target(false)
            .try_init();
        buf
    })
}

#[tokio::test]
async fn threat_matrix_enforces_roles_origins_headers_and_cross_device_isolation() {
    let dir = TempDir::new().unwrap();
    let web_dir = dir.path().join("web_dist");
    std::fs::create_dir_all(web_dir.join("assets")).unwrap();
    std::fs::write(web_dir.join("index.html"), "<html>ok</html>").unwrap();
    std::fs::write(web_dir.join("assets/app.js"), "console.log('ok')").unwrap();

    let cfg = make_config(dir.path(), Uuid::new_v4(), Some(&web_dir));
    let state = build_app_state(cfg, make_resolver()).await.unwrap();
    let router = build_router(Arc::clone(&state));

    let (_dev1_id, dev1_auth) = enroll(&router, PHONE1_IP, PHONE1_NODE, "Phone 1").await;
    let (dev2_id, dev2_auth) = enroll(&router, PHONE2_IP, PHONE2_NODE, "Phone 2").await;

    let png = make_png(24, 24, 9);
    let src2 = Uuid::new_v4().hyphenated().to_string();
    let (st, receipt2) = upload_photo(
        &router,
        PHONE2_IP,
        &dev2_auth,
        &src2,
        "p2.png",
        "Camera",
        "image/png",
        &png,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let image_id = receipt2["image_id"].as_str().unwrap();

    // 1. Unknown / daemon-unavailable / forwarded / unapproved tailnet peers are denied across ALL routes
    for bad_ip in [UNKNOWN_IP, DAEMON_FAIL_IP, FORWARDED_IP, OTHER_IP] {
        for (method, uri, hdrs) in [
            (Method::GET, "/api/v1/health", vec![("X-Private-Photos-Client", "admin-v1")]),
            (Method::GET, "/api/v1/device/status", vec![("Authorization", dev1_auth.as_str())]),
            (Method::GET, "/api/v1/admin/overview", vec![("X-Private-Photos-Client", "admin-v1")]),
            (Method::GET, "/", vec![]),
            (Method::GET, "/assets/app.js", vec![]),
        ] {
            let (code, headers, _) = send_json(&router, bad_ip, method, uri, hdrs, None).await;
            if bad_ip == DAEMON_FAIL_IP {
                assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(headers[header::RETRY_AFTER], "5");
            } else {
                assert_eq!(code, StatusCode::FORBIDDEN, "expected 403 for {bad_ip} on {uri}");
            }
        }
    }

    // 2. Enrolled Phone 1 cannot access ANY admin route, static dashboard asset, preview, or original
    let admin_endpoints = [
        (Method::GET, "/api/v1/admin/overview"),
        (Method::GET, "/api/v1/admin/devices"),
        (Method::GET, "/api/v1/admin/settings"),
        (Method::GET, "/api/v1/admin/storage"),
        (Method::GET, "/api/v1/admin/gallery"),
    ];
    for (method, uri) in admin_endpoints {
        let (code, _, _) = send_json(
            &router,
            PHONE1_IP,
            method,
            uri,
            vec![
                ("Authorization", &dev1_auth),
                ("X-Private-Photos-Client", "admin-v1"),
            ],
            None,
        )
        .await;
        assert_eq!(code, StatusCode::FORBIDDEN);
    }
    let preview_path = format!("/api/v1/admin/images/{image_id}/preview");
    let orig_path = format!("/api/v1/admin/images/{image_id}/original");
    for uri in [&preview_path, &orig_path, "/assets/app.js", "/"] {
        let (code, _, _) = send_req(
            &router,
            PHONE1_IP,
            Method::GET,
            uri,
            vec![("Authorization", &dev1_auth), ("X-Private-Photos-Client", "admin-v1")],
            Bytes::new(),
        )
        .await;
        assert_eq!(code, StatusCode::FORBIDDEN, "phone must be blocked from {uri}");
    }

    // 3. Tenant isolation: Phone 1 querying Phone 2's source_key gets 404; Phone 1 using Phone 2's token gets 403
    let (code, _, _) = send_json(
        &router,
        PHONE1_IP,
        Method::GET,
        &format!("/api/v1/device/backups/{src2}"),
        vec![("Authorization", &dev1_auth)],
        None,
    )
    .await;
    assert_eq!(code, StatusCode::NOT_FOUND);

    let (code, _, _) = send_json(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status",
        vec![("Authorization", &dev2_auth)],
        None,
    )
    .await;
    assert_eq!(code, StatusCode::FORBIDDEN);

    // 4. Duplicate Host header, untrusted Origin, disallowed preflight, and traversal attempts rejected
    let (code, _, _) = send_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/overview",
        vec![
            ("Host", TEST_HOSTNAME),
            ("Host", "attacker.example"),
            ("X-Private-Photos-Client", "admin-v1"),
        ],
        Bytes::new(),
    )
    .await;
    assert_eq!(code, StatusCode::FORBIDDEN);

    let (code, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/overview",
        vec![
            ("Origin", "https://evil.example"),
            ("X-Private-Photos-Client", "admin-v1"),
        ],
        None,
    )
    .await;
    assert_eq!(code, StatusCode::FORBIDDEN);

    let (code, _, _) = send_req(
        &router,
        OWNER_IP,
        Method::OPTIONS,
        "/api/v1/admin/settings",
        vec![
            ("Origin", TEST_ORIGIN),
            ("Access-Control-Request-Method", "DELETE"),
        ],
        Bytes::new(),
    )
    .await;
    assert_eq!(code, StatusCode::FORBIDDEN);

    let (code, _, _) = send_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/assets/%2e%2e/db/private_photos.sqlite",
        vec![],
        Bytes::new(),
    )
    .await;
    assert_eq!(code, StatusCode::NOT_FOUND);

    // 5. Revoke Phone 2 -> every /device/* endpoint returns 403 revoked
    let (code, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::PUT,
        &format!("/api/v1/admin/devices/{dev2_id}/revocation"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({})),
    )
    .await;
    assert_eq!(code, StatusCode::OK);

    let (code, _, err) = send_json(
        &router,
        PHONE2_IP,
        Method::GET,
        "/api/v1/device/status",
        vec![("Authorization", &dev2_auth)],
        None,
    )
    .await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    assert_eq!(err["error"]["code"], "revoked");
}

#[tokio::test]
async fn concurrent_races_invite_upload_settings_revoke_and_metadata_cap() {
    let dir = TempDir::new().unwrap();
    let cfg = make_config(dir.path(), Uuid::new_v4(), None);
    let state = build_app_state(cfg, make_resolver()).await.unwrap();
    let router = build_router(Arc::clone(&state));

    // Race 1: Concurrent invite redemption -> strictly 1 winner
    let (st, _, inv) = send_json(
        &router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({ "peer_id": PHONE1_NODE })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let invite_secret = inv["invite"].as_str().unwrap().to_string();

    let mut enroll_tasks = Vec::new();
    for i in 0..8 {
        let r = router.clone();
        let inv_s = invite_secret.clone();
        enroll_tasks.push(tokio::spawn(async move {
            let id = Uuid::new_v4().hyphenated().to_string();
            let sec = random_b64_32();
            let (st, _, _) = send_json(
                &r,
                PHONE1_IP,
                Method::POST,
                "/api/v1/enroll",
                vec![("Authorization", &format!("Invite {inv_s}"))],
                Some(json!({
                    "id": id,
                    "device_secret": sec,
                    "display_name": format!("Race Phone {i}"),
                    "android_version": "15",
                    "app_version": "0.1.0",
                })),
            )
            .await;
            (st, format!("Bearer {id}.{sec}"))
        }));
    }
    let mut created_auths = Vec::new();
    for h in enroll_tasks {
        let (st, bearer) = h.await.unwrap();
        if st == StatusCode::CREATED {
            created_auths.push(bearer);
        }
    }
    assert_eq!(created_auths.len(), 1);
    let auth1 = created_auths.pop().unwrap();
    let (_, auth2) = enroll(&router, PHONE2_IP, PHONE2_NODE, "Phone 2").await;

    // Race 2: Concurrent settings update -> strictly 1 succeeds, others 409 version_conflict
    let mut settings_tasks = Vec::new();
    for i in 0..6 {
        let r = router.clone();
        settings_tasks.push(tokio::spawn(async move {
            let (st, _, _) = send_json(
                &r,
                OWNER_IP,
                Method::PUT,
                "/api/v1/admin/settings",
                vec![("X-Private-Photos-Client", "admin-v1")],
                Some(json!({
                    "quota_bytes": 10_000_000_000i64 - i * 1000,
                    "reserve_bytes": 4_000_000_000i64,
                    "max_file_bytes": 67_108_864i64,
                    "accepting": true,
                    "version": 1,
                })),
            )
            .await;
            st
        }));
    }
    let mut ok_count = 0usize;
    let mut conflict_count = 0usize;
    for h in settings_tasks {
        match h.await.unwrap() {
            StatusCode::OK => ok_count += 1,
            StatusCode::CONFLICT => conflict_count += 1,
            other => panic!("unexpected settings status {other}"),
        }
    }
    assert_eq!(ok_count, 1);
    assert_eq!(conflict_count, 5);

    // Race 3: Concurrent identical bytes from two phones
    // Acquire ingest permit is 1 so one gets 201 and second gets either 201 or 429 busy; retry if busy to verify dedup
    let shared_png = make_png(32, 32, 44);
    let sk1 = Uuid::new_v4().hyphenated().to_string();
    let sk2 = Uuid::new_v4().hyphenated().to_string();
    let (r1, r2) = tokio::join!(
        upload_photo(&router, PHONE1_IP, &auth1, &sk1, "A.png", "Cam", "image/png", &shared_png),
        upload_photo(&router, PHONE2_IP, &auth2, &sk2, "B.png", "Cam", "image/png", &shared_png),
    );
    if r1.0 == StatusCode::TOO_MANY_REQUESTS {
        let (st_retry, _) = upload_photo(&router, PHONE1_IP, &auth1, &sk1, "A.png", "Cam", "image/png", &shared_png).await;
        assert_eq!(st_retry, StatusCode::CREATED);
    } else {
        assert_eq!(r1.0, StatusCode::CREATED);
    }
    if r2.0 == StatusCode::TOO_MANY_REQUESTS {
        let (st_retry, _) = upload_photo(&router, PHONE2_IP, &auth2, &sk2, "B.png", "Cam", "image/png", &shared_png).await;
        assert_eq!(st_retry, StatusCode::CREATED);
    } else {
        assert_eq!(r2.0, StatusCode::CREATED);
    }
    let (_, _, ov) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/overview",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(ov["verified_image_count"], 1);

    // Race 4: Racing revoke vs commit serialized cleanly by BEGIN IMMEDIATE
    let dev_race_id = Uuid::new_v4().hyphenated().to_string();
    state
        .db
        .insert_enrolled_device(&dev_race_id, "race-peer", &[5u8; 32], "Race", "15", "0.1.0", now_utc_ms())
        .await
        .unwrap();
    let img_bytes = b"race-bytes";
    let sha: [u8; 32] = Sha256::digest(img_bytes).into();
    let storage_key = derive_storage_key(&encode_sha256_lowercase_hex(&sha));

    let db_a = &state.db;
    let db_b = &state.db;
    let img_id = Uuid::new_v4().hyphenated().to_string();
    let rec_id = Uuid::new_v4().hyphenated().to_string();
    let src_k = Uuid::new_v4().hyphenated().to_string();
    let t_now = now_utc_ms();

    let (rev_res, commit_res) = tokio::join!(
        db_a.revoke_device(&dev_race_id, t_now),
        db_b.commit_backup_receipt(
            &rec_id,
            &img_id,
            &dev_race_id,
            &src_k,
            &sha,
            &storage_key,
            img_bytes.len() as i64,
            "image/png",
            16,
            16,
            "race.png",
            None,
            None,
            t_now + 1
        )
    );
    let rev_row = rev_res.unwrap().unwrap();
    assert_eq!(rev_row.auth_status, "revoked");
    // Invariant: if commit succeeded, it committed BEFORE revoke; after revoke finishes, no new commit can succeed!
    let late_commit = state
        .db
        .commit_backup_receipt(
            &Uuid::new_v4().hyphenated().to_string(),
            &Uuid::new_v4().hyphenated().to_string(),
            &dev_race_id,
            &Uuid::new_v4().hyphenated().to_string(),
            &[9u8; 32],
            &derive_storage_key(&encode_sha256_lowercase_hex(&[9u8; 32])),
            10,
            "image/png",
            10,
            10,
            "after.png",
            None,
            None,
            t_now + 2,
        )
        .await;
    assert!(late_commit.is_err());
    let _ = commit_res;

    // Metadata Concurrency Cap (16 permits)
    let mut held_permits = Vec::new();
    for _ in 0..16 {
        held_permits.push(state.admission.try_acquire_metadata().unwrap());
    }
    let (st, hdrs, body) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/overview",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error"]["code"], "busy");
    assert!(hdrs.get(header::RETRY_AFTER).is_some());

    held_permits.pop();
    let (st, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/overview",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn malformed_inputs_exhaustion_and_log_redaction() {
    let log_buf = shared_log_buffer();
    let dir = TempDir::new().unwrap();
    let cfg = make_config(dir.path(), Uuid::new_v4(), None);
    let state = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    let router = build_router(Arc::clone(&state));

    let (_dev_id, auth) = enroll(&router, PHONE1_IP, PHONE1_NODE, "Phone 1").await;

    let secret_filename = "SENSITIVE_PASSPORT_SCAN_2026.jpg";
    let secret_folder = "Private/Taxes_SecretFolder";
    let bogus_bytes = b"<html><script>alert(1)</script></html>";

    let (st, body) = upload_photo(
        &router,
        PHONE1_IP,
        &auth,
        &Uuid::new_v4().hyphenated().to_string(),
        secret_filename,
        secret_folder,
        "image/jpeg",
        bogus_bytes,
    )
    .await;
    assert_eq!(st, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let body_text = serde_json::to_string(&body).unwrap();
    assert!(!body_text.contains(secret_filename));
    assert!(!body_text.contains(secret_folder));

    // Crafted PNG claiming 20000x20000 pixels (400 MP > 64 MP ceiling) with valid CRC32
    let mut bomb_png = make_png(8, 8, 5);
    bomb_png[16..20].copy_from_slice(&20_000u32.to_be_bytes());
    bomb_png[20..24].copy_from_slice(&20_000u32.to_be_bytes());
    let mut crc = 0xFFFF_FFFFu32;
    for &b in &bomb_png[12..29] {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    crc ^= 0xFFFF_FFFF;
    bomb_png[29..33].copy_from_slice(&crc.to_be_bytes());
    let (st, err_bomb) = upload_photo(
        &router,
        PHONE1_IP,
        &auth,
        &Uuid::new_v4().hyphenated().to_string(),
        "bomb.png",
        "Camera",
        "image/png",
        &bomb_png,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err_bomb["error"]["code"], "invalid_image");

    // Reject path-traversal filename and gzip Content-Encoding
    let valid_jpg = make_jpeg(16, 16, 3);
    let (st, _) = upload_photo(
        &router,
        PHONE1_IP,
        &auth,
        &Uuid::new_v4().hyphenated().to_string(),
        "../evil.jpg",
        "Camera",
        "image/jpeg",
        &valid_jpg,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let (st, _, _) = send_req(
        &router,
        PHONE1_IP,
        Method::PUT,
        &format!("/api/v1/device/backups/{}", Uuid::new_v4().hyphenated()),
        vec![
            ("Authorization", &auth),
            ("Content-Type", "multipart/form-data; boundary=b"),
            ("Content-Encoding", "gzip"),
        ],
        Bytes::from_static(b"--b--\r\n"),
    )
    .await;
    assert_eq!(st, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // Exhaustion: Quota ceiling -> 507 while healthy reads keep working
    let (st, _) = upload_photo(
        &router,
        PHONE1_IP,
        &auth,
        &Uuid::new_v4().hyphenated().to_string(),
        "ok1.jpg",
        "Camera",
        "image/jpeg",
        &valid_jpg,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (_, _, cur_settings) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/settings",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    let version = cur_settings["version"].as_i64().unwrap();
    let cap_bytes = (valid_jpg.len() as i64) + 200;
    let (st, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::PUT,
        "/api/v1/admin/settings",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({
            "quota_bytes": cap_bytes,
            "reserve_bytes": 4_000_000_000i64,
            "max_file_bytes": cap_bytes,
            "accepting": true,
            "version": version,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let jpg2 = make_jpeg(16, 16, 77);
    assert!((jpg2.len() as i64) <= cap_bytes);
    let (st, err_quota) = upload_photo(
        &router,
        PHONE1_IP,
        &auth,
        &Uuid::new_v4().hyphenated().to_string(),
        "over_quota.jpg",
        "Camera",
        "image/jpeg",
        &jpg2,
    )
    .await;
    assert_eq!(st, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(err_quota["error"]["code"], "quota");

    // Existing gallery still readable while quota is full
    let (st, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/gallery",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Check staging has zero leaked temp files after all rejections
    let stage_entries: Vec<_> = std::fs::read_dir(&cfg.staging_dir)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(stage_entries.is_empty());

    // Redaction check on tracing log buffer
    let logs = String::from_utf8_lossy(&log_buf.lock().unwrap()).to_string();
    assert!(!logs.contains(secret_filename));
    assert!(!logs.contains(secret_folder));
    assert!(!logs.contains(&auth));
}

#[tokio::test]
async fn failure_injection_startup_recovery_integrity_hold_and_isolated_restore_e2e() {
    let dir = TempDir::new().unwrap();
    let epoch1 = Uuid::new_v4();
    let cfg = make_config(dir.path(), epoch1, None);
    let state = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    let router = build_router(Arc::clone(&state));

    let (_dev_id, auth) = enroll(&router, PHONE1_IP, PHONE1_NODE, "Pixel Test").await;
    let jpg = make_jpeg(48, 36, 12);
    let expected_sha = encode_sha256_lowercase_hex(&Sha256::digest(&jpg));
    let src_key = Uuid::new_v4().hyphenated().to_string();
    let (st, receipt) = upload_photo(
        &router,
        PHONE1_IP,
        &auth,
        &src_key,
        "IMG_RECOVERY.jpg",
        "DCIM/Camera",
        "image/jpeg",
        &jpg,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let image_id = receipt["image_id"].as_str().unwrap().to_string();

    // Online export recovery set
    let backup_dir = dir.path().join("recovery-export-1");
    let export_summary = export_recovery_set(&cfg, &state.db, &backup_dir)
        .await
        .unwrap();
    assert_eq!(export_summary.object_count, 1);

    // Phase-boundary fault 1 & 2: Inject abandoned staging file and unreferenced orphan canonical object before restart
    let orphan_sha = [0xABu8; 32];
    let orphan_hex = encode_sha256_lowercase_hex(&orphan_sha);
    let orphan_dir = cfg.objects_dir.join(&orphan_hex[0..2]).join(&orphan_hex[2..4]);
    std::fs::create_dir_all(&orphan_dir).unwrap();
    let orphan_path = orphan_dir.join(&orphan_hex);
    std::fs::write(&orphan_path, b"uncommitted-orphan").unwrap();
    let stale_stage = cfg.staging_dir.join("stage-crashed.tmp");
    std::fs::write(&stale_stage, b"partial-stage").unwrap();

    drop(router);
    state.db.pool().close().await;
    drop(state);

    let relative_key = derive_storage_key(&expected_sha);
    let canon_path = cfg.data_root.join(relative_key);
    let saved_catalog = cfg.db_path.with_extension("saved");
    std::fs::rename(&cfg.db_path, &saved_catalog).unwrap();
    assert!(build_app_state(cfg.clone(), make_resolver()).await.is_err());
    assert_eq!(std::fs::read(&canon_path).unwrap(), jpg);
    assert!(!cfg.db_path.exists());
    assert!(orphan_path.exists());
    std::fs::rename(&saved_catalog, &cfg.db_path).unwrap();

    let state2 = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    assert!(!stale_stage.exists());
    assert_eq!(std::fs::read(&orphan_path).unwrap(), b"uncommitted-orphan");

    // Detect same-size damage during duplicate publication, then verify the hold survives startup.
    std::fs::write(&canon_path, vec![0; jpg.len()]).unwrap();
    let router2 = build_router(Arc::clone(&state2));
    let (status, _) = upload_photo(
        &router2,
        PHONE1_IP,
        &auth,
        &Uuid::new_v4().to_string(),
        "IMG_RECOVERY_RETRY.jpg",
        "DCIM/Camera",
        "image/jpeg",
        &jpg,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    drop(router2);
    state2.db.pool().close().await;
    drop(state2);
    let state2 = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    assert_eq!(state2.db.find_image_by_id(&image_id).await.unwrap().unwrap().integrity, "corrupt");
    let router2 = build_router(Arc::clone(&state2));
    let (status, _, _) = send_json(
        &router2,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/images/{image_id}/original"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // An offline scrub still records missing originals.
    std::fs::remove_file(&canon_path).unwrap();
    let scrub_res = scrub_storage(&state2.db, &cfg.objects_dir, &state2.admission)
        .await
        .unwrap();
    assert_eq!(scrub_res.missing, 1);

    let (st, _, orig_err) = send_json(
        &router2,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/images/{image_id}/original"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(orig_err["error"]["code"], "integrity_hold");

    let (st, _, health_body) = send_json(
        &router2,
        OWNER_IP,
        Method::GET,
        "/api/v1/health",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health_body["state"], "degraded");

    drop(router2);
    state2.db.pool().close().await;
    drop(state2);

    // Fault 4: Corrupt SQLite file -> startup fails closed cleanly
    std::fs::write(&cfg.db_path, vec![0xFFu8; 4096]).unwrap();
    assert!(build_app_state(cfg.clone(), make_resolver()).await.is_err());

    // Isolated system restore from verified recovery generation
    let isolated_root = dir.path().join("isolated-restored-system");
    let manifest_path = backup_dir.join("manifest.json");
    let marker_path = backup_dir.join("COMPLETE");
    let manifest_bytes = std::fs::read(&manifest_path).unwrap();
    let marker_bytes = std::fs::read(&marker_path).unwrap();
    let mut mismatched_manifest: Value = serde_json::from_slice(&manifest_bytes).unwrap();
    mismatched_manifest["objects"] = json!([]);
    mismatched_manifest["image_count"] = json!(0);
    let mismatched_bytes = serde_json::to_vec(&mismatched_manifest).unwrap();
    let mismatch_hash = encode_sha256_lowercase_hex(&Sha256::digest(&mismatched_bytes));
    std::fs::write(&manifest_path, mismatched_bytes).unwrap();
    std::fs::write(&marker_path, format!("manifest_sha256={mismatch_hash}\n")).unwrap();
    assert!(restore_from_recovery_set(&backup_dir, &isolated_root, RestoreOptions::default()).await.is_err());
    assert!(!isolated_root.exists());
    std::fs::write(&manifest_path, manifest_bytes).unwrap();
    std::fs::write(&marker_path, marker_bytes).unwrap();

    let restore_summary = restore_from_recovery_set(
        &backup_dir,
        &isolated_root,
        RestoreOptions {
            revoke_all_devices: false,
            open_intake: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(restore_summary.restored_images, 1);
    let new_epoch = Uuid::parse_str(&restore_summary.new_recovery_epoch).unwrap();
    assert_ne!(new_epoch, epoch1);

    let (rcert, rkey) = write_test_certs(&isolated_root);
    let restored_cfg = AppConfig {
        bind_addrs: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)],
        service_hostname: TEST_HOSTNAME.to_string(),
        owner_node_id: OWNER_NODE.to_string(),
        allowed_origins: vec![TEST_ORIGIN.to_string()],
        recovery_epoch: epoch1,
        db_path: isolated_root.join("db").join("private_photos.sqlite"),
        objects_dir: isolated_root.join("objects"),
        staging_dir: isolated_root.join("staging"),
        previews_dir: isolated_root.join("previews"),
        data_root: isolated_root,
        tls_cert_path: rcert,
        tls_key_path: rkey,
        tailscaled_socket_path: dir.path().join("tailscaled.sock"),
        allow_loopback_bind: true,
        allow_public_devices: false,
        allow_open_enroll: false,
        web_dist_dir: None,
    };

    let restored_state = build_app_state(restored_cfg, make_resolver())
        .await
        .unwrap();
    let restored_router = build_router(Arc::clone(&restored_state));

    // Device status after restore reports new_recovery_epoch and paused writes until owner verifies
    let (st, _, status_dto) = send_json(
        &restored_router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/device/status",
        vec![("Authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_dto["recovery_epoch"], restore_summary.new_recovery_epoch);
    assert_eq!(status_dto["accepting"], false);
    assert_eq!(status_dto["reason"], "owner_paused");

    // Restored original downloads byte-for-byte with verified SHA-256
    let (st, _, restored_orig_bytes) = send_req(
        &restored_router,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/images/{image_id}/original"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(restored_orig_bytes.as_ref(), jpg.as_slice());

    // Owner verifies and opens intake -> fresh backup succeeds cleanly on restored host
    let (_, _, cur_set) = send_json(
        &restored_router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/settings",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    let (st, _, _) = send_json(
        &restored_router,
        OWNER_IP,
        Method::PUT,
        "/api/v1/admin/settings",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({
            "quota_bytes": cur_set["quota_bytes"],
            "reserve_bytes": cur_set["reserve_bytes"],
            "max_file_bytes": cur_set["max_file_bytes"],
            "accepting": true,
            "version": cur_set["version"],
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let fresh_jpg = make_jpeg(32, 24, 99);
    let (st, _) = upload_photo(
        &restored_router,
        PHONE1_IP,
        &auth,
        &Uuid::new_v4().hyphenated().to_string(),
        "IMG_POST_RESTORE.jpg",
        "DCIM/Camera",
        "image/jpeg",
        &fresh_jpg,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
}

#[tokio::test]
async fn cli_subcommands_check_config_scrub_export_and_restore_work_end_to_end() {
    let dir = TempDir::new().unwrap();
    let cfg = make_config(dir.path(), Uuid::new_v4(), None);
    let state = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    let router = build_router(Arc::clone(&state));
    let (_dev_id, auth) = enroll(&router, PHONE1_IP, PHONE1_NODE, "CLI Phone").await;

    let jpg = make_jpeg(32, 32, 55);
    let src_key = Uuid::new_v4().hyphenated().to_string();
    let (st, _) = upload_photo(
        &router,
        PHONE1_IP,
        &auth,
        &src_key,
        "cli_sample.jpg",
        "DCIM/Camera",
        "image/jpeg",
        &jpg,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let bin = env!("CARGO_BIN_EXE_private-photos-api");
    let export_dir = dir.path().join("cli-export");

    let apply_env = |cmd: &mut std::process::Command| {
        cmd.env("PRIVATE_PHOTOS_BIND_ADDRS", "127.0.0.1:8443")
            .env("PRIVATE_PHOTOS_HOSTNAME", TEST_HOSTNAME)
            .env("PRIVATE_PHOTOS_OWNER_NODE_ID", OWNER_NODE)
            .env("PRIVATE_PHOTOS_ALLOWED_ORIGINS", TEST_ORIGIN)
            .env(
                "PRIVATE_PHOTOS_RECOVERY_EPOCH",
                cfg.recovery_epoch.hyphenated().to_string(),
            )
            .env("PRIVATE_PHOTOS_DATA_ROOT", &cfg.data_root)
            .env("PRIVATE_PHOTOS_TLS_CERT", &cfg.tls_cert_path)
            .env("PRIVATE_PHOTOS_TLS_KEY", &cfg.tls_key_path)
            .env("PRIVATE_PHOTOS_ALLOW_LOOPBACK_TEST_BIND", "1");
    };

    // 1. check-config
    let mut c1 = std::process::Command::new(bin);
    c1.arg("check-config");
    apply_env(&mut c1);
    let out1 = c1.output().unwrap();
    assert!(out1.status.success(), "check-config failed: {:?}", out1);

    // 2. export-backup online while state is open (WAL mode)
    let mut c2 = std::process::Command::new(bin);
    c2.arg("export-backup").arg("--dest").arg(&export_dir);
    apply_env(&mut c2);
    let out2 = c2.output().unwrap();
    assert!(out2.status.success(), "export-backup failed: {:?}", out2);
    assert!(export_dir.join("COMPLETE").is_file());

    // Release DB lock before offline scrub
    drop(router);
    state.db.pool().close().await;
    drop(state);

    // 3. scrub healthy DB & objects
    let mut c3 = std::process::Command::new(bin);
    c3.arg("scrub");
    apply_env(&mut c3);
    let out3 = c3.output().unwrap();
    assert!(out3.status.success(), "scrub failed: {:?}", out3);

    // 4. restore into isolated target with --revoke-all-devices
    let restore_dir = dir.path().join("cli-restored");
    let out4 = std::process::Command::new(bin)
        .env("RUST_LOG", "info")
        .arg("restore")
        .arg("--from")
        .arg(&export_dir)
        .arg("--into")
        .arg(&restore_dir)
        .arg("--revoke-all-devices")
        .output()
        .unwrap();
    assert!(out4.status.success(), "restore failed: {:?}", out4);
    assert!(restore_dir.join("db").join("private_photos.sqlite").is_file());
    let stdout_str = String::from_utf8_lossy(&out4.stdout);
    assert!(stdout_str.contains("restore_complete"));
    assert!(stdout_str.contains("\"accepting_writes\":false"));
    assert!(stdout_str.contains("\"revoked_devices\":1"));
}

#[tokio::test]
async fn public_device_onboarding_allows_non_tailscale_phones_while_keeping_admin_tailscale_only() {
    let dir = TempDir::new().unwrap();
    let mut cfg = make_config(dir.path(), Uuid::new_v4(), None);
    cfg.allow_public_devices = true;
    let resolver = Arc::new(StubPeerResolver::new());
    resolver.insert_peer(OWNER_IP, OWNER_NODE);

    let state = build_app_state(cfg.clone(), resolver.clone()).await.unwrap();
    let router = build_router(state.clone());

    let public_phone_ip: IpAddr = "203.0.113.55".parse().unwrap();

    // Without allow_open_enroll, enrolling with no invite header is rejected (401).
    let (no_inv_st, _, _) = send_json(
        &router,
        public_phone_ip,
        Method::POST,
        "/api/v1/enroll",
        vec![],
        Some(serde_json::json!({
            "id": Uuid::new_v4().hyphenated().to_string(),
            "device_secret": URL_SAFE_NO_PAD.encode([9u8; 32]),
            "display_name": "No Invite Phone",
            "android_version": "15",
            "app_version": "1.0.0"
        })),
    )
    .await;
    assert_eq!(no_inv_st, StatusCode::UNAUTHORIZED);
    let admin_hdrs = vec![
        ("x-private-photos-client", "admin-v1"),
        ("origin", TEST_ORIGIN),
    ];

    // Owner issues two wildcard ("*") invites without needing phone Tailscale IDs.
    let (st1, _, inv1) = send_json(
        &router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        admin_hdrs.clone(),
        Some(serde_json::json!({ "peer_id": "*" })),
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED);
    let secret1 = inv1["invite"].as_str().unwrap().to_string();

    let (st2, _, inv2) = send_json(
        &router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        admin_hdrs.clone(),
        Some(serde_json::json!({ "peer_id": "*" })),
    )
    .await;
    assert_eq!(st2, StatusCode::CREATED);
    let secret2 = inv2["invite"].as_str().unwrap().to_string();

    // Two distinct non-Tailscale phones enroll from a public IP.
    let dev1_id = Uuid::new_v4().hyphenated().to_string();
    let dev1_sec = URL_SAFE_NO_PAD.encode([11u8; 32]);
    let inv1_auth = format!("Invite {secret1}");
    let (e1, _, _) = send_json(
        &router,
        public_phone_ip,
        Method::POST,
        "/api/v1/enroll",
        vec![("authorization", inv1_auth.as_str())],
        Some(serde_json::json!({
            "id": dev1_id,
            "device_secret": dev1_sec,
            "display_name": "Public Phone 1",
            "android_version": "15",
            "app_version": "1.0.0"
        })),
    )
    .await;
    assert_eq!(e1, StatusCode::CREATED);

    let dev2_id = Uuid::new_v4().hyphenated().to_string();
    let dev2_sec = URL_SAFE_NO_PAD.encode([22u8; 32]);
    let inv2_auth = format!("Invite {secret2}");
    let (e2, _, _) = send_json(
        &router,
        public_phone_ip,
        Method::POST,
        "/api/v1/enroll",
        vec![("authorization", inv2_auth.as_str())],
        Some(serde_json::json!({
            "id": dev2_id,
            "device_secret": dev2_sec,
            "display_name": "Public Phone 2",
            "android_version": "15",
            "app_version": "1.0.0"
        })),
    )
    .await;
    assert_eq!(e2, StatusCode::CREATED);

    // Both phones can access /device/status with their Bearer tokens without Tailscale.
    let bearer1 = format!("Bearer {dev1_id}.{dev1_sec}");
    let (s1, _, body1) = send_json(
        &router,
        public_phone_ip,
        Method::GET,
        "/api/v1/device/status",
        vec![("authorization", bearer1.as_str())],
        None,
    )
    .await;
    assert_eq!(s1, StatusCode::OK);
    assert_eq!(body1["id"].as_str(), Some(dev1_id.as_str()));

    let bearer2 = format!("Bearer {dev2_id}.{dev2_sec}");
    let (s2, _, body2) = send_json(
        &router,
        public_phone_ip,
        Method::GET,
        "/api/v1/device/status",
        vec![("authorization", bearer2.as_str())],
        None,
    )
    .await;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(body2["id"].as_str(), Some(dev2_id.as_str()));

    // Admin routes remain strictly Tailscale-only even when allow_public_devices is enabled.
    let (adm_st, _, _) = send_json(
        &router,
        public_phone_ip,
        Method::GET,
        "/api/v1/admin/overview",
        admin_hdrs,
        None,
    )
    .await;
    assert!(matches!(
        adm_st,
        StatusCode::FORBIDDEN | StatusCode::SERVICE_UNAVAILABLE
    ));

    // With allow_open_enroll = true, a phone can enroll with no invite header at all.
    let dir2 = TempDir::new().unwrap();
    let mut open_cfg = make_config(dir2.path(), Uuid::new_v4(), None);
    open_cfg.allow_public_devices = true;
    open_cfg.allow_open_enroll = true;
    let open_resolver = Arc::new(StubPeerResolver::new());
    open_resolver.insert_peer(OWNER_IP, OWNER_NODE);
    let open_state = build_app_state(open_cfg, open_resolver).await.unwrap();
    let open_router = build_router(open_state);

    let open_id = Uuid::new_v4().hyphenated().to_string();
    let open_sec = URL_SAFE_NO_PAD.encode([33u8; 32]);
    let (open_st, _, _) = send_json(
        &open_router,
        public_phone_ip,
        Method::POST,
        "/api/v1/enroll",
        vec![],
        Some(serde_json::json!({
            "id": open_id,
            "device_secret": open_sec,
            "display_name": "Open Phone",
            "android_version": "15",
            "app_version": "1.0.0"
        })),
    )
    .await;
    assert_eq!(open_st, StatusCode::CREATED);
}
