use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use http::{header, Method, Request, StatusCode};
use http_body_util::BodyExt;
use tempfile::TempDir;
use tower::ServiceExt;
use uuid::Uuid;

use private_photos_api::auth::PeerConnInfo;
use private_photos_api::build_app_state;
use private_photos_api::config::AppConfig;
use private_photos_api::peer::StubPeerResolver;
use private_photos_api::routes::build_router;

const TEST_HOSTNAME: &str = "photos.test.ts.net";
const TEST_ORIGIN: &str = "https://dashboard.example.test";
const OWNER_NODE: &str = "owner-laptop-node-1";
const PHONE_NODE: &str = "phone-pixel-node-1";
const OTHER_NODE: &str = "unapproved-node-1";

const OWNER_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 10));
const PHONE_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 21));
const OTHER_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 99));

fn write_test_certs(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let cert = rcgen::generate_simple_self_signed(vec![TEST_HOSTNAME.to_string()]).unwrap();
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    std::fs::write(&cert_path, cert.cert.pem()).unwrap();
    std::fs::write(&key_path, cert.key_pair.serialize_pem()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    (cert_path, key_path)
}

fn make_static_config(root: &Path, web_dir: Option<&Path>) -> AppConfig {
    let (cert_path, key_path) = write_test_certs(root);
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
        tls_cert_path: cert_path,
        tls_key_path: key_path,
        tailscaled_socket_path: root.join("tailscaled.sock"),
        allow_loopback_bind: true,
        allow_public_devices: false,
        allow_open_enroll: false,
        web_dist_dir: web_dir.map(|p| p.to_path_buf()),
    };
    cfg.validate().unwrap();
    cfg
}

async fn send_static_req(
    router: &axum::Router,
    peer_ip: IpAddr,
    method: Method,
    uri: &str,
    headers: Vec<(&str, &str)>,
) -> (StatusCode, http::HeaderMap, Vec<u8>) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, format!("{TEST_HOSTNAME}:8443"));
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let mut req = builder.body(axum::body::Body::empty()).unwrap();
    req.extensions_mut().insert(PeerConnInfo(SocketAddr::new(peer_ip, 50000)));
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let hdrs = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, hdrs, body)
}

