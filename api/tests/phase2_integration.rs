use std::io::Cursor;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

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
use uuid::Uuid;

use private_photos_api::auth::PeerConnInfo;
use private_photos_api::build_app_state;
use private_photos_api::config::AppConfig;
use private_photos_api::models::encode_sha256_lowercase_hex;
use private_photos_api::peer::StubPeerResolver;
use private_photos_api::routes::build_router;
use private_photos_api::storage::{derive_storage_key, MAX_PREVIEW_BYTES, MAX_PREVIEW_EDGE_PX};

const TEST_HOSTNAME: &str = "photos.test.ts.net";
const TEST_ORIGIN: &str = "https://dashboard.example.test";
const OWNER_NODE: &str = "owner-laptop-node-1";
const PHONE1_NODE: &str = "phone-pixel-node-1";
const PHONE2_NODE: &str = "phone-pixel-node-2";

const OWNER_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 10));
const PHONE1_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 21));
const PHONE2_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 22));

fn write_test_tls_certs(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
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

fn make_test_config(root: &Path, cert_path: &Path, key_path: &Path) -> AppConfig {
    let data_root = root.join("data");
    let cfg = AppConfig {
        bind_addrs: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)],
        service_hostname: TEST_HOSTNAME.to_string(),
        owner_node_id: OWNER_NODE.to_string(),
        allowed_origins: vec![TEST_ORIGIN.to_string()],
        recovery_epoch: Uuid::new_v4(),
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
    cfg.validate().unwrap();
    cfg
}

fn make_resolver() -> Arc<StubPeerResolver> {
    let r = Arc::new(StubPeerResolver::new());
    r.insert_peer(OWNER_IP, OWNER_NODE);
    r.insert_peer(PHONE1_IP, PHONE1_NODE);
    r.insert_peer(PHONE2_IP, PHONE2_NODE);
    r
}

fn random_b64_32() -> String {
    let mut b = [0u8; 32];
    OsRng.fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

fn make_jpeg(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let img: RgbImage = ImageBuffer::from_fn(w, h, |x, y| {
        Rgb([
            ((x as u8).wrapping_add(seed)),
            ((y as u8).wrapping_mul(3)),
            seed.wrapping_mul(7),
        ])
    });
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

fn make_png(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let img: RgbImage = ImageBuffer::from_fn(w, h, |x, y| {
        Rgb([seed, (x % 256) as u8, (y % 256) as u8])
    });
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png).unwrap();
    out.into_inner()
}

fn make_webp(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let img: RgbImage = ImageBuffer::from_fn(w, h, |x, y| {
        Rgb([(x % 256) as u8, seed, (y % 256) as u8])
    });
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::WebP).unwrap();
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

async fn send_raw(
    router: &axum::Router,
    peer_ip: IpAddr,
    method: Method,
    uri: &str,
    headers: Vec<(&str, &str)>,
    body: Bytes,
) -> (StatusCode, http::HeaderMap, Bytes) {
    let mut builder = Request::builder().method(method).uri(uri).header("Host", TEST_HOSTNAME);
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let mut req = builder.body(axum::body::Body::from(body)).unwrap();
    req.extensions_mut()
        .insert(PeerConnInfo(SocketAddr::new(peer_ip, 44444)));
    let resp = router.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let hdrs = resp.headers().clone();
    let raw = resp.into_body().collect().await.unwrap().to_bytes();
    (st, hdrs, raw)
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
    let mut hdrs = headers;
    if !bytes.is_empty() && !hdrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
        hdrs.push(("Content-Type", "application/json"));
    }
    let (st, resp_hdrs, raw) = send_raw(router, peer_ip, method, uri, hdrs, bytes).await;
    let val = if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw).unwrap_or(Value::String(String::from_utf8_lossy(&raw).to_string()))
    };
    (st, resp_hdrs, val)
}

