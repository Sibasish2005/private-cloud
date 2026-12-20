use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{FromRequest, FromRequestParts};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use futures_util::{stream, Stream, StreamExt};
use hyper::body::Body as HttpBody;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tracing::info;
use uuid::Uuid;

use crate::config::AppConfig;
use crate::db::Database;
use crate::error::{ApiError, RequestId, RouteTemplate, CURRENT_REQUEST_ID};
use crate::models::{now_utc_ms, validate_canonical_uuid, MAX_JSON_BODY_BYTES};
use crate::peer::{PeerIdentityResolver, PeerInfo, PeerLookupError};
use crate::storage::AdmissionManager;

const MAX_LIVE_INVITES: usize = 8;
const INVITE_TTL_MS: i64 = 10 * 60 * 1000;
const INVITE_SECRET_BYTES: usize = 24;
const INVITE_SECRET_B64_LEN: usize = 32;
const DEVICE_SECRET_BYTES: usize = 32;
const DEVICE_SECRET_B64_LEN: usize = 43;
const MAX_RATE_LIMIT_ENTRIES: usize = 1024;
const RATE_WINDOW: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy)]
pub struct PeerConnInfo(pub SocketAddr);

pub struct AppState {
    pub config: AppConfig,
    pub db: Database,
    pub peer_resolver: Arc<dyn PeerIdentityResolver>,
    pub invites: InviteStore,
    pub rate_limiter: RateLimiter,
    pub admission: AdmissionManager,
    pub healthy: AtomicBool,
}

#[derive(Debug, Clone)]
pub struct LiveGrant {
    pub id: Uuid,
    pub peer_id: String,
    pub secret_sha256: [u8; 32],
    pub expires_ms: i64,
}

pub struct IssuedInvite {
    pub secret: String,
    pub expires_ms: i64,
    pub peer_id: String,
}

#[derive(Debug, Default)]
pub struct InviteStore {
    grants: Mutex<Vec<LiveGrant>>,
    pub redemption_lock: tokio::sync::Mutex<()>,
}

impl InviteStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue(&self, peer_id: String, now_ms: i64) -> Result<IssuedInvite, ApiError> {
        let mut raw_bytes = [0u8; INVITE_SECRET_BYTES];
        OsRng.fill_bytes(&mut raw_bytes);
        let secret = URL_SAFE_NO_PAD.encode(raw_bytes);
        let secret_sha256: [u8; 32] = Sha256::digest(raw_bytes).into();
        let expires_ms = now_ms + INVITE_TTL_MS;

        let mut guard = self.grants.lock().map_err(|_| ApiError::Internal)?;
        guard.retain(|g| g.expires_ms > now_ms);

        // Issuing another invite for the same peer invalidates the first one,
        // except wildcard ("*") invites for public-device onboarding.
        if peer_id != "*" {
            guard.retain(|g| g.peer_id != peer_id);
        }

        if guard.len() >= MAX_LIVE_INVITES {
            let min_wait_ms = guard
                .iter()
                .map(|g| (g.expires_ms - now_ms).max(1000))
                .min()
                .unwrap_or(60_000);
            let retry_after_secs = ((min_wait_ms + 999) / 1000).max(1) as u64;
            return Err(ApiError::RateLimited { retry_after_secs });
        }

        guard.push(LiveGrant {
            id: Uuid::new_v4(),
            peer_id: peer_id.clone(),
            secret_sha256,
            expires_ms,
        });

