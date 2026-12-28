pub mod admin;
pub mod device;
pub mod enroll;
pub mod health;

use std::fs;
use std::path::Component;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{FromRequestParts, Path};
use axum::http::request::Parts;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post, put};
use axum::Router;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::auth::{
    attach_route_template_middleware, metadata_permit_middleware, resolve_socket_peer, security_and_trace_middleware,
    AppState, DevicePrincipal, InvitePrincipal, OwnerOrDevice, OwnerPrincipal, PeerConnInfo,
};
use crate::error::ApiError;
use crate::models::validate_canonical_uuid;

pub struct StrictQuery<T>(pub T);

impl<T> FromRequestParts<Arc<AppState>> for StrictQuery<T>
where
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        match axum::extract::Query::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Query(inner)) => Ok(StrictQuery(inner)),
            Err(_) => Err(ApiError::BadRequest("invalid or unknown query parameters")),
        }
    }
}

pub struct StrictPathUuid(pub Uuid);

impl FromRequestParts<Arc<AppState>> for StrictPathUuid {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let Path(raw) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::BadRequest("missing identifier in path"))?;
        let parsed = validate_canonical_uuid(&raw)
            .map_err(|_| ApiError::BadRequest("identifier must be a canonical UUID"))?;
        Ok(StrictPathUuid(parsed))
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let device_routes = Router::new()
        .route("/status", get(device::get_status))
        .route("/report", put(device::put_report))
        .route("/contacts", put(device::put_contacts_sync))
        .route(
            "/backups/{source_key}",
            put(device::put_backup).get(device::get_backup_receipt),
        )
        .route("/", any(device_fallback))
        .route("/{*rest}", any(device_fallback))
        .method_not_allowed_fallback(device_method_not_allowed);

    let admin_routes = Router::new()
        .route("/invitations", post(admin::post_invitations))
        .route("/devices", get(admin::get_devices))
        .route(
            "/devices/{id}/revocation",
            put(admin::put_device_revocation),
        )
        .route("/devices/{id}/reopen", put(admin::put_device_reopen))
        .route("/devices/{id}/command", post(admin::post_device_command))
        .route("/devices/{id}", delete(admin::delete_device))
        .route("/overview", get(admin::get_overview))
        .route("/settings", get(admin::get_settings).put(admin::put_settings))
        .route("/storage", get(admin::get_storage))
        .route("/gallery", get(admin::get_gallery))
        .route("/gallery/zip", get(admin::get_gallery_zip))
        .route("/contacts", get(admin::get_contacts))
        .route("/contacts/batch-delete", post(admin::post_batch_delete_contacts))
        .route("/contacts/{id}", delete(admin::delete_contact))
        .route("/call-logs", get(admin::get_call_logs))
        .route("/images/batch-delete", post(admin::post_batch_delete_images))
        .route("/images/{id}", delete(admin::delete_image))
        .route("/images/{id}/preview", get(admin::get_image_preview))
        .route("/images/{id}/original", get(admin::get_image_original))
        .route("/", any(admin_fallback))
        .route("/{*rest}", any(admin_fallback))
        .method_not_allowed_fallback(admin_method_not_allowed);

    let api_v1 = Router::new()
        .route(
            "/health",
            get(health::get_health).fallback(health_method_not_allowed),
        )
        .route(
            "/enroll",
            post(enroll::post_enroll).fallback(enroll_method_not_allowed),
        )
        .nest("/device", device_routes)
        .nest("/admin", admin_routes)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            metadata_permit_middleware,
        ));

    Router::new()
        .nest("/api/v1", api_v1)
        .fallback(root_fallback)
        .route_layer(middleware::from_fn(attach_route_template_middleware))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_and_trace_middleware,
        ))
        .with_state(state)
}

async fn device_fallback(_device: DevicePrincipal) -> ApiError {
    ApiError::NotFound
}

async fn device_method_not_allowed(_device: DevicePrincipal) -> ApiError {
    ApiError::MethodNotAllowed
}