#[tokio::test]
async fn same_origin_static_fallback_enforces_owner_csp_routes_and_api_separation() {
    let dir = TempDir::new().unwrap();
    let web_dir = dir.path().join("web_dist");
    let assets_dir = web_dir.join("assets");
    std::fs::create_dir_all(&assets_dir).unwrap();
    std::fs::write(web_dir.join("index.html"), b"<!doctype html><html><body>Private Photos SPA</body></html>").unwrap();
    std::fs::write(assets_dir.join("app-123.js"), b"console.log('private-photos');").unwrap();
    std::fs::write(assets_dir.join("style-123.css"), b"body{color:#111;}").unwrap();

    let cfg = make_static_config(dir.path(), Some(&web_dir));
    let resolver = Arc::new(StubPeerResolver::new());
    resolver.insert_peer(OWNER_IP, OWNER_NODE);
    resolver.insert_peer(PHONE_IP, PHONE_NODE);
    resolver.insert_peer(OTHER_IP, OTHER_NODE);

    let state = build_app_state(cfg, resolver).await.unwrap();
    let router = build_router(state);

    // 1. Authorized owner browser can load recognized SPA routes without X-Private-Photos-Client header
    for route in ["/", "/overview", "/devices", "/gallery", "/storage"] {
        let (st, hdrs, body) = send_static_req(&router, OWNER_IP, Method::GET, route, vec![]).await;
        assert_eq!(st, StatusCode::OK, "route {route}");
        assert_eq!(
            hdrs.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
            Some("text/html; charset=utf-8"),
        );
        let csp = hdrs
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .unwrap();
        assert!(csp.contains("default-src 'none'"));
        assert!(csp.contains("script-src 'self'"));
        assert!(csp.contains("img-src 'self' blob:"));
        assert!(csp.contains("connect-src 'self'"));
        assert!(csp.contains("frame-ancestors 'none'"));
        assert!(csp.contains("object-src 'none'"));
        assert!(csp.contains("base-uri 'none'"));
        assert_eq!(
            hdrs.get(header::X_CONTENT_TYPE_OPTIONS).and_then(|v| v.to_str().ok()),
            Some("nosniff"),
        );
        assert_eq!(
            hdrs.get(header::REFERRER_POLICY).and_then(|v| v.to_str().ok()),
            Some("no-referrer"),
        );
        assert!(String::from_utf8_lossy(&body).contains("Private Photos SPA"));
    }

    // 2. Owner can load static JS & CSS under /assets/
    let (st_js, hdrs_js, body_js) = send_static_req(&router, OWNER_IP, Method::GET, "/assets/app-123.js", vec![]).await;
    assert_eq!(st_js, StatusCode::OK);
    assert_eq!(
        hdrs_js.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/javascript; charset=utf-8"),
    );
    assert_eq!(body_js, b"console.log('private-photos');");

    let (st_css, hdrs_css, _) = send_static_req(&router, OWNER_IP, Method::GET, "/assets/style-123.css", vec![]).await;
    assert_eq!(st_css, StatusCode::OK);
    assert_eq!(
        hdrs_css.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("text/css; charset=utf-8"),
    );

    // 3. Unrecognized UI routes & API 404s remain 404 (never fall back to index.html)
    let (st_unknown, _, _) = send_static_req(&router, OWNER_IP, Method::GET, "/unknown-page", vec![]).await;
    assert_eq!(st_unknown, StatusCode::NOT_FOUND);

    let (st_api_404, _, body_api_404) = send_static_req(
        &router,
        OWNER_IP,
        Method::GET,
        "/api/v1/admin/missing-endpoint",
        vec![("x-private-photos-client", "admin-v1")],
    )
    .await;
    assert_eq!(st_api_404, StatusCode::NOT_FOUND);
    assert!(String::from_utf8_lossy(&body_api_404).contains("\"not_found\""));

    // 4. Phone and unapproved nodes are forbidden from static shell/assets too
    for bad_ip in [PHONE_IP, OTHER_IP] {
        let (st_root, _, _) = send_static_req(&router, bad_ip, Method::GET, "/", vec![]).await;
        assert_eq!(st_root, StatusCode::FORBIDDEN);
        let (st_asset, _, _) = send_static_req(&router, bad_ip, Method::GET, "/assets/app-123.js", vec![]).await;
        assert_eq!(st_asset, StatusCode::FORBIDDEN);
    }

    // 5. Traversal and admin-API calls without admin header stay blocked
    let (st_trav, _, _) = send_static_req(&router, OWNER_IP, Method::GET, "/assets/../data/db/private_photos.sqlite", vec![]).await;
    assert_eq!(st_trav, StatusCode::NOT_FOUND);
    let (st_no_hdr, _, _) = send_static_req(&router, OWNER_IP, Method::GET, "/api/v1/admin/overview", vec![]).await;
    assert_eq!(st_no_hdr, StatusCode::FORBIDDEN);

    // 6. Same-origin POST with matching private Host+Origin succeeds when web_dist_dir is active
    let post_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/admin/invitations")
        .header(header::HOST, format!("{TEST_HOSTNAME}:8443"))
        .header(header::ORIGIN, format!("https://{TEST_HOSTNAME}:8443"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-private-photos-client", "admin-v1")
        .body(axum::body::Body::from(r#"{"peer_id":"phone-node-9"}"#))
        .unwrap();
    let mut post_req = post_req;
    post_req.extensions_mut().insert(PeerConnInfo(SocketAddr::new(OWNER_IP, 50001)));
    let post_resp = router.clone().oneshot(post_req).await.unwrap();
    assert_eq!(post_resp.status(), StatusCode::CREATED);

    // 7. Reject overlapping or missing web_dist_dir in config validation
    let (cert_path, key_path) = write_test_certs(dir.path());
    let mut cfg_overlap = AppConfig {
        bind_addrs: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)],
        service_hostname: TEST_HOSTNAME.to_string(),
        owner_node_id: OWNER_NODE.to_string(),
        allowed_origins: vec![TEST_ORIGIN.to_string()],
        recovery_epoch: Uuid::new_v4(),
        db_path: dir.path().join("data").join("db").join("p.sqlite"),
        objects_dir: dir.path().join("data").join("objects"),
        staging_dir: dir.path().join("data").join("staging"),
        previews_dir: dir.path().join("data").join("previews"),
        data_root: dir.path().join("data"),
        tls_cert_path: cert_path,
        tls_key_path: key_path,
        tailscaled_socket_path: dir.path().join("tailscaled.sock"),
        allow_loopback_bind: true,
        allow_public_devices: false,
        allow_open_enroll: false,
        web_dist_dir: Some(dir.path().join("data").join("web")),
    };
    std::fs::create_dir_all(cfg_overlap.web_dist_dir.as_ref().unwrap()).unwrap();
    std::fs::write(cfg_overlap.web_dist_dir.as_ref().unwrap().join("index.html"), b"x").unwrap();
    assert!(cfg_overlap.validate().is_err(), "web_dist_dir overlapping data_root must be rejected");
    cfg_overlap.web_dist_dir = Some(dir.path().join("missing_web"));
    assert!(cfg_overlap.validate().is_err(), "missing web_dist_dir must be rejected");
}