        Ok(IssuedInvite {
            secret,
            expires_ms,
            peer_id,
        })
    }

    pub fn find_matching(&self, raw_secret: &str, now_ms: i64) -> Result<Option<LiveGrant>, ApiError> {
        if raw_secret.len() != INVITE_SECRET_B64_LEN || raw_secret.contains('=') {
            return Ok(None);
        }
        let Ok(decoded) = URL_SAFE_NO_PAD.decode(raw_secret.as_bytes()) else {
            return Ok(None);
        };
        if decoded.len() != INVITE_SECRET_BYTES {
            return Ok(None);
        }
        let candidate_digest: [u8; 32] = Sha256::digest(&decoded).into();

        let mut guard = self.grants.lock().map_err(|_| ApiError::Internal)?;
        guard.retain(|g| g.expires_ms > now_ms);

        let mut matched: Option<LiveGrant> = None;
        for grant in guard.iter() {
            if bool::from(grant.secret_sha256.ct_eq(&candidate_digest)) {
                matched = Some(grant.clone());
            }
        }
        Ok(matched)
    }

    pub fn consume(&self, grant_id: Uuid) -> Result<(), ApiError> {
        let mut guard = self.grants.lock().map_err(|_| ApiError::Internal)?;
        guard.retain(|g| g.id != grant_id);
        Ok(())
    }

    pub fn verify_still_valid(&self, grant_id: Uuid, now_ms: i64) -> Result<(), ApiError> {
        let mut guard = self.grants.lock().map_err(|_| ApiError::Internal)?;
        guard.retain(|g| g.expires_ms > now_ms);
        if guard.iter().any(|g| g.id == grant_id) {
            Ok(())
        } else {
            Err(ApiError::InvalidCredential("expired or invalid invite"))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RateBucket {
    Enroll,
    Device,
    Admin,
}

impl RateBucket {
    fn limit(self) -> u32 {
        match self {
            RateBucket::Enroll => 5,
            RateBucket::Device => 60,
            RateBucket::Admin => 120,
        }
    }
}

#[derive(Debug)]
struct WindowState {
    started_at: Instant,
    count: u32,
}

#[derive(Debug, Default)]
pub struct RateLimiter {
    entries: Mutex<HashMap<(RateBucket, String), WindowState>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check(&self, bucket: RateBucket, peer_id: &str) -> Result<(), ApiError> {
        self.check_at(bucket, peer_id, Instant::now())
    }

    pub fn check_at(&self, bucket: RateBucket, peer_id: &str, now: Instant) -> Result<(), ApiError> {
        let mut guard = self.entries.lock().map_err(|_| ApiError::Internal)?;

        if guard.len() >= MAX_RATE_LIMIT_ENTRIES {
            guard.retain(|_, v| now.duration_since(v.started_at) < RATE_WINDOW);
            if guard.len() >= MAX_RATE_LIMIT_ENTRIES {
                if let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, v)| v.started_at)
                    .map(|(k, _)| k.clone())
                {
                    guard.remove(&oldest_key);
                }
            }
        }

        let key = (bucket, peer_id.to_string());
        let entry = guard.entry(key).or_insert(WindowState {
            started_at: now,
            count: 0,
        });

        let elapsed = now.duration_since(entry.started_at);
        if elapsed >= RATE_WINDOW {
            entry.started_at = now;
            entry.count = 1;
            return Ok(());
        }

        if entry.count >= bucket.limit() {
            let remaining = RATE_WINDOW.saturating_sub(elapsed).as_secs().max(1);
            return Err(ApiError::RateLimited {
                retry_after_secs: remaining,
            });
        }

        entry.count += 1;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct OwnerPrincipal {
    pub peer_id: String,
}

#[derive(Debug, Clone)]
pub struct DevicePrincipal {
    pub id: Uuid,
    pub id_str: String,
    pub peer_id: String,
}

#[derive(Debug, Clone)]
pub struct InvitePrincipal {
    pub grant_id: Uuid,
    pub peer_id: String,
}

#[derive(Debug, Clone)]
pub enum OwnerOrDevice {
    Owner(OwnerPrincipal),
    Device(DevicePrincipal),
}

pub fn decode_device_secret(raw: &str) -> Result<[u8; DEVICE_SECRET_BYTES], ApiError> {
    if raw.len() != DEVICE_SECRET_B64_LEN || raw.contains('=') {
        return Err(ApiError::InvalidFields(
            "device_secret must be 43-character unpadded base64url",
        ));
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(raw.as_bytes())
        .map_err(|_| ApiError::InvalidFields("device_secret is invalid base64url"))?;
    let bytes: [u8; DEVICE_SECRET_BYTES] = decoded
        .try_into()
        .map_err(|_| ApiError::InvalidFields("device_secret must decode to 32 bytes"))?;
    Ok(bytes)
}

pub(crate) async fn resolve_socket_peer(
    state: &AppState,
    peer_addr: SocketAddr,
) -> Result<PeerInfo, ApiError> {
    state
        .peer_resolver
        .resolve_peer(peer_addr)
        .await
        .map_err(|error| match error {
            PeerLookupError::DaemonUnavailable | PeerLookupError::InvalidResponse => ApiError::Unavailable {
                retry_after_secs: Some(5),
            },
            _ => ApiError::Forbidden("peer identity verification failed"),
        })
}

fn check_admin_browser_headers(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let client_hdr = headers
        .get("x-private-photos-client")
        .and_then(|v| v.to_str().ok());
    if client_hdr != Some("admin-v1") {
        return Err(ApiError::Forbidden("missing or invalid admin client header"));
    }

    let host_hdr = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    if let Some(origin_val) = headers.get(header::ORIGIN) {
        let origin_str = origin_val
            .to_str()
            .map_err(|_| ApiError::Forbidden("invalid origin header"))?;
        if !state.config.is_allowed_origin_for_host(origin_str, host_hdr) {
            return Err(ApiError::Forbidden("disallowed origin"));
        }
    } else {
        if let Some(fetch_site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
            if !matches!(fetch_site, "same-origin" | "none") {
                return Err(ApiError::Forbidden("cross-site request rejected"));
            }
        }
        if let Some(fetch_mode) = headers.get("sec-fetch-mode").and_then(|v| v.to_str().ok()) {
            if matches!(fetch_mode, "navigate" | "no-cors") {
                return Err(ApiError::Forbidden("disallowed fetch mode"));
            }
        }
    }

    Ok(())
}

impl FromRequestParts<Arc<AppState>> for OwnerPrincipal {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        authenticate_owner(state, &parts.extensions, &parts.headers).await
    }
}

pub async fn authenticate_owner(
    state: &AppState,
    extensions: &axum::http::Extensions,
    headers: &HeaderMap,
) -> Result<OwnerPrincipal, ApiError> {
    let peer_addr = extensions
        .get::<PeerConnInfo>()
        .map(|p| p.0)
        .ok_or(ApiError::Forbidden("missing transport peer"))?;
    let peer_info = resolve_socket_peer(state, peer_addr).await?;
    if peer_info.stable_id != state.config.owner_node_id {
        return Err(ApiError::Forbidden("caller is not the owner laptop"));
    }
    check_admin_browser_headers(state, headers)?;
    state
        .rate_limiter
        .check(RateBucket::Admin, &peer_info.stable_id)?;
    Ok(OwnerPrincipal {
        peer_id: peer_info.stable_id,
    })
}

impl FromRequestParts<Arc<AppState>> for DevicePrincipal {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        authenticate_device(state, &parts.extensions, &parts.headers).await
    }
}

pub async fn authenticate_device(
    state: &AppState,
    extensions: &axum::http::Extensions,
    headers: &HeaderMap,
) -> Result<DevicePrincipal, ApiError> {
    let peer_addr = extensions
        .get::<PeerConnInfo>()
        .map(|p| p.0)
        .ok_or(ApiError::Forbidden("missing transport peer"))?;

    let (resolved_peer_id, rate_key) = if state.config.allow_public_devices {
        match resolve_socket_peer(state, peer_addr).await {
            Ok(info) => (Some(info.stable_id.clone()), info.stable_id),
            Err(_) => (None, format!("ip:{}", peer_addr.ip())),
        }
    } else {
        let peer_info = resolve_socket_peer(state, peer_addr).await?;
        (Some(peer_info.stable_id.clone()), peer_info.stable_id)
    };
    state.rate_limiter.check(RateBucket::Device, &rate_key)?;

    let auth_hdr = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or(ApiError::InvalidCredential("missing authorization credential"))?;
    let bearer = auth_hdr
        .strip_prefix("Bearer ")
        .ok_or(ApiError::InvalidCredential("expected Bearer credential"))?;
    let (raw_id, raw_secret) = bearer
        .split_once('.')
        .ok_or(ApiError::InvalidCredential("malformed device bearer credential"))?;

    let device_uuid = validate_canonical_uuid(raw_id)
        .map_err(|_| ApiError::InvalidCredential("invalid installation identifier"))?;
    if raw_secret.len() != DEVICE_SECRET_B64_LEN || raw_secret.contains('=') {
        return Err(ApiError::InvalidCredential("invalid device secret format"));
    }
    let decoded_secret = URL_SAFE_NO_PAD
        .decode(raw_secret.as_bytes())
        .map_err(|_| ApiError::InvalidCredential("invalid device secret encoding"))?;
    if decoded_secret.len() != DEVICE_SECRET_BYTES {
        return Err(ApiError::InvalidCredential("invalid device secret length"));
    }
    let candidate_digest: [u8; 32] = Sha256::digest(&decoded_secret).into();

    let id_str = device_uuid.hyphenated().to_string();
    let Some(row) = state.db.find_device_for_auth(&id_str).await? else {
        return Err(ApiError::InvalidCredential("unknown installation credential"));
    };

    if row.peer_id.starts_with("public-") {
        if !state.config.allow_public_devices {
            return Err(ApiError::Forbidden("public device access is disabled"));
        }
    } else if resolved_peer_id.as_deref() != Some(row.peer_id.as_str()) {
        return Err(ApiError::Forbidden("credential does not match tailnet peer"));
    }

    if row.auth_status == "removed" {
        return Err(ApiError::InvalidCredential("device removed"));
    }
    if row.auth_status == "revoked" {
        return Err(ApiError::Revoked);
    }

    let stored_digest = row
        .token_digest
        .as_deref()
        .filter(|d| d.len() == 32)
        .ok_or(ApiError::InvalidCredential("credential unavailable"))?;
    if !bool::from(stored_digest.ct_eq(&candidate_digest)) {
        return Err(ApiError::InvalidCredential("invalid installation credential"));
    }

    let now_ms = now_utc_ms();
    if now_ms - row.last_seen_ms >= 60_000 {
        let _ = state.db.touch_last_seen_coalesced(&row.id, now_ms).await;
    }

    Ok(DevicePrincipal {
        id: device_uuid,
        id_str: row.id,
        peer_id: row.peer_id,
    })
}

impl FromRequestParts<Arc<AppState>> for InvitePrincipal {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        authenticate_invite(state, &parts.extensions, &parts.headers).await
    }
}