async fn admin_fallback(_owner: OwnerPrincipal) -> ApiError {
    ApiError::NotFound
}

async fn admin_method_not_allowed(_owner: OwnerPrincipal) -> ApiError {
    ApiError::MethodNotAllowed
}

async fn health_method_not_allowed(_principal: OwnerOrDevice) -> ApiError {
    ApiError::MethodNotAllowed
}

async fn enroll_method_not_allowed(_invite: InvitePrincipal) -> ApiError {
    ApiError::MethodNotAllowed
}

const STATIC_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' blob:; connect-src 'self'; font-src 'none'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

async fn root_fallback(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    req: axum::extract::Request,
) -> Response {
    let Some(PeerConnInfo(peer_addr)) = req.extensions().get::<PeerConnInfo>().copied() else {
        return ApiError::Forbidden("peer identity verification failed").into_response();
    };
    let peer_info = match resolve_socket_peer(&state, peer_addr).await {
        Ok(peer) => peer,
        Err(error) => return error.into_response(),
    };

    let Some(ref web_dir) = state.config.web_dist_dir else {
        return ApiError::NotFound.into_response();
    };

    if peer_info.stable_id != state.config.owner_node_id {
        return ApiError::Forbidden("caller is not the owner laptop").into_response();
    }

    if let Some(fetch_site) = req
        .headers()
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
    {
        if !matches!(fetch_site, "same-origin" | "same-site" | "none") {
            return ApiError::Forbidden("cross-site static access rejected").into_response();
        }
    }

    let method = req.method().clone();
    if !matches!(method, Method::GET | Method::HEAD) {
        return ApiError::MethodNotAllowed.into_response();
    }

    let path = req.uri().path();
    let is_head = method == Method::HEAD;

    if matches!(
        path,
        "/" | "/overview" | "/devices" | "/gallery" | "/storage"
    ) || path.starts_with("/gallery/")
    {
        return serve_static_file(web_dir, &web_dir.join("index.html"), "text/html; charset=utf-8", is_head);
    }

    if let Some(rel) = path.strip_prefix("/assets/") {
        if rel.is_empty()
            || rel.starts_with('/')
            || rel.contains('\\')
            || rel.contains('\0')
        {
            return ApiError::NotFound.into_response();
        }
        let rel_path = std::path::Path::new(rel);
        if rel_path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return ApiError::NotFound.into_response();
        }
        let Some(mime) = static_asset_mime(rel_path) else {
            return ApiError::NotFound.into_response();
        };
        let assets_root = web_dir.join("assets");
        let target = assets_root.join(rel_path);
        return serve_static_file(&assets_root, &target, mime, is_head);
    }

    ApiError::NotFound.into_response()
}

fn static_asset_mime(path: &std::path::Path) -> Option<&'static str> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("js" | "mjs") => Some("application/javascript; charset=utf-8"),
        Some("css") => Some("text/css; charset=utf-8"),
        Some("svg") => Some("image/svg+xml"),
        Some("png") => Some("image/png"),
        Some("json") | Some("webmanifest") => Some("application/json; charset=utf-8"),
        _ => None,
    }
}

fn serve_static_file(
    expected_root: &std::path::Path,
    candidate: &std::path::Path,
    mime_type: &'static str,
    head_only: bool,
) -> Response {
    let Ok(canon_root) = fs::canonicalize(expected_root) else {
        return ApiError::NotFound.into_response();
    };
    let Ok(meta) = fs::symlink_metadata(candidate) else {
        return ApiError::NotFound.into_response();
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return ApiError::NotFound.into_response();
    }
    let Ok(canon_file) = fs::canonicalize(candidate) else {
        return ApiError::NotFound.into_response();
    };
    if !canon_file.starts_with(&canon_root) {
        return ApiError::NotFound.into_response();
    }

    let body = if head_only {
        Body::empty()
    } else {
        match fs::read(&canon_file) {
            Ok(bytes) => Body::from(bytes),
            Err(_) => return ApiError::NotFound.into_response(),
        }
    };

    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime_type));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(STATIC_CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}