async fn enroll(router: &axum::Router, ip: IpAddr, peer_id: &str, name: &str) -> String {
    let (st, _, inv) = send_json(
        router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/invitations",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({ "peer_id": peer_id })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "inv fail: {inv}");
    let invite = inv["invite"].as_str().unwrap().to_string();

    let dev_id = Uuid::new_v4().hyphenated().to_string();
    let dev_sec = random_b64_32();
    let (st, _, _) = send_json(
        router,
        ip,
        Method::POST,
        "/api/v1/enroll",
        vec![("Authorization", &format!("Invite {invite}"))],
        Some(json!({
            "id": dev_id,
            "device_secret": dev_sec,
            "display_name": name,
            "android_version": "15",
            "app_version": "0.1.0"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    format!("Bearer {dev_id}.{dev_sec}")
}

#[allow(clippy::too_many_arguments)]
async fn put_backup_helper(
    router: &axum::Router,
    ip: IpAddr,
    bearer: &str,
    source_key: &str,
    filename: &str,
    folder: Option<&str>,
    captured_at: Option<&str>,
    mime_type: &str,
    image_bytes: &[u8],
) -> (StatusCode, http::HeaderMap, Value) {
    let sha_hex = encode_sha256_lowercase_hex(&Sha256::digest(image_bytes));
    let meta = json!({
        "filename": filename,
        "folder": folder,
        "captured_at": captured_at,
        "size_bytes": image_bytes.len(),
        "sha256": sha_hex,
        "mime_type": mime_type
    });
    let meta_bytes = serde_json::to_vec(&meta).unwrap();
    let boundary = "----PrivatePhotosBoundary1234";
    let body = build_multipart_body(
        boundary,
        vec![
            ("meta", Some("application/json"), &meta_bytes),
            ("file", Some(mime_type), image_bytes),
        ],
    );
    let ct = format!("multipart/form-data; boundary={boundary}");
    let (st, hdrs, raw) = send_raw(
        router,
        ip,
        Method::PUT,
        &format!("/api/v1/device/backups/{source_key}"),
        vec![("Authorization", bearer), ("Content-Type", &ct)],
        body,
    )
    .await;
    let val = if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw).unwrap()
    };
    (st, hdrs, val)
}

#[tokio::test]
async fn backup_ingest_replay_dedup_retrieval_and_privacy() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert, &key);
    let state = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    let router = build_router(state.clone());

    let p1_bearer = enroll(&router, PHONE1_IP, PHONE1_NODE, "Pixel 1").await;
    let p2_bearer = enroll(&router, PHONE2_IP, PHONE2_NODE, "Pixel 2").await;

    let img_bytes = make_jpeg(640, 480, 11);
    let expected_sha = encode_sha256_lowercase_hex(&Sha256::digest(&img_bytes));
    let sk1 = Uuid::new_v4().hyphenated().to_string();

    // 1. Initial upload -> 201 Created
    let (st, _, rec1) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk1,
        "IMG_001.jpg",
        Some("DCIM/Camera"),
        Some("2026-12-01T10:00:00Z"),
        "image/jpeg",
        &img_bytes,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "initial upload failed: {rec1}");
    assert_eq!(rec1["source_key"], sk1);
    assert_eq!(rec1["sha256"], expected_sha);
    assert_eq!(rec1["size_bytes"], img_bytes.len());
    assert_eq!(rec1["integrity"], "verified");

    // 2. Identical replay -> 200 OK with exact same receipt
    let (st, _, rec_replay) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk1,
        "IMG_001.jpg",
        Some("DCIM/Camera"),
        Some("2026-12-01T10:00:00Z"),
        "image/jpeg",
        &img_bytes,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rec_replay, rec1);

    // 3. Conflicting replay on same source_key -> 409 source_conflict
    let other_bytes = make_jpeg(100, 100, 99);
    let (st, _, err_json) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk1,
        "IMG_001.jpg",
        Some("DCIM/Camera"),
        Some("2026-12-01T10:00:00Z"),
        "image/jpeg",
        &other_bytes,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(err_json["error"]["code"], "source_conflict");

    // 4. Receipt lookup: own device -> 200, other device -> 404
    let (st, _, rec_get) = send_json(
        &router,
        PHONE1_IP,
        Method::GET,
        &format!("/api/v1/device/backups/{sk1}"),
        vec![("Authorization", &p1_bearer)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rec_get, rec1);

    let (st, _, _) = send_json(
        &router,
        PHONE2_IP,
        Method::GET,
        &format!("/api/v1/device/backups/{sk1}"),
        vec![("Authorization", &p2_bearer)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 5. Two-device dedup: Phone 2 uploads exact same bytes under its own key/name/folder
    let sk2 = Uuid::new_v4().hyphenated().to_string();
    let (st, _, rec2) = put_backup_helper(
        &router,
        PHONE2_IP,
        &p2_bearer,
        &sk2,
        "Copy_From_P2.jpg",
        Some("Pictures/Shared"),
        Some("2026-12-02T12:00:00Z"),
        "image/jpeg",
        &img_bytes,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "initial upload failed: {rec1}");
    assert_eq!(rec2["image_id"], rec1["image_id"]);
    assert_ne!(rec2["id"], rec1["id"]);

    // Verify only 1 canonical file exists in objects/
    let canon_rel = derive_storage_key(&expected_sha);
    let canon_path = cfg.objects_dir.join(canon_rel.strip_prefix("objects/").unwrap());
    assert_eq!(std::fs::read(&canon_path).unwrap(), img_bytes);

    // Storage reports unique original_bytes once (not doubled!)
    let (st, _, storage_json) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/storage",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(storage_json["original_bytes"], img_bytes.len());
    assert_eq!(storage_json["reason"], "ok");

    // 6. Owner original download -> exact bytes & attachment header
    let image_id = rec1["image_id"].as_str().unwrap();
    let (st, hdrs, dl_bytes) = send_raw(
        &router,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/images/{image_id}/original"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hdrs.get(header::CONTENT_TYPE).unwrap(), "image/jpeg");
    assert_eq!(
        hdrs.get(header::CONTENT_DISPOSITION).unwrap(),
        &format!("attachment; filename=\"{image_id}.jpg\"")
    );
    assert_eq!(dl_bytes.as_ref(), img_bytes.as_slice());

    // 7. Preview pending (202) when decoder permit busy, then 200 image/jpeg <= 384px & <= 256KiB
    {
        let _decoder_guard = state.admission.acquire_decoder().await.unwrap();
        let (st, hdrs, prev_pending) = send_json(
            &router,
            OWNER_IP,
            Method::GET,
            &format!("/api/v1/admin/images/{image_id}/preview"),
            vec![("X-Private-Photos-Client", "admin-v1")],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::ACCEPTED);
        assert_eq!(prev_pending["state"], "pending");
        assert!(hdrs.get(header::RETRY_AFTER).is_some());
    }

    let (st, hdrs, prev_bytes) = send_raw(
        &router,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/images/{image_id}/preview"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hdrs.get(header::CONTENT_TYPE).unwrap(), "image/jpeg");
    assert!(prev_bytes.len() <= MAX_PREVIEW_BYTES);
    let decoded_prev = image::load_from_memory(&prev_bytes).unwrap();
    assert!(decoded_prev.width().max(decoded_prev.height()) <= MAX_PREVIEW_EDGE_PX);

    // 8. Phone denied on gallery, storage, preview, original
    for path in [
        "/api/v1/admin/gallery".to_string(),
        "/api/v1/admin/storage".to_string(),
        format!("/api/v1/admin/images/{image_id}/preview"),
        format!("/api/v1/admin/images/{image_id}/original"),
    ] {
        let (st, _, _) = send_json(
            &router,
            PHONE1_IP,
            Method::GET,
            &path,
            vec![
                ("Authorization", &p1_bearer),
                ("X-Private-Photos-Client", "admin-v1"),
            ],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn gallery_filtering_like_escaping_and_cursor_pagination() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert, &key);
    let state = build_app_state(cfg, make_resolver()).await.unwrap();
    let router = build_router(state);

    let p1_bearer = enroll(&router, PHONE1_IP, PHONE1_NODE, "Pixel 1").await;
    let p2_bearer = enroll(&router, PHONE2_IP, PHONE2_NODE, "Pixel 2").await;

    let uploads = [
        (PHONE1_IP, &p1_bearer, "100%_real.png", Some("Screenshots"), Some("2026-10-01T10:00:00Z"), "image/png", make_png(32, 32, 1)),
        (PHONE1_IP, &p1_bearer, "1000_other.png", Some("Screenshots"), Some("2026-10-02T10:00:00Z"), "image/png", make_png(32, 32, 2)),
        (PHONE2_IP, &p2_bearer, "holiday.webp", Some("DCIM/Camera"), Some("2026-10-03T10:00:00Z"), "image/webp", make_webp(32, 32, 3)),
        (PHONE2_IP, &p2_bearer, "receipt_doc.jpg", Some("Download"), Some("2026-10-04T10:00:00Z"), "image/jpeg", make_jpeg(32, 32, 4)),
    ];

    for (ip, bearer, fname, folder, cap, mime, bytes) in uploads {
        let sk = Uuid::new_v4().hyphenated().to_string();
        let (st, _, resp) = put_backup_helper(&router, ip, bearer, &sk, fname, folder, cap, mime, &bytes).await;
        assert_eq!(st, StatusCode::CREATED, "gallery upload failed: {resp}");
    }

    // Literal LIKE escape: q=100% matches ONLY "100%_real.png", NOT "1000_other.png"
    let (st, _, g_q) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/gallery?q=100%25",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let items = g_q["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["filename"], "100%_real.png");

    // Folder + date half-open filter [2026-10-02T00:00:00Z, 2026-10-04T00:00:00Z)
    let (st, _, g_range) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/gallery?from=2026-10-02T00:00:00Z&to=2026-10-04T00:00:00Z",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(g_range["items"].as_array().unwrap().len(), 2);

    // Pagination limit=2 across all 4 items
    let (st, _, p1) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/gallery?limit=2",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p1["items"].as_array().unwrap().len(), 2);
    assert_eq!(p1["total_count"], 4);
    let cursor = p1["next_cursor"].as_str().unwrap();

    // Reusing cursor with different filter fails with 400
    let (st, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/gallery?limit=2&folder=Download&cursor={cursor}"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _, p2) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/gallery?limit=2&cursor={cursor}"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p2["items"].as_array().unwrap().len(), 2);
    assert_eq!(p2["total_count"], 4);
    assert!(p2["next_cursor"].is_null());
}

#[tokio::test]
async fn multipart_bounds_invalid_media_busy_quota_and_reconciliation() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert, &key);
    let state = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    let router = build_router(state.clone());

    let p1_bearer = enroll(&router, PHONE1_IP, PHONE1_NODE, "Pixel 1").await;
    let jpg = make_jpeg(64, 64, 7);
    let sha_hex = encode_sha256_lowercase_hex(&Sha256::digest(&jpg));
    let sk = Uuid::new_v4().hyphenated().to_string();

    // 1. Wrong part order (file before meta) -> 400/422
    let meta = serde_json::to_vec(&json!({
        "filename": "a.jpg",
        "size_bytes": jpg.len(),
        "sha256": sha_hex,
        "mime_type": "image/jpeg"
    }))
    .unwrap();
    let boundary = "----BadOrder";
    let bad_order = build_multipart_body(
        boundary,
        vec![("file", Some("image/jpeg"), &jpg), ("meta", Some("application/json"), &meta)],
    );
    let (st, _, _) = send_raw(
        &router,
        PHONE1_IP,
        Method::PUT,
        &format!("/api/v1/device/backups/{sk}"),
        vec![
            ("Authorization", &p1_bearer),
            ("Content-Type", &format!("multipart/form-data; boundary={boundary}")),
        ],
        bad_order,
    )
    .await;
    assert!(matches!(st, StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY));

    // 2. Compressed Content-Encoding rejected
    let good_body = build_multipart_body(
        boundary,
        vec![("meta", Some("application/json"), &meta), ("file", Some("image/jpeg"), &jpg)],
    );
    let (st, _, _) = send_raw(
        &router,
        PHONE1_IP,
        Method::PUT,
        &format!("/api/v1/device/backups/{sk}"),
        vec![
            ("Authorization", &p1_bearer),
            ("Content-Type", &format!("multipart/form-data; boundary={boundary}")),
            ("Content-Encoding", "gzip"),
        ],
        good_body.clone(),
    )
    .await;
    assert_eq!(st, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // 3. Busy ingest slot returns 429 busy + Retry-After immediately
    {
        let _ingest_lock = state.admission.try_acquire_ingest().unwrap();
        let (st, hdrs, err_raw) = send_raw(
            &router,
            PHONE1_IP,
            Method::PUT,
            &format!("/api/v1/device/backups/{sk}"),
            vec![
                ("Authorization", &p1_bearer),
                ("Content-Type", &format!("multipart/form-data; boundary={boundary}")),
            ],
            good_body,
        )
        .await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
        let err_json: Value = serde_json::from_slice(&err_raw).unwrap();
        assert_eq!(err_json["error"]["code"], "busy");
        assert!(hdrs.get(header::RETRY_AFTER).is_some());
    }

    // 4. Digest mismatch -> 422 digest_mismatch and no leftover staging/receipt
    let wrong_meta = serde_json::to_vec(&json!({
        "filename": "a.jpg",
        "size_bytes": jpg.len(),
        "sha256": "0".repeat(64),
        "mime_type": "image/jpeg"
    }))
    .unwrap();
    let bad_digest_body = build_multipart_body(
        boundary,
        vec![("meta", Some("application/json"), &wrong_meta), ("file", Some("image/jpeg"), &jpg)],
    );
    let (st, _, raw) = send_raw(
        &router,
        PHONE1_IP,
        Method::PUT,
        &format!("/api/v1/device/backups/{sk}"),
        vec![
            ("Authorization", &p1_bearer),
            ("Content-Type", &format!("multipart/form-data; boundary={boundary}")),
        ],
        bad_digest_body,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "bad_digest_body response: {}",
        String::from_utf8_lossy(&raw)
    );
    let err_json: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(err_json["error"]["code"], "digest_mismatch");
    assert_eq!(std::fs::read_dir(&cfg.staging_dir).unwrap().count(), 0);

    // 5. Commit valid image, then set quota tight -> 507 quota on next upload while reads continue
    let (st, _, rec) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk,
        "valid.jpg",
        None,
        None,
        "image/jpeg",
        &jpg,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "valid.jpg failed: {rec}");
    let image_id = rec["image_id"].as_str().unwrap().to_string();

    let (st, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::PUT,
        "/api/v1/admin/settings",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({
            "quota_bytes": jpg.len() as i64 + 10,
            "reserve_bytes": 4_000_000_000_i64,
            "max_file_bytes": jpg.len() as i64,
            "accepting": true,
            "version": 1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let jpg2 = make_jpeg(64, 64, 88);
    let sk2 = Uuid::new_v4().hyphenated().to_string();
    let (st, _, err_json) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk2,
        "over_quota.jpg",
        None,
        None,
        "image/jpeg",
        &jpg2,
    )
    .await;
    assert_eq!(st, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(err_json["error"]["code"], "quota");

    // Existing healthy original still downloads during quota hold
    let (st, _, dl) = send_raw(
        &router,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/images/{image_id}/original"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dl.as_ref(), jpg.as_slice());

    // 6. Restart reconciliation: seed orphan staging & orphan canonical object, plus delete real file
    let orphan_stage = cfg.staging_dir.join("abandoned.tmp");
    std::fs::write(&orphan_stage, b"partial").unwrap();
    let orphan_sha = "f".repeat(64);
    let orphan_dir = cfg.objects_dir.join("ff").join("ff");
    std::fs::create_dir_all(&orphan_dir).unwrap();
    let orphan_obj = orphan_dir.join(&orphan_sha);
    std::fs::write(&orphan_obj, b"orphan").unwrap();

    drop(router);
    drop(state);

    // Clean abandoned staging files, but keep all published objects.
    let state2 = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    assert!(!orphan_stage.exists());
    assert_eq!(std::fs::read(&orphan_obj).unwrap(), b"orphan");
    drop(state2);

    // Delete committed canonical object -> restart marks missing & activates integrity_hold
    let canon_path = cfg
        .objects_dir
        .join(derive_storage_key(&sha_hex).strip_prefix("objects/").unwrap());
    std::fs::remove_file(&canon_path).unwrap();

    let state3 = build_app_state(cfg, make_resolver()).await.unwrap();
    let router3 = build_router(state3);

    let (st, _, health) = send_json(
        &router3,
        OWNER_IP,
        Method::GET,
        "/api/v1/health",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["state"], "degraded");

    let (st, _, stor) = send_json(
        &router3,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/storage",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stor["reason"], "integrity_hold");
    assert_eq!(stor["accepting"], false);

    // Missing image refuses retrieval with 409 integrity_hold & is hidden from gallery
    let (st, _, err_json) = send_json(
        &router3,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/images/{image_id}/original"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(err_json["error"]["code"], "integrity_hold");

    let (st, _, gal) = send_json(
        &router3,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/gallery",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(gal["items"].as_array().unwrap().len(), 0);
}

fn inject_exif_orientation_6_and_make(jpeg_bytes: &[u8]) -> Vec<u8> {
    assert_eq!(&jpeg_bytes[0..2], &[0xFF, 0xD8]);
    // Minimal TIFF big-endian IFD0 with Orientation (0x0112) = 6 (90 CW) and Make (0x010F) = "TestCam\0"
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"MM\x00\x2A"); // Big-endian TIFF
    tiff.extend_from_slice(&8u32.to_be_bytes()); // IFD0 offset = 8
    tiff.extend_from_slice(&2u16.to_be_bytes()); // 2 entries
    // Entry 1: Make (0x010F), ASCII (2), count 8, offset 38 (8 + 2 + 24 + 4 = 38)
    tiff.extend_from_slice(&0x010Fu16.to_be_bytes());
    tiff.extend_from_slice(&2u16.to_be_bytes());
    tiff.extend_from_slice(&8u32.to_be_bytes());
    tiff.extend_from_slice(&38u32.to_be_bytes());
    // Entry 2: Orientation (0x0112), SHORT (3), count 1, value 6
    tiff.extend_from_slice(&0x0112u16.to_be_bytes());
    tiff.extend_from_slice(&3u16.to_be_bytes());
    tiff.extend_from_slice(&1u32.to_be_bytes());
    tiff.extend_from_slice(&6u16.to_be_bytes());
    tiff.extend_from_slice(&0u16.to_be_bytes());
    tiff.extend_from_slice(&0u32.to_be_bytes()); // next IFD offset = 0
    tiff.extend_from_slice(b"TestCam\0");

    let mut app1_payload = Vec::new();
    app1_payload.extend_from_slice(b"Exif\0\0");
    app1_payload.extend_from_slice(&tiff);
    let seg_len = (app1_payload.len() + 2) as u16;

    let mut out = Vec::with_capacity(jpeg_bytes.len() + app1_payload.len() + 4);
    out.extend_from_slice(&jpeg_bytes[0..2]); // SOI
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&seg_len.to_be_bytes());
    out.extend_from_slice(&app1_payload);
    out.extend_from_slice(&jpeg_bytes[2..]);
    out
}

#[tokio::test]
async fn exif_preservation_preview_orientation_extra_parts_paused_revoked_and_read_cap() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert, &key);
    let state = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    let router = build_router(state.clone());

    let p1_bearer = enroll(&router, PHONE1_IP, PHONE1_NODE, "Pixel 1").await;
    let p2_bearer = enroll(&router, PHONE2_IP, PHONE2_NODE, "Pixel 2").await;

    // 1. Upload 120x60 JPEG with EXIF Orientation=6 (90 deg CW) and Make="TestCam"
    let base_jpg = make_jpeg(120, 60, 33);
    let exif_jpg = inject_exif_orientation_6_and_make(&base_jpg);
    let sk_exif = Uuid::new_v4().hyphenated().to_string();
    let (st, _, rec_exif) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk_exif,
        "rotated.jpg",
        Some("DCIM/Camera"),
        None,
        "image/jpeg",
        &exif_jpg,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let exif_img_id = rec_exif["image_id"].as_str().unwrap().to_string();

    // Original download preserves exact EXIF bytes
    let (st, _, orig_dl) = send_raw(
        &router,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/images/{exif_img_id}/original"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(orig_dl.as_ref(), exif_jpg.as_slice());

    // Preview applies Orientation=6 (120x60 becomes 60x120) and strips EXIF TestCam tag
    let (st, _, prev_dl) = send_raw(
        &router,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/images/{exif_img_id}/preview"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Bytes::new(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let prev_img = image::load_from_memory(&prev_dl).unwrap();
    assert_eq!((prev_img.width(), prev_img.height()), (60, 120));
    assert!(!prev_dl.windows(7).any(|w| w == b"TestCam"));

    // 2. Read permit cap (2 concurrent reads allowed; 3rd gets 429 busy)
    {
        let _r1 = state.admission.try_acquire_read().unwrap();
        let _r2 = state.admission.try_acquire_read().unwrap();
        let (st, hdrs, err) = send_json(
            &router,
            OWNER_IP,
            Method::GET,
            &format!("/api/v1/admin/images/{exif_img_id}/original"),
            vec![("X-Private-Photos-Client", "admin-v1")],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(err["error"]["code"], "busy");
        assert!(hdrs.get(header::RETRY_AFTER).is_some());
    }

    // 3. Unknown image ID returns 404
    let missing = Uuid::new_v4().hyphenated().to_string();
    let (st, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        &format!("/api/v1/admin/images/{missing}/original"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 4. Extra 3rd multipart field and oversized meta (>4 KiB) rejected
    let boundary = "----ExtraPartCheck";
    let sha_hex = encode_sha256_lowercase_hex(&Sha256::digest(&base_jpg));
    let meta = serde_json::to_vec(&json!({
        "filename": "extra.jpg",
        "size_bytes": base_jpg.len(),
        "sha256": sha_hex,
        "mime_type": "image/jpeg"
    }))
    .unwrap();
    let sk_extra = Uuid::new_v4().hyphenated().to_string();
    let extra_body = build_multipart_body(
        boundary,
        vec![
            ("meta", Some("application/json"), &meta),
            ("file", Some("image/jpeg"), &base_jpg),
            ("extra", Some("text/plain"), b"junk"),
        ],
    );
    let (st, _, _) = send_raw(
        &router,
        PHONE1_IP,
        Method::PUT,
        &format!("/api/v1/device/backups/{sk_extra}"),
        vec![
            ("Authorization", &p1_bearer),
            ("Content-Type", &format!("multipart/form-data; boundary={boundary}")),
        ],
        extra_body,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let huge_meta = vec![b' '; 4500];
    let huge_meta_body = build_multipart_body(
        boundary,
        vec![
            ("meta", Some("application/json"), &huge_meta),
            ("file", Some("image/jpeg"), &base_jpg),
        ],
    );
    let (st, _, _) = send_raw(
        &router,
        PHONE1_IP,
        Method::PUT,
        &format!("/api/v1/device/backups/{sk_extra}"),
        vec![
            ("Authorization", &p1_bearer),
            ("Content-Type", &format!("multipart/form-data; boundary={boundary}")),
        ],
        huge_meta_body,
    )
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

    // 5. Pause intake -> new upload returns 409 intake_paused, while identical replay returns 200 OK
    let (st, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::PUT,
        "/api/v1/admin/settings",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({
            "quota_bytes": 18_000_000_000_i64,
            "reserve_bytes": 4_000_000_000_i64,
            "max_file_bytes": 67_108_864_i64,
            "accepting": false,
            "version": 1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, err_paused) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk_extra,
        "paused.jpg",
        None,
        None,
        "image/jpeg",
        &base_jpg,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(err_paused["error"]["code"], "intake_paused");

    let (st, _, replay_paused) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk_exif,
        "rotated.jpg",
        Some("DCIM/Camera"),
        None,
        "image/jpeg",
        &exif_jpg,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(replay_paused, rec_exif);

    // Re-enable intake, then test duplicate upload detecting corrupted canonical file -> 409 integrity_hold
    let (st, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::PUT,
        "/api/v1/admin/settings",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({
            "quota_bytes": 18_000_000_000_i64,
            "reserve_bytes": 4_000_000_000_i64,
            "max_file_bytes": 67_108_864_i64,
            "accepting": true,
            "version": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Revoke Phone 1 -> Phone 1 backup fails with 403 revoked
    let p1_id = p1_bearer
        .strip_prefix("Bearer ")
        .unwrap()
        .split('.')
        .next()
        .unwrap();
    let (st, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::PUT,
        &format!("/api/v1/admin/devices/{p1_id}/revocation"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, err_rev) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk_extra,
        "revoked.jpg",
        None,
        None,
        "image/jpeg",
        &base_jpg,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(err_rev["error"]["code"], "revoked");

    // Corrupt canonical file on disk, then Phone 2 uploads duplicate bytes -> 409 integrity_hold
    let exif_sha = encode_sha256_lowercase_hex(&Sha256::digest(&exif_jpg));
    let exif_canon = cfg
        .objects_dir
        .join(derive_storage_key(&exif_sha).strip_prefix("objects/").unwrap());
    std::fs::write(&exif_canon, b"tampered-bytes").unwrap();

    let sk_dup = Uuid::new_v4().hyphenated().to_string();
    let (st, _, err_int) = put_backup_helper(
        &router,
        PHONE2_IP,
        &p2_bearer,
        &sk_dup,
        "dup.jpg",
        None,
        None,
        "image/jpeg",
        &exif_jpg,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(err_int["error"]["code"], "integrity_hold");
}

#[tokio::test]
async fn older_catalog_keeps_newer_original_across_restarts_and_retry() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = write_test_tls_certs(dir.path());
    let mut cfg = make_test_config(dir.path(), &cert, &key);
    let state = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    let router = build_router(state.clone());
    let phone = enroll(&router, PHONE1_IP, PHONE1_NODE, "Pixel").await;

    // Simulate a database-only rollback without modifying the newer database.
    cfg.db_path = cfg.db_path.with_file_name("earlier.sqlite");
    sqlx::query("VACUUM INTO ?1")
        .bind(cfg.db_path.to_str().unwrap())
        .execute(state.db.pool())
        .await
        .unwrap();

    let photo = make_jpeg(64, 48, 15);
    let sha = encode_sha256_lowercase_hex(&Sha256::digest(&photo));
    let path = cfg.data_root.join(derive_storage_key(&sha));
    let source = Uuid::new_v4().to_string();
    let (status, _, _) = put_backup_helper(
        &router, PHONE1_IP, &phone, &source, "keep.jpg", None, None, "image/jpeg", &photo,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    drop(router);
    state.db.pool().close().await;
    drop(state);

    for _ in 0..2 {
        let restarted = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), photo);
        assert_eq!(restarted.db.get_used_original_bytes().await.unwrap(), 0);
        restarted.db.pool().close().await;
    }

    let state = build_app_state(cfg, make_resolver()).await.unwrap();
    let router = build_router(state.clone());
    let (status, _, receipt) = put_backup_helper(
        &router, PHONE1_IP, &phone, &source, "keep.jpg", None, None, "image/jpeg", &photo,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(receipt["sha256"], sha);
    assert_eq!(std::fs::read(path).unwrap(), photo);
    assert_eq!(state.db.get_used_original_bytes().await.unwrap(), photo.len() as i64);
}

#[tokio::test]
async fn failed_receipt_commit_keeps_published_original_for_retry() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert, &key);
    let state = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    let router = build_router(state.clone());
    let phone = enroll(&router, PHONE1_IP, PHONE1_NODE, "Pixel").await;
    let photo = make_jpeg(48, 36, 17);
    let sha = encode_sha256_lowercase_hex(&Sha256::digest(&photo));
    let path = cfg.data_root.join(derive_storage_key(&sha));
    let source = Uuid::new_v4().to_string();

    sqlx::query(
        "CREATE TRIGGER fail_receipt BEFORE INSERT ON device_images
         BEGIN SELECT RAISE(ABORT, 'simulated receipt failure'); END",
    )
    .execute(state.db.pool())
    .await
    .unwrap();
    let (status, _, _) = put_backup_helper(
        &router, PHONE1_IP, &phone, &source, "retry.jpg", None, None, "image/jpeg", &photo,
    )
    .await;
    assert!(!status.is_success());
    assert_eq!(state.db.get_used_original_bytes().await.unwrap(), 0);
    assert_eq!(std::fs::read(&path).unwrap(), photo);

    sqlx::query("DROP TRIGGER fail_receipt")
        .execute(state.db.pool())
        .await
        .unwrap();
    let (status, _, receipt) = put_backup_helper(
        &router, PHONE1_IP, &phone, &source, "retry.jpg", None, None, "image/jpeg", &photo,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(receipt["sha256"], sha);
    assert_eq!(std::fs::read(path).unwrap(), photo);
}

#[tokio::test]
async fn owner_can_delete_images_single_and_batch_and_phone_cannot() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert, &key);
    let state = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    let router = build_router(state.clone());
    let p1_bearer = enroll(&router, PHONE1_IP, PHONE1_NODE, "Pixel Delete").await;

    let img1 = make_jpeg(32, 32, 20);
    let img2 = make_jpeg(34, 34, 80);
    let img3 = make_jpeg(36, 36, 140);

    let mut image_ids = Vec::new();
    for (idx, bytes) in [&img1, &img2, &img3].into_iter().enumerate() {
        let sk = Uuid::new_v4().hyphenated().to_string();
        let (st, _, rec) = put_backup_helper(
            &router,
            PHONE1_IP,
            &p1_bearer,
            &sk,
            &format!("del-{idx}.jpg"),
            Some("DCIM/Camera"),
            None,
            "image/jpeg",
            bytes,
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        image_ids.push(rec["image_id"].as_str().unwrap().to_string());
    }

    let (st, _, g_all) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/gallery?limit=40",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(g_all["total_count"], 3);
    assert_eq!(g_all["items"].as_array().unwrap().len(), 3);

    // Phone cannot delete images
    let (st, _, _) = send_json(
        &router,
        PHONE1_IP,
        Method::DELETE,
        &format!("/api/v1/admin/images/{}", image_ids[0]),
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _) = send_json(
        &router,
        PHONE1_IP,
        Method::POST,
        "/api/v1/admin/images/batch-delete",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({ "image_ids": [&image_ids[1], &image_ids[2]] })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // An inconsistent catalog must not redirect an owner deletion to a retained file.
    // The valid first selection must also survive the rejected batch.
    let other_key = derive_storage_key(&"a".repeat(64));
    let other_file = cfg.data_root.join(&other_key);
    std::fs::create_dir_all(other_file.parent().unwrap()).unwrap();
    std::fs::write(&other_file, b"retained original").unwrap();
    let second_key = derive_storage_key(&encode_sha256_lowercase_hex(&Sha256::digest(&img2)));
    sqlx::query("UPDATE images SET storage_key = ? WHERE id = ?")
        .bind(&other_key)
        .bind(&image_ids[1])
        .execute(state.db.pool())
        .await
        .unwrap();
    let (st, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/images/batch-delete",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({ "image_ids": [&image_ids[0], &image_ids[1]] })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(std::fs::read(&other_file).unwrap(), b"retained original");
    assert_eq!(state.db.list_images_for_reconciliation().await.unwrap().len(), 3);
    sqlx::query("UPDATE images SET storage_key = ? WHERE id = ?")
        .bind(&second_key)
        .bind(&image_ids[1])
        .execute(state.db.pool())
        .await
        .unwrap();

    // Owner deletes single image
    let img1_sha = encode_sha256_lowercase_hex(&Sha256::digest(&img1));
    let img1_canon = cfg
        .objects_dir
        .join(derive_storage_key(&img1_sha).strip_prefix("objects/").unwrap());
    assert!(img1_canon.exists());

    let (st, _, del1) = send_json(
        &router,
        OWNER_IP,
        Method::DELETE,
        &format!("/api/v1/admin/images/{}", image_ids[0]),
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del1["deleted_count"], 1);
    assert!(!img1_canon.exists());
    assert_eq!(std::fs::read(cfg.data_root.join(&second_key)).unwrap(), img2);

    // Deleting the same image again returns 404
    let (st, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::DELETE,
        &format!("/api/v1/admin/images/{}", image_ids[0]),
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Owner batch-deletes remaining 2 images
    let (st, _, del_batch) = send_json(
        &router,
        OWNER_IP,
        Method::POST,
        "/api/v1/admin/images/batch-delete",
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({ "image_ids": [&image_ids[1], &image_ids[2]] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del_batch["deleted_count"], 2);
    assert!(!cfg.data_root.join(&second_key).exists());
    assert_eq!(std::fs::read(&other_file).unwrap(), b"retained original");

    let (st, _, g_after) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/gallery?limit=40",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(g_after["total_count"], 0);
    assert_eq!(g_after["items"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn owner_can_revoke_reopen_and_remove_device() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert, &key);
    let state = build_app_state(cfg.clone(), make_resolver()).await.unwrap();
    let router = build_router(state.clone());
    let p1_bearer = enroll(&router, PHONE1_IP, PHONE1_NODE, "Pixel Suspend").await;
    let p1_id = p1_bearer
        .strip_prefix("Bearer ")
        .unwrap()
        .split('.')
        .next()
        .unwrap()
        .to_string();

    // 1. Upload one photo while active
    let img1 = make_jpeg(32, 32, 50);
    let sk1 = Uuid::new_v4().hyphenated().to_string();
    let (st, _, _) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk1,
        "keep.jpg",
        Some("DCIM/Camera"),
        None,
        "image/jpeg",
        &img1,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 2. Revoke -> upload blocked with 403 revoked
    let (st, _, rev_dto) = send_json(
        &router,
        OWNER_IP,
        Method::PUT,
        &format!("/api/v1/admin/devices/{p1_id}/revocation"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rev_dto["auth_status"], "revoked");

    let sk2 = Uuid::new_v4().hyphenated().to_string();
    let (st, _, err_rev) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk2,
        "blocked.jpg",
        Some("DCIM/Camera"),
        None,
        "image/jpeg",
        &make_jpeg(34, 34, 60),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(err_rev["error"]["code"], "revoked");

    // 3. Re-open -> same phone credential works again
    let (st, _, reopen_dto) = send_json(
        &router,
        OWNER_IP,
        Method::PUT,
        &format!("/api/v1/admin/devices/{p1_id}/reopen"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(reopen_dto["auth_status"], "active");

    let (st, _, _) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk2,
        "resumed.jpg",
        Some("DCIM/Camera"),
        None,
        "image/jpeg",
        &make_jpeg(34, 34, 60),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 4. Remove -> device disappears from /admin/devices, phone gets 401, photos stay in gallery
    let (st, _, _) = send_json(
        &router,
        OWNER_IP,
        Method::DELETE,
        &format!("/api/v1/admin/devices/{p1_id}"),
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, _, devs) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/devices",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(devs["items"].as_array().unwrap().len(), 0);

    let sk3 = Uuid::new_v4().hyphenated().to_string();
    let (st, _, _) = put_backup_helper(
        &router,
        PHONE1_IP,
        &p1_bearer,
        &sk3,
        "after-remove.jpg",
        Some("DCIM/Camera"),
        None,
        "image/jpeg",
        &make_jpeg(36, 36, 70),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _, gal) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/gallery?limit=40",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(gal["total_count"], 2);
}

#[tokio::test]
async fn device_syncs_contacts_and_call_logs_to_owner_only_admin_routes() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = write_test_tls_certs(dir.path());
    let cfg = make_test_config(dir.path(), &cert, &key);
    let state = build_app_state(cfg, make_resolver()).await.unwrap();
    let router = build_router(state);
    let p1_bearer = enroll(&router, PHONE1_IP, PHONE1_NODE, "Pixel Contacts").await;

    let (st, _, sync_resp) = send_json(
        &router,
        PHONE1_IP,
        Method::PUT,
        "/api/v1/device/contacts",
        vec![("Authorization", &p1_bearer)],
        Some(json!({
            "contacts": [
                {
                    "contact_key": "c-1",
                    "display_name": "Alice Smith",
                    "phone_numbers": ["+15550100"],
                    "emails": ["alice@example.com"]
                }
            ],
            "call_logs": [
                {
                    "call_key": "call-1",
                    "phone_number": "+15550100",
                    "contact_name": "Alice Smith",
                    "call_type": "incoming",
                    "called_at": "2026-12-20T10:00:00Z",
                    "duration_sec": 42
                },
                {
                    "call_key": "call-2",
                    "phone_number": "+15550199",
                    "contact_name": null,
                    "call_type": "missed",
                    "called_at": "2026-12-20T11:00:00Z",
                    "duration_sec": 0
                }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sync_resp["contacts_synced"], 1);
    assert_eq!(sync_resp["call_logs_synced"], 2);

    // Phone cannot read admin contacts or call logs
    let (st, _, _) = send_json(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/admin/contacts",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _) = send_json(
        &router,
        PHONE1_IP,
        Method::GET,
        "/api/v1/admin/call-logs",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Owner reads contacts and call logs
    let (st, _, contacts) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/contacts?q=alice",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(contacts["total_count"], 1);
    assert_eq!(contacts["items"][0]["display_name"], "Alice Smith");
    assert_eq!(contacts["items"][0]["device_name"], "Pixel Contacts");

    let (st, _, calls) = send_json(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/call-logs?call_type=missed",
        vec![("X-Private-Photos-Client", "admin-v1")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(calls["total_count"], 1);
    assert_eq!(calls["items"][0]["phone_number"], "+15550199");
}