pub async fn authenticate_invite(
    state: &AppState,
    extensions: &axum::http::Extensions,
    headers: &HeaderMap,
) -> Result<InvitePrincipal, ApiError> {
    let peer_addr = extensions
        .get::<PeerConnInfo>()
        .map(|p| p.0)
        .ok_or(ApiError::Forbidden("missing transport peer"))?;

    let (resolved_peer_id, rate_key) = if state.config.allow_public_devices {
        match resolve_socket_peer(state, peer_addr).await {
            Ok(info) => (Some(info.stable_id.clone()), info.stable_id),
            Err(_) => (None, format!("ip:{}", peer_addr.ip())),
        }
    } else {
        let peer_info = resolve_socket_peer(state, peer_addr).await?;
        (Some(peer_info.stable_id.clone()), peer_info.stable_id)
    };
    state.rate_limiter.check(RateBucket::Enroll, &rate_key)?;

    let auth_hdr = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());

    if auth_hdr.is_none() && state.config.allow_public_devices && state.config.allow_open_enroll {
        return Ok(InvitePrincipal {
            grant_id: Uuid::nil(),
            peer_id: resolved_peer_id.unwrap_or_else(|| "*".to_string()),
        });
    }

    let auth_hdr = auth_hdr.ok_or(ApiError::InvalidCredential("missing invite credential"))?;
    let secret = auth_hdr
        .strip_prefix("Invite ")
        .ok_or(ApiError::InvalidCredential("expected Invite credential"))?;

    let now_ms = now_utc_ms();
    let grant = state
        .invites
        .find_matching(secret, now_ms)?
        .ok_or(ApiError::InvalidCredential("expired or invalid invite"))?;

    let principal_peer_id = if grant.peer_id == "*" {
        if !state.config.allow_public_devices {
            return Err(ApiError::Forbidden("wildcard invites require allow_public_devices"));
        }
        resolved_peer_id.unwrap_or_else(|| "*".to_string())
    } else if let Some(ref peer_id) = resolved_peer_id {
        if grant.peer_id != *peer_id {
            return Err(ApiError::Forbidden("invite is bound to a different node"));
        }
        peer_id.clone()
    } else {
        return Err(ApiError::Forbidden("invite requires a matching tailnet peer"));
    };

    Ok(InvitePrincipal {
        grant_id: grant.id,
        peer_id: principal_peer_id,
    })
}

impl FromRequestParts<Arc<AppState>> for OwnerOrDevice {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        if let Some(auth) = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
        {
            if auth.starts_with("Bearer ") {
                let dev = authenticate_device(state, &parts.extensions, &parts.headers).await?;
                return Ok(OwnerOrDevice::Device(dev));
            }
        }
        let owner = authenticate_owner(state, &parts.extensions, &parts.headers).await?;
        Ok(OwnerOrDevice::Owner(owner))
    }
}

pub struct StrictJson<T>(pub T);

pub(crate) const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn bounded_body(
    body: axum::body::Body,
    byte_limit: usize,
    idle_timeout: Duration,
) -> impl Stream<Item = Result<axum::body::Bytes, ApiError>> {
    stream::unfold(Some((body.into_data_stream(), byte_limit)), move |state| async move {
        let (mut stream, remaining) = state?;
        let next = tokio::time::timeout(idle_timeout, async {
            loop {
                match stream.next().await {
                    Some(Ok(bytes)) if bytes.is_empty() => tokio::task::yield_now().await,
                    result => return result,
                }
            }
        })
        .await;
        match next {
            Err(_) => Some((Err(ApiError::RequestTimeout), None)),
            Ok(None) => None,
            Ok(Some(Err(_))) => Some((Err(ApiError::BadRequest("stream read error")), None)),
            Ok(Some(Ok(bytes))) if bytes.len() > remaining => Some((Err(ApiError::PayloadTooLarge), None)),
            Ok(Some(Ok(bytes))) => {
                let left = remaining - bytes.len();
                Some((Ok(bytes), Some((stream, left))))
            }
        }
    })
}

impl<T> FromRequest<Arc<AppState>> for StrictJson<T>
where
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(
        req: Request<axum::body::Body>,
        _state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let (parts, body) = req.into_parts();

        let content_type = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .ok_or(ApiError::UnsupportedMediaType)?;
        let media_type = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if media_type != "application/json" {
            return Err(ApiError::UnsupportedMediaType);
        }

        let mut body = Box::pin(bounded_body(body, MAX_JSON_BODY_BYTES, BODY_IDLE_TIMEOUT));
        let bytes = tokio::time::timeout(BODY_IDLE_TIMEOUT, async {
            let mut bytes = Vec::new();
            while let Some(chunk) = body.next().await {
                bytes.extend_from_slice(&chunk?);
            }
            Ok::<_, ApiError>(bytes)
        })
        .await
        .map_err(|_| ApiError::RequestTimeout)??;

        match serde_json::from_slice::<T>(&bytes) {
            Ok(val) => Ok(StrictJson(val)),
            Err(err) if err.is_syntax() || err.is_eof() => {
                Err(ApiError::BadRequest("malformed JSON body"))
            }
            Err(_) => Err(ApiError::InvalidFields("invalid or unknown JSON fields")),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RouteFamily {
    Admin,
    DeviceOrInvite,
    Health,
    Unknown,
}

fn classify_route(path: &str) -> RouteFamily {
    if path == "/api/v1/health" {
        RouteFamily::Health
    } else if path == "/api/v1/admin" || path.starts_with("/api/v1/admin/") {
        RouteFamily::Admin
    } else if path == "/api/v1/enroll"
        || path == "/api/v1/device"
        || path.starts_with("/api/v1/device/")
    {
        RouteFamily::DeviceOrInvite
    } else {
        RouteFamily::Unknown
    }
}

pub fn has_duplicate_sensitive_header(headers: &HeaderMap) -> bool {
    [
        header::HOST.as_str(),
        header::ORIGIN.as_str(),
        header::AUTHORIZATION.as_str(),
        "x-private-photos-client",
    ]
    .iter()
    .any(|name| headers.get_all(*name).iter().count() > 1)
}

pub fn has_duplicate_framing_header(headers: &HeaderMap) -> bool {
    [
        header::CONTENT_LENGTH.as_str(),
        header::TRANSFER_ENCODING.as_str(),
    ]
    .iter()
    .any(|name| headers.get_all(*name).iter().count() > 1)
}

pub async fn metadata_permit_middleware(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, ApiError> {
    let method = req.method();
    let path = req.uri().path();
    let is_streaming_upload =
        *method == Method::PUT && path.starts_with("/api/v1/device/backups/");
    let is_media_stream = path.starts_with("/api/v1/admin/images/");
    if *method == Method::OPTIONS || is_streaming_upload || is_media_stream {
        return Ok(next.run(req).await);
    }
    let _permit = state.admission.try_acquire_metadata()?;
    Ok(next.run(req).await)
}

pub async fn security_and_trace_middleware(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    mut req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let start = Instant::now();
    let request_id = Uuid::new_v4();
    req.extensions_mut().insert(RequestId(request_id));

    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let family = classify_route(&path);

    if has_duplicate_sensitive_header(req.headers()) {
        let resp = ApiError::Forbidden("duplicate security header")
            .into_response_with_request_id(request_id);
        log_request(request_id, &method, "rejected_dup_header", resp.status(), start);
        return resp;
    }
    if has_duplicate_framing_header(req.headers()) {
        let resp = ApiError::BadRequest("duplicate framing header")
            .into_response_with_request_id(request_id);
        log_request(request_id, &method, "rejected_dup_framing", resp.status(), start);
        return resp;
    }

    let host_hdr = extract_host_or_authority(&req);
    let host_ok = host_hdr
        .as_deref()
        .map(|h| state.config.host_matches(h))
        .unwrap_or(false);
    if !host_ok {
        let resp = ApiError::Forbidden("invalid host").into_response_with_request_id(request_id);
        log_request(request_id, &method, "rejected_host", resp.status(), start);
        return resp;
    }

    let origin_header = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let allowed_origin_hdr = match (&origin_header, family) {
        (Some(origin), RouteFamily::Admin | RouteFamily::Health) => {
            if state
                .config
                .is_allowed_origin_for_host(origin, host_hdr.as_deref())
            {
                HeaderValue::from_str(origin).ok()
            } else {
                let mut resp =
                    ApiError::Forbidden("disallowed origin").into_response_with_request_id(request_id);
                resp.headers_mut()
                    .insert(header::VARY, HeaderValue::from_static("Origin"));
                log_request(request_id, &method, "rejected_origin", resp.status(), start);
                return resp;
            }
        }
        (Some(origin), RouteFamily::Unknown)
            if state.config.web_dist_dir.is_some()
                && matches!(method, Method::GET | Method::HEAD) =>
        {
            if state
                .config
                .is_allowed_origin_for_host(origin, host_hdr.as_deref())
            {
                HeaderValue::from_str(origin).ok()
            } else {
                let mut resp =
                    ApiError::Forbidden("disallowed origin").into_response_with_request_id(request_id);
                resp.headers_mut()
                    .insert(header::VARY, HeaderValue::from_static("Origin"));
                log_request(request_id, &method, "rejected_origin", resp.status(), start);
                return resp;
            }
        }
        (Some(_), _) => {
            let resp = ApiError::Forbidden("cross-origin access is disallowed on this route")
                .into_response_with_request_id(request_id);
            log_request(request_id, &method, "rejected_origin", resp.status(), start);
            return resp;
        }
        (None, _) => None,
    };

    if method == Method::OPTIONS {
        let resp = handle_preflight(family, allowed_origin_hdr.as_ref(), req.headers(), request_id);
        log_request(request_id, &method, "preflight", resp.status(), start);
        return resp;
    }

    if matches!(method, Method::GET | Method::HEAD)
        && (has_declared_request_body(req.headers()) || !req.body().is_end_stream())
    {
        let mut resp = ApiError::BadRequest("GET requests must not include a body")
            .into_response_with_request_id(request_id);
        apply_common_and_cors_headers(&mut resp, family, allowed_origin_hdr.as_ref());
        log_request(request_id, &method, "rejected_get_body", resp.status(), start);
        return resp;
    }

    let mut resp = CURRENT_REQUEST_ID
        .scope(request_id, next.run(req))
        .await;
    let route_label = resp
        .extensions_mut()
        .remove::<RouteTemplate>()
        .map(|rt| rt.0)
        .unwrap_or_else(|| "unmatched".to_string());
    apply_common_and_cors_headers(&mut resp, family, allowed_origin_hdr.as_ref());
    log_request(request_id, &method, &route_label, resp.status(), start);
    resp
}

pub async fn attach_route_template_middleware(
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let matched = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|m| m.as_str().to_string());
    let mut resp = next.run(req).await;
    if let Some(route) = matched {
        resp.extensions_mut().insert(RouteTemplate(route));
    }
    resp
}

fn handle_preflight(
    family: RouteFamily,
    allowed_origin: Option<&HeaderValue>,
    headers: &HeaderMap,
    request_id: Uuid,
) -> Response {
    if !matches!(family, RouteFamily::Admin | RouteFamily::Health) {
        return ApiError::MethodNotAllowed.into_response_with_request_id(request_id);
    }
    let Some(origin_val) = allowed_origin else {
        return ApiError::Forbidden("preflight requires an approved Origin")
            .into_response_with_request_id(request_id);
    };

    let req_method = headers
        .get(header::ACCESS_CONTROL_REQUEST_METHOD)
        .and_then(|v| v.to_str().ok());
    let allowed_methods = match family {
        RouteFamily::Health => "GET, OPTIONS",
        _ => "GET, POST, PUT, OPTIONS",
    };
    if let Some(m) = req_method {
        let ok = match family {
            RouteFamily::Health => matches!(m, "GET" | "OPTIONS"),
            _ => matches!(m, "GET" | "POST" | "PUT" | "OPTIONS"),
        };
        if !ok {
            let mut resp = ApiError::Forbidden("disallowed preflight method")
                .into_response_with_request_id(request_id);
            resp.headers_mut()
                .insert(header::VARY, HeaderValue::from_static("Origin"));
            return resp;
        }
    }

    if let Some(req_hdrs) = headers
        .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
        .and_then(|v| v.to_str().ok())
    {
        for raw in req_hdrs.split(',') {
            let h = raw.trim().to_ascii_lowercase();
            if h.is_empty() {
                continue;
            }
            if !matches!(h.as_str(), "content-type" | "x-private-photos-client") {
                let mut resp = ApiError::Forbidden("disallowed preflight header")
                    .into_response_with_request_id(request_id);
                resp.headers_mut()
                    .insert(header::VARY, HeaderValue::from_static("Origin"));
                return resp;
            }
        }
    }

    let mut resp = Response::new(axum::body::Body::empty());
    *resp.status_mut() = StatusCode::NO_CONTENT;
    let h = resp.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin_val.clone());
    h.insert(header::VARY, HeaderValue::from_static("Origin"));
    h.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static(allowed_methods),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type, X-Private-Photos-Client"),
    );
    h.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    resp
}

fn apply_common_and_cors_headers(
    resp: &mut Response,
    family: RouteFamily,
    allowed_origin: Option<&HeaderValue>,
) {
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));

    if matches!(family, RouteFamily::Admin | RouteFamily::Health) {
        h.insert(header::VARY, HeaderValue::from_static("Origin"));
        if let Some(origin_val) = allowed_origin {
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin_val.clone());
            h.insert(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                HeaderValue::from_static("Retry-After"),
            );
        }
    }
}

fn extract_host_or_authority<B>(req: &Request<B>) -> Option<String> {
    if let Some(host) = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()) {
        return Some(host.to_string());
    }
    req.uri()
        .authority()
        .map(|a| a.as_str().to_string())
}

fn has_declared_request_body(headers: &HeaderMap) -> bool {
    if headers.contains_key(header::TRANSFER_ENCODING) {
        return true;
    }
    if let Some(cl) = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
    {
        return cl.trim() != "0";
    }
    false
}

fn log_request(
    request_id: Uuid,
    method: &Method,
    route: &str,
    status: StatusCode,
    start: Instant,
) {
    let duration_ms = start.elapsed().as_millis() as u64;
    info!(
        event = "http_request",
        request_id = %request_id,
        method = %method,
        route = %route,
        status = status.as_u16(),
        duration_ms = duration_ms
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn body_idle_deadline_and_size_limit() {
        use axum::body::{Body, Bytes};
        use std::convert::Infallible;

        let chunks = stream::iter([Ok::<_, Infallible>(Bytes::from_static(b"abc"))])
            .chain(stream::pending());
        let idle = Duration::from_millis(20);
        let mut body = Box::pin(bounded_body(Body::from_stream(chunks), 3, idle));
        assert_eq!(body.next().await.unwrap().unwrap(), "abc");
        assert!(matches!(body.next().await, Some(Err(ApiError::RequestTimeout))));
        assert!(body.next().await.is_none());

        let mut body = Box::pin(bounded_body(Body::from("abcd"), 3, idle));
        assert!(matches!(body.next().await, Some(Err(ApiError::PayloadTooLarge))));
    }

    #[test]
    fn invite_expires_after_ttl_and_rejects_malformed_secrets() {
        let store = InviteStore::new();
        let t0 = 1_000_000_i64;
        let issued = store.issue("phone-1".to_string(), t0).unwrap();

        // Valid just before 10 min TTL
        let valid = store
            .find_matching(&issued.secret, t0 + INVITE_TTL_MS - 1)
            .unwrap()
            .expect("invite valid before expiry");
        assert_eq!(valid.peer_id, "phone-1");
        assert!(store
            .verify_still_valid(valid.id, t0 + INVITE_TTL_MS - 1)
            .is_ok());

        // Malformed / padded / wrong-length secrets do not match
        assert!(store.find_matching("short", t0 + 1).unwrap().is_none());
        assert!(store
            .find_matching(&format!("{}=", &issued.secret[..31]), t0 + 1)
            .unwrap()
            .is_none());

        // Expired exactly at TTL boundary
        assert!(store
            .find_matching(&issued.secret, t0 + INVITE_TTL_MS)
            .unwrap()
            .is_none());
        assert!(store
            .verify_still_valid(valid.id, t0 + INVITE_TTL_MS)
            .is_err());
    }

    #[test]
    fn decode_device_secret_enforces_unpadded_32_byte_base64url() {
        let valid = URL_SAFE_NO_PAD.encode([42u8; 32]);
        assert_eq!(valid.len(), 43);
        assert_eq!(decode_device_secret(&valid).unwrap(), [42u8; 32]);

        let padded = format!("{valid}=");
        assert!(decode_device_secret(&padded).is_err());
        assert!(decode_device_secret("too-short").is_err());
        let bad_chars = format!("{}!", &valid[..42]);
        assert!(decode_device_secret(&bad_chars).is_err());
    }

    #[test]
    fn rate_limiter_resets_after_window_and_caps_entries() {
        let limiter = RateLimiter::new();
        let t0 = Instant::now();

        for _ in 0..5 {
            assert!(limiter.check_at(RateBucket::Enroll, "peer-a", t0).is_ok());
        }
        assert!(matches!(
            limiter.check_at(RateBucket::Enroll, "peer-a", t0 + Duration::from_secs(10)),
            Err(ApiError::RateLimited { retry_after_secs: 50 })
        ));

        // After 60 seconds window resets cleanly
        assert!(limiter
            .check_at(RateBucket::Enroll, "peer-a", t0 + RATE_WINDOW)
            .is_ok());

        // Bounded map capacity eviction at 1024 entries
        for i in 0..MAX_RATE_LIMIT_ENTRIES {
            let key = format!("bounded-peer-{i}");
            assert!(limiter
                .check_at(RateBucket::Device, &key, t0 + Duration::from_millis(i as u64))
                .is_ok());
        }
        assert!(limiter
            .check_at(
                RateBucket::Device,
                "overflow-peer",
                t0 + Duration::from_secs(2)
            )
            .is_ok());
        let guard = limiter.entries.lock().unwrap();
        assert!(guard.len() <= MAX_RATE_LIMIT_ENTRIES);
    }

    #[test]
    fn detects_duplicate_security_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("photos.test.ts.net"));
        headers.append(header::HOST, HeaderValue::from_static("evil.example"));
        assert!(has_duplicate_sensitive_header(&headers));
    }
}
