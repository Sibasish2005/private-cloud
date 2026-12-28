use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::io::ReaderStream;

use crate::auth::{AppState, OwnerPrincipal, StrictJson};
use crate::db::{DeviceRow, GalleryFilter};
use crate::error::ApiError;
use crate::models::{
    encode_sha256_lowercase_hex, format_ms_rfc3339, now_utc_ms, parse_rfc3339_ms,
    validate_canonical_uuid, validate_folder, validate_peer_id, BatchDeleteContactsRequest,
    BatchDeleteImagesRequest, CallLogDto, CallLogsQuery, ContactDto, ContactsQuery,
    CreateInvitationRequest, CreateInvitationResponse, DeleteContactsResponse,
    DeleteImagesResponse, DeviceCommandRequest, DeviceDto, DevicesQuery, EmptyObject,
    GalleryItemDto, GalleryQuery, OverviewResponse, Page, PendingPreviewDto, SettingsDto,
    DEFAULT_PAGE_LIMIT, MAX_CURSOR_BYTES, MAX_FILE_BYTES_CAP, MAX_PAGE_LIMIT,
    MIN_MVP_RESERVE_BYTES,
};
use crate::routes::device::{compute_headroom, evaluate_acceptance};
use crate::routes::{StrictPathUuid, StrictQuery};
use crate::storage::{
    canonical_path_from_storage_key, derive_preview_path, derive_storage_key, generate_preview_jpeg,
    MAX_PREVIEW_BYTES,
};

const RECENT_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
const STREAM_CHUNK_SIZE: usize = 64 * 1024;

#[derive(Debug, Serialize, Deserialize)]
struct DevicesCursorPayload {
    v: u8,
    ms: i64,
    id: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct GalleryCursorPayload {
    v: u8,
    ms: i64,
    id: String,
    sig: String,
}

fn encode_devices_cursor(ms: i64, id: String) -> Result<String, ApiError> {
    let payload = DevicesCursorPayload { v: 1, ms, id };
    let json = serde_json::to_vec(&payload).map_err(|_| ApiError::Internal)?;
    Ok(URL_SAFE_NO_PAD.encode(json))
}

fn decode_devices_cursor(raw: &str) -> Result<(i64, String), ApiError> {
    if raw.is_empty() || raw.len() > MAX_CURSOR_BYTES {
        return Err(ApiError::BadRequest("invalid cursor length"));
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(raw.as_bytes())
        .map_err(|_| ApiError::BadRequest("malformed cursor encoding"))?;
    let payload: DevicesCursorPayload = serde_json::from_slice(&decoded)
        .map_err(|_| ApiError::BadRequest("malformed cursor payload"))?;
    if payload.v != 1 {
        return Err(ApiError::BadRequest("unsupported cursor version"));
    }
    validate_canonical_uuid(&payload.id).map_err(|_| ApiError::BadRequest("invalid cursor id"))?;
    Ok((payload.ms, payload.id))
}

fn encode_gallery_cursor(ms: i64, id: String, sig: String) -> Result<String, ApiError> {
    let payload = GalleryCursorPayload { v: 1, ms, id, sig };
    let json = serde_json::to_vec(&payload).map_err(|_| ApiError::Internal)?;
    Ok(URL_SAFE_NO_PAD.encode(json))
}

fn decode_gallery_cursor(raw: &str, expected_sig: &str) -> Result<(i64, String), ApiError> {
    if raw.is_empty() || raw.len() > MAX_CURSOR_BYTES {
        return Err(ApiError::BadRequest("invalid cursor length"));
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(raw.as_bytes())
        .map_err(|_| ApiError::BadRequest("malformed cursor encoding"))?;
    let payload: GalleryCursorPayload = serde_json::from_slice(&decoded)
        .map_err(|_| ApiError::BadRequest("malformed cursor payload"))?;
    if payload.v != 1 || payload.sig != expected_sig {
        return Err(ApiError::BadRequest("cursor does not match query filters"));
    }
    validate_canonical_uuid(&payload.id).map_err(|_| ApiError::BadRequest("invalid cursor id"))?;
    Ok((payload.ms, payload.id))
}

fn compute_gallery_filter_sig(filter: &GalleryFilter) -> String {
    let raw = serde_json::to_vec(&(
        &filter.device_id,
        filter.from_ms,
        filter.to_ms,
        &filter.folder,
        &filter.q_ascii_lower,
    ))
    .unwrap_or_default();
    encode_sha256_lowercase_hex(&Sha256::digest(&raw))
}

fn map_device_row(row: DeviceRow) -> Result<DeviceDto, ApiError> {
    let enrolled_at = format_ms_rfc3339(row.enrolled_ms).map_err(|_| ApiError::Internal)?;
    let last_seen_at = format_ms_rfc3339(row.last_seen_ms).map_err(|_| ApiError::Internal)?;
    let last_success_at = match row.last_success_ms {
        Some(ms) => Some(format_ms_rfc3339(ms).map_err(|_| ApiError::Internal)?),
        None => None,
    };
    let revoked_at = match row.revoked_ms {
        Some(ms) => Some(format_ms_rfc3339(ms).map_err(|_| ApiError::Internal)?),
        None => None,
    };
    let reported_at = match row.reported_ms {
        Some(ms) => Some(format_ms_rfc3339(ms).map_err(|_| ApiError::Internal)?),
        None => None,
    };
    let pending_command_at = match row.pending_command_at_ms {
        Some(ms) => Some(format_ms_rfc3339(ms).map_err(|_| ApiError::Internal)?),
        None => None,
    };
    let last_command_ack_at = match row.last_command_ack_at_ms {
        Some(ms) => Some(format_ms_rfc3339(ms).map_err(|_| ApiError::Internal)?),
        None => None,
    };

    Ok(DeviceDto {
        id: row.id,
        display_name: row.display_name,
        android_version: row.android_version,
        app_version: row.app_version,
        enrolled_at,
        last_seen_at,
        last_success_at,
        auth_status: row.auth_status,
        revoked_at,
        completed_count: row.completed_count,
        reported_state: row.reported_state,
        reported_pending: row.reported_pending,
        reported_blocked: row.reported_blocked,
        reported_error: row.reported_error,
        reported_at,
        battery_pct: row.battery_pct,
        is_charging: row.is_charging,
        battery_opt_ignored: row.battery_opt_ignored,
        network_type: row.network_type,
        last_error_detail: row.last_error_detail,
        pending_command: row.pending_command,
        pending_command_at,
        last_command_ack: row.last_command_ack,
        last_command_ack_at,
    })
}

pub async fn post_invitations(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictJson(req): StrictJson<CreateInvitationRequest>,
) -> Result<(StatusCode, Json<CreateInvitationResponse>), ApiError> {
    let normalized_peer = req.peer_id.trim().to_string();
    let is_wildcard = state.config.allow_public_devices && normalized_peer == "*";
    if !is_wildcard {
        validate_peer_id(&normalized_peer).map_err(ApiError::InvalidFields)?;
        if normalized_peer == state.config.owner_node_id {
            return Err(ApiError::InvalidFields(
                "peer_id must be distinct from the owner laptop node",
            ));
        }

        if state.db.has_active_peer(&normalized_peer).await? {
            return Err(ApiError::AlreadyEnrolled);
        }
    }

    let issued = state.invites.issue(normalized_peer, now_utc_ms())?;
    let expires_at = format_ms_rfc3339(issued.expires_ms).map_err(|_| ApiError::Internal)?;
    Ok((
        StatusCode::CREATED,
        Json(CreateInvitationResponse {
            invite: issued.secret,
            expires_at,
            peer_id: issued.peer_id,
        }),
    ))
}

pub async fn get_devices(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictQuery(query): StrictQuery<DevicesQuery>,
) -> Result<Json<Page<DeviceDto>>, ApiError> {
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_LIMIT);
    if !(1..=MAX_PAGE_LIMIT).contains(&limit) {
        return Err(ApiError::BadRequest("limit must be between 1 and 100"));
    }
    let cursor = match query.cursor.as_deref() {
        Some(c) => Some(decode_devices_cursor(c)?),
        None => None,
    };

    let (rows, next) = state.db.list_devices(limit, cursor).await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        items.push(map_device_row(row)?);
    }
    let next_cursor = match next {
        Some((ms, id)) => Some(encode_devices_cursor(ms, id)?),
        None => None,
    };

    Ok(Json(Page {
        items,
        next_cursor,
        total_count: None,
    }))
}

pub async fn put_device_revocation(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictPathUuid(device_id): StrictPathUuid,
    StrictJson(_body): StrictJson<EmptyObject>,
) -> Result<Json<DeviceDto>, ApiError> {
    let device_id_str = device_id.hyphenated().to_string();
    let Some(row) = state.db.revoke_device(&device_id_str, now_utc_ms()).await? else {
        return Err(ApiError::NotFound);
    };
    Ok(Json(map_device_row(row)?))
}

pub async fn put_device_reopen(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictPathUuid(device_id): StrictPathUuid,
    StrictJson(_body): StrictJson<EmptyObject>,
) -> Result<Json<DeviceDto>, ApiError> {
    let device_id_str = device_id.hyphenated().to_string();
    let Some(row) = state.db.reopen_device(&device_id_str).await? else {
        return Err(ApiError::NotFound);
    };
    Ok(Json(map_device_row(row)?))
}

pub async fn post_device_command(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictPathUuid(device_id): StrictPathUuid,
    StrictJson(req): StrictJson<DeviceCommandRequest>,
) -> Result<Json<DeviceDto>, ApiError> {
    let cmd = req.command.trim();
    if !matches!(cmd, "ping" | "scan_now" | "upload_now" | "sync_contacts") {
        return Err(ApiError::InvalidFields(
            "command must be one of: ping, scan_now, upload_now, sync_contacts",
        ));
    }
    let device_id_str = device_id.hyphenated().to_string();
    let Some(row) = state
        .db
        .queue_device_command(&device_id_str, cmd, now_utc_ms())
        .await?
    else {
        return Err(ApiError::NotFound);
    };
    Ok(Json(map_device_row(row)?))
}

pub async fn delete_device(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictPathUuid(device_id): StrictPathUuid,
) -> Result<StatusCode, ApiError> {
    let device_id_str = device_id.hyphenated().to_string();
    if !state.db.remove_device(&device_id_str, now_utc_ms()).await? {
        return Err(ApiError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_overview(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
) -> Result<Json<OverviewResponse>, ApiError> {
    let now_ms = now_utc_ms();
    let cutoff = now_ms - RECENT_WINDOW_MS;
    let stats = state.db.get_overview_stats(cutoff).await?;
    let settings = state.db.get_settings().await?;
    let (_, avail_bytes) = state.admission.cached_fs_space(&state.config.objects_dir)?;
    let (outstanding_orig, unwritten_res, _, _) = state.admission.snapshot();
    let headroom = compute_headroom(
        avail_bytes,
        &settings,
        stats.original_bytes,
        outstanding_orig,
        unwritten_res,
    );
    let last_success_at = match stats.last_success_ms {
        Some(ms) => Some(format_ms_rfc3339(ms).map_err(|_| ApiError::Internal)?),
        None => None,
    };
    let as_of = format_ms_rfc3339(now_ms).map_err(|_| ApiError::Internal)?;
    let health = if state.healthy.load(Ordering::Acquire)
        && !state.admission.integrity_hold.load(Ordering::Acquire)
    {
        "ready"
    } else {
        "degraded"
    };

    Ok(Json(OverviewResponse {
        device_count: stats.device_count,
        recent_device_count: stats.recent_device_count,
        verified_image_count: stats.verified_image_count,
        original_bytes: stats.original_bytes,
        effective_headroom_bytes: headroom.effective_headroom_bytes,
        last_success_at,
        health,
        as_of,
    }))
}

pub async fn get_settings(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
) -> Result<Json<SettingsDto>, ApiError> {
    Ok(Json(state.db.get_settings().await?))
}

pub async fn put_settings(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictJson(req): StrictJson<SettingsDto>,
) -> Result<Json<SettingsDto>, ApiError> {
    let fs_total_u64 = fs2::total_space(&state.config.objects_dir).map_err(|_| {
        ApiError::Unavailable {
            retry_after_secs: Some(5),
        }
    })?;
    let fs_total = i64::try_from(fs_total_u64).unwrap_or(i64::MAX);

    if req.quota_bytes <= 0
        || req.reserve_bytes < MIN_MVP_RESERVE_BYTES
        || req.quota_bytes > fs_total
        || req.reserve_bytes > fs_total
        || req.quota_bytes.saturating_add(req.reserve_bytes) > fs_total
        || !(1..=MAX_FILE_BYTES_CAP).contains(&req.max_file_bytes)
        || req.max_file_bytes > req.quota_bytes
        || req.version < 1
    {
        return Err(ApiError::InvalidPolicy(
            "settings violate quota, reserve, or file size limits",
        ));
    }

    let updated = state.db.update_settings(&req).await?;
    Ok(Json(updated))
}

pub async fn get_storage(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
) -> Result<Json<crate::models::StorageDto>, ApiError> {
    let settings = state.db.get_settings().await?;
    let used_original_bytes = state.db.get_used_original_bytes().await?;
    let (total_u64, avail_u64) = state.admission.cached_fs_space(&state.config.objects_dir)?;
    let (outstanding_orig, unwritten_res, staging_bytes, preview_bytes) =
        state.admission.snapshot();
    let headroom = compute_headroom(
        avail_u64,
        &settings,
        used_original_bytes,
        outstanding_orig,
        unwritten_res,
    );
    let (accepting, reason) = evaluate_acceptance(&state, &settings, &headroom, None);
    let measured_at = format_ms_rfc3339(now_utc_ms()).map_err(|_| ApiError::Internal)?;

    Ok(Json(crate::models::StorageDto {
        total_bytes: i64::try_from(total_u64).unwrap_or(i64::MAX),
        available_bytes: i64::try_from(avail_u64).unwrap_or(i64::MAX),
        original_bytes: used_original_bytes,
        preview_bytes,
        temp_bytes: staging_bytes,
        quota_bytes: settings.quota_bytes,
        reserve_bytes: settings.reserve_bytes,
        max_file_bytes: settings.max_file_bytes,
        effective_headroom_bytes: headroom.effective_headroom_bytes,
        owner_accepting: settings.accepting,
        accepting,
        reason,
        measured_at,
    }))
}

fn parse_gallery_filter(query: &GalleryQuery) -> Result<GalleryFilter, ApiError> {
    let device_id = match query.device_id.as_deref() {
        Some(d) => Some(
            validate_canonical_uuid(d)
                .map_err(|_| ApiError::BadRequest("invalid device_id"))?
                .hyphenated()
                .to_string(),
        ),
        None => None,
    };
    let from_ms = match query.from.as_deref() {
        Some(f) => Some(parse_rfc3339_ms(f).map_err(|_| ApiError::BadRequest("invalid from time"))?),
        None => None,
    };
    let to_ms = match query.to.as_deref() {
        Some(t) => Some(parse_rfc3339_ms(t).map_err(|_| ApiError::BadRequest("invalid to time"))?),
        None => None,
    };
    if let (Some(f), Some(t)) = (from_ms, to_ms) {
        if f >= t {
            return Err(ApiError::BadRequest("from must be strictly before to"));
        }
    }
    let folder = match query.folder.as_deref() {
        Some(fl) => {
            validate_folder(fl).map_err(|_| ApiError::BadRequest("invalid folder filter"))?;
            Some(fl.to_string())
        }
        None => None,
    };
    let q_ascii_lower = match query.q.as_deref() {
        Some(q) => {
            if q.is_empty()
                || q.len() > 128
                || !q.is_ascii()
                || q.chars().any(|c| c.is_control())
            {
                return Err(ApiError::BadRequest("invalid filename search query q"));
            }
            Some(q.to_ascii_lowercase())
        }
        None => None,
    };

    Ok(GalleryFilter {
        device_id,
        from_ms,
        to_ms,
        folder,
        q_ascii_lower,
    })
}

pub async fn get_gallery(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictQuery(query): StrictQuery<GalleryQuery>,
) -> Result<Json<Page<GalleryItemDto>>, ApiError> {
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_LIMIT);
    if !(1..=MAX_PAGE_LIMIT).contains(&limit) {
        return Err(ApiError::BadRequest("limit must be between 1 and 100"));
    }

    let filter = parse_gallery_filter(&query)?;
    let filter_sig = compute_gallery_filter_sig(&filter);
    let cursor = match query.cursor.as_deref() {
        Some(c) => Some(decode_gallery_cursor(c, &filter_sig)?),
        None => None,
    };

    let (rows, next) = state.db.query_gallery(&filter, limit, cursor).await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let backed_up_at = format_ms_rfc3339(row.backed_up_ms).map_err(|_| ApiError::Internal)?;
        let captured_at = match row.captured_ms {
            Some(ms) => Some(format_ms_rfc3339(ms).map_err(|_| ApiError::Internal)?),
            None => None,
        };
        items.push(GalleryItemDto {
            receipt_id: row.receipt_id,
            image_id: row.image_id,
            device_id: row.device_id,
            filename: row.filename,
            folder: row.folder,
            captured_at,
            backed_up_at,
            mime_type: row.mime_type,
            width: row.width,
            height: row.height,
            size_bytes: row.size_bytes,
        });
    }

    let total_count = Some(state.db.count_gallery(&filter).await?);

    let next_cursor = match next {
        Some((ms, id)) => Some(encode_gallery_cursor(ms, id, filter_sig)?),
        None => None,
    };

    Ok(Json(Page {
        items,
        next_cursor,
        total_count,
    }))
}

async fn perform_delete_images(
    state: &Arc<AppState>,
    image_ids: &[String],
) -> Result<DeleteImagesResponse, ApiError> {
    if image_ids.is_empty() {
        return Ok(DeleteImagesResponse {
            deleted_count: 0,
            deleted_ids: Vec::new(),
        });
    }

    // A concurrent re-upload must never reuse a file between catalog deletion
    // and unlink. Keep the guard in the worker even if the client disconnects.
    let mutation = state.admission.original_mutations.clone().lock_owned().await;
    let deleted = state.db.delete_images_by_ids(image_ids).await?;
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let _mutation = mutation;
        remove_owner_selected_files(&state, deleted)
    })
    .await
    .map_err(|_| ApiError::Internal)?
}

fn remove_owner_selected_files(
    state: &AppState,
    deleted: Vec<(String, String)>,
) -> Result<DeleteImagesResponse, ApiError> {
    let mut deleted_ids = Vec::with_capacity(deleted.len());
    for (id, sha_hex) in deleted {
        let object_path = canonical_path_from_storage_key(
            &state.config.objects_dir,
            &derive_storage_key(&sha_hex),
        )?;
        if let Err(err) = fs::remove_file(&object_path) {
            if err.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    image_id = %id,
                    path = %object_path.display(),
                    error = %err,
                    "failed to remove original image file from disk"
                );
            }
        }

        let preview_path = derive_preview_path(&state.config.previews_dir, &sha_hex);
        if let Ok(meta) = fs::symlink_metadata(&preview_path) {
            let prev_len = i64::try_from(meta.len()).unwrap_or(0);
            if fs::remove_file(&preview_path).is_ok() && prev_len > 0 {
                state.admission.adjust_preview_bytes(-prev_len);
            }
        }

        deleted_ids.push(id);
    }

    if !deleted_ids.is_empty() {
        state.admission.invalidate_fs_cache();
    }

    Ok(DeleteImagesResponse {
        deleted_count: deleted_ids.len(),
        deleted_ids,
    })
}

pub async fn delete_image(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictPathUuid(image_id): StrictPathUuid,
) -> Result<Json<DeleteImagesResponse>, ApiError> {
    let resp = perform_delete_images(&state, &[image_id.hyphenated().to_string()]).await?;
    if resp.deleted_count == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(Json(resp))
}

pub async fn post_batch_delete_images(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictJson(body): StrictJson<BatchDeleteImagesRequest>,
) -> Result<Json<DeleteImagesResponse>, ApiError> {
    if body.image_ids.is_empty() || body.image_ids.len() > MAX_PAGE_LIMIT as usize {
        return Err(ApiError::BadRequest("image_ids must contain 1 to 100 items"));
    }

    let mut validated_ids = Vec::with_capacity(body.image_ids.len());
    for raw_id in &body.image_ids {
        let trimmed = raw_id.trim();
        validate_canonical_uuid(trimmed).map_err(ApiError::BadRequest)?;
        if !validated_ids.iter().any(|existing| existing == trimmed) {
            validated_ids.push(trimmed.to_string());
        }
    }

    let resp = perform_delete_images(&state, &validated_ids).await?;
    Ok(Json(resp))
}

pub async fn delete_contact(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictPathUuid(contact_id): StrictPathUuid,
) -> Result<Json<DeleteContactsResponse>, ApiError> {
    let deleted_ids = state
        .db
        .delete_contacts_by_ids(&[contact_id.hyphenated().to_string()])
        .await?;
    if deleted_ids.is_empty() {
        return Err(ApiError::NotFound);
    }
    Ok(Json(DeleteContactsResponse {
        deleted_count: deleted_ids.len(),
        deleted_ids,
    }))
}

pub async fn post_batch_delete_contacts(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictJson(body): StrictJson<BatchDeleteContactsRequest>,
) -> Result<Json<DeleteContactsResponse>, ApiError> {
    if body.contact_ids.is_empty() || body.contact_ids.len() > 500 {
        return Err(ApiError::BadRequest(
            "contact_ids must contain 1 to 500 items",
        ));
    }

    let mut validated_ids = Vec::with_capacity(body.contact_ids.len());
    for raw_id in &body.contact_ids {
        let trimmed = raw_id.trim();
        validate_canonical_uuid(trimmed).map_err(ApiError::BadRequest)?;
        if !validated_ids.iter().any(|existing| existing == trimmed) {
            validated_ids.push(trimmed.to_string());
        }
    }

    let deleted_ids = state.db.delete_contacts_by_ids(&validated_ids).await?;
    Ok(Json(DeleteContactsResponse {
        deleted_count: deleted_ids.len(),
        deleted_ids,
    }))
}

pub async fn get_contacts(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictQuery(query): StrictQuery<ContactsQuery>,
) -> Result<Json<Page<ContactDto>>, ApiError> {
    let device_id = match query.device_id.as_deref() {
        Some(raw) if !raw.is_empty() => {
            let uuid = validate_canonical_uuid(raw).map_err(ApiError::BadRequest)?;
            Some(uuid.hyphenated().to_string())
        }
        _ => None,
    };
    let q_lower = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let limit = query.limit.unwrap_or(200).clamp(1, 500);
    let offset = match query.cursor.as_deref() {
        Some(raw) if !raw.is_empty() => raw
            .parse::<i64>()
            .ok()
            .filter(|&n| n >= 0)
            .ok_or(ApiError::BadRequest("invalid cursor"))?,
        _ => 0,
    };

    let (rows, total) = state
        .db
        .query_contacts(device_id.as_deref(), q_lower.as_deref(), offset, limit)
        .await?;

    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let phone_numbers: Vec<String> =
            serde_json::from_str(&row.phone_numbers_json).unwrap_or_default();
        let emails: Vec<String> = serde_json::from_str(&row.emails_json).unwrap_or_default();
        items.push(ContactDto {
            id: row.id,
            device_id: row.device_id,
            device_name: row.device_name,
            contact_key: row.contact_key,
            display_name: row.display_name,
            phone_numbers,
            emails,
            updated_at: format_ms_rfc3339(row.updated_ms).map_err(|_| ApiError::Internal)?,
        });
    }

    let next_offset = offset + items.len() as i64;
    let next_cursor = if next_offset < total && !items.is_empty() {
        Some(next_offset.to_string())
    } else {
        None
    };

    Ok(Json(Page {
        items,
        next_cursor,
        total_count: Some(total),
    }))
}

pub async fn get_call_logs(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictQuery(query): StrictQuery<CallLogsQuery>,
) -> Result<Json<Page<CallLogDto>>, ApiError> {
    let device_id = match query.device_id.as_deref() {
        Some(raw) if !raw.is_empty() => {
            let uuid = validate_canonical_uuid(raw).map_err(ApiError::BadRequest)?;
            Some(uuid.hyphenated().to_string())
        }
        _ => None,
    };
    let call_type = match query.call_type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(ct) => {
            if !matches!(ct, "incoming" | "outgoing" | "missed" | "other") {
                return Err(ApiError::BadRequest("invalid call_type"));
            }
            Some(ct.to_string())
        }
        None => None,
    };
    let q_lower = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let limit = query.limit.unwrap_or(200).clamp(1, 500);
    let offset = match query.cursor.as_deref() {
        Some(raw) if !raw.is_empty() => raw
            .parse::<i64>()
            .ok()
            .filter(|&n| n >= 0)
            .ok_or(ApiError::BadRequest("invalid cursor"))?,
        _ => 0,
    };

    let (rows, total) = state
        .db
        .query_call_logs(
            device_id.as_deref(),
            call_type.as_deref(),
            q_lower.as_deref(),
            offset,
            limit,
        )
        .await?;

    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        items.push(CallLogDto {
            id: row.id,
            device_id: row.device_id,
            device_name: row.device_name,
            call_key: row.call_key,
            phone_number: row.phone_number,
            contact_name: row.contact_name,
            call_type: row.call_type,
            called_at: format_ms_rfc3339(row.called_ms).map_err(|_| ApiError::Internal)?,
            duration_sec: row.duration_sec,
        });
    }

    let next_offset = offset + items.len() as i64;
    let next_cursor = if next_offset < total && !items.is_empty() {
        Some(next_offset.to_string())
    } else {
        None
    };

    Ok(Json(Page {
        items,
        next_cursor,
        total_count: Some(total),
    }))
}

struct PermittedFileStream {
    inner: ReaderStream<tokio::fs::File>,
    _permit: OwnedSemaphorePermit,
    _temp_path: Option<tempfile::TempPath>,
}

impl Stream for PermittedFileStream {
    type Item = Result<axum::body::Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

async fn verify_image_file_ready(
    state: &AppState,
    image_id_str: &str,
) -> Result<(crate::db::ImageRow, std::path::PathBuf, String), ApiError> {
    let Some(row) = state.db.find_image_by_id(image_id_str).await? else {
        return Err(ApiError::NotFound);
    };
    if row.integrity != "verified" {
        return Err(ApiError::IntegrityHold);
    }

    let path = match canonical_path_from_storage_key(&state.config.objects_dir, &row.storage_key) {
        Ok(p) => p,
        Err(_) => {
            let _ = state.db.mark_image_integrity(&row.id, "corrupt").await;
            state.admission.integrity_hold.store(true, Ordering::Release);
            return Err(ApiError::IntegrityHold);
        }
    };

    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() => {
            if i64::try_from(meta.len()).ok() != Some(row.size_bytes) {
                let _ = state.db.mark_image_integrity(&row.id, "corrupt").await;
                state.admission.integrity_hold.store(true, Ordering::Release);
                return Err(ApiError::IntegrityHold);
            }
        }
        _ => {
            let _ = state.db.mark_image_integrity(&row.id, "missing").await;
            state.admission.integrity_hold.store(true, Ordering::Release);
            return Err(ApiError::IntegrityHold);
        }
    }

    let sha_hex = encode_sha256_lowercase_hex(&row.sha256);
    Ok((row, path, sha_hex))
}

pub async fn get_image_preview(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictPathUuid(image_id): StrictPathUuid,
) -> Result<Response, ApiError> {
    let image_id_str = image_id.hyphenated().to_string();
    let (row, canon_path, sha_hex) = verify_image_file_ready(&state, &image_id_str).await?;
    let preview_path = derive_preview_path(&state.config.previews_dir, &sha_hex);

    let cached_valid = fs::symlink_metadata(&preview_path)
        .ok()
        .filter(|m| !m.file_type().is_symlink() && m.is_file())
        .map(|m| m.len())
        .filter(|&len| len > 0 && len <= MAX_PREVIEW_BYTES as u64);

    let preview_len = if let Some(len) = cached_valid {
        len
    } else {
        let Some(decoder_permit) = state.admission.try_acquire_decoder() else {
            let mut resp = (
                StatusCode::ACCEPTED,
                Json(PendingPreviewDto { state: "pending" }),
            )
                .into_response();
            resp.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
            return Ok(resp);
        };

        let settings = state.db.get_settings().await?;
        let (_, avail_u64) = state.admission.cached_fs_space(&state.config.previews_dir)?;
        state.admission.ensure_preview_budget(
            MAX_PREVIEW_BYTES as i64,
            &settings,
            avail_u64,
            &state.config.previews_dir,
        )?;

        let orig_clone = canon_path.clone();
        let prev_clone = preview_path.clone();
        let mime_clone = row.mime_type.clone();
        let job_state = state.clone();
        let decode_handle = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            crate::storage::spawn_decoder(decoder_permit, move || {
                let len = generate_preview_jpeg(&orig_clone, &prev_clone, &mime_clone)?;
                job_state.admission.adjust_preview_bytes(i64::try_from(len).unwrap_or(0));
                job_state.admission.invalidate_fs_cache();
                Ok(len)
            }),
        )
        .await
        .map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(2),
        })?
        .map_err(|_| ApiError::Internal)?;
        let generated_len = match decode_handle {
            Ok(len) => len,
            Err(ApiError::InvalidImage(_) | ApiError::UnsupportedFormat(_)) => {
                let _ = state.db.mark_image_integrity(&row.id, "corrupt").await;
                state.admission.integrity_hold.store(true, Ordering::Release);
                return Err(ApiError::IntegrityHold);
            }
            Err(e) => return Err(e),
        };
        generated_len
    };

    let read_permit = state.admission.try_acquire_read()?;
    let file = tokio::fs::File::open(&preview_path)
        .await
        .map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(2),
        })?;
    let stream = PermittedFileStream {
        inner: ReaderStream::with_capacity(file, STREAM_CHUNK_SIZE),
        _permit: read_permit,
        _temp_path: None,
    };

    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("image/jpeg"),
    );
    if let Ok(cl) = HeaderValue::from_str(&preview_len.to_string()) {
        resp.headers_mut().insert(header::CONTENT_LENGTH, cl);
    }
    Ok(resp)
}

pub async fn get_image_original(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictPathUuid(image_id): StrictPathUuid,
) -> Result<Response, ApiError> {
    let image_id_str = image_id.hyphenated().to_string();
    let (row, canon_path, _) = verify_image_file_ready(&state, &image_id_str).await?;
    let read_permit = state.admission.try_acquire_read()?;

    let file = tokio::fs::File::open(&canon_path)
        .await
        .map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(2),
        })?;
    let ext = match row.mime_type.as_str() {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        _ => return Err(ApiError::IntegrityHold),
    };

    let stream = PermittedFileStream {
        inner: ReaderStream::with_capacity(file, STREAM_CHUNK_SIZE),
        _permit: read_permit,
        _temp_path: None,
    };
    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    if let Ok(ct) = HeaderValue::from_str(&row.mime_type) {
        resp.headers_mut().insert(header::CONTENT_TYPE, ct);
    }
    if let Ok(cl) = HeaderValue::from_str(&row.size_bytes.to_string()) {
        resp.headers_mut().insert(header::CONTENT_LENGTH, cl);
    }
    let disp = format!("attachment; filename=\"{}.{ext}\"", row.id);
    if let Ok(cd) = HeaderValue::from_str(&disp) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, cd);
    }
    Ok(resp)
}

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    crc = !crc;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn zip_entry_name(image_id: &str, filename: &str, mime_type: &str) -> String {
    let ext = match mime_type {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        _ => "bin",
    };
    let clean: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem = clean
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(clean.as_str())
        .trim_matches('_');
    let short_id: String = image_id.chars().filter(|c| *c != '-').take(8).collect();
    if stem.is_empty() {
        format!("{short_id}.{ext}")
    } else {
        format!("{stem}_{short_id}.{ext}")
    }
}

struct ZipCentralEntry {
    name: Vec<u8>,
    crc32: u32,
    size: u32,
    local_header_offset: u32,
}

fn build_zip_store_archive(
    staging_dir: &std::path::Path,
    entries: Vec<(String, std::path::PathBuf)>,
) -> std::io::Result<(std::fs::File, tempfile::TempPath, u64)> {
    let (mut zip_file, temp_path) = tempfile::NamedTempFile::new_in(staging_dir)?.into_parts();
    let mut central: Vec<ZipCentralEntry> = Vec::with_capacity(entries.len());
    let mut offset: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];

    for (name, path) in entries {
        let mut src = fs::File::open(&path)?;
        let meta = src.metadata()?;
        let size_u64 = meta.len();
        let size = u32::try_from(size_u64)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "file exceeds 4 GiB zip32 limit"))?;
        let local_offset = u32::try_from(offset)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "archive exceeds 4 GiB zip32 limit"))?;

        let name_bytes = name.into_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "filename too long"))?;

        // Reserve 30-byte local header + filename, then stream data & compute CRC32.
        let mut local_hdr = [0u8; 30];
        local_hdr[0..4].copy_from_slice(&0x0403_4B50u32.to_le_bytes());
        local_hdr[4..6].copy_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        local_hdr[6..8].copy_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        local_hdr[8..10].copy_from_slice(&0u16.to_le_bytes()); // method 0: Store
        local_hdr[18..22].copy_from_slice(&size.to_le_bytes());
        local_hdr[22..26].copy_from_slice(&size.to_le_bytes());
        local_hdr[26..28].copy_from_slice(&name_len.to_le_bytes());

        zip_file.write_all(&local_hdr)?;
        zip_file.write_all(&name_bytes)?;

        let mut crc = 0u32;
        let mut written: u64 = 0;
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            crc = crc32_update(crc, &buf[..n]);
            zip_file.write_all(&buf[..n])?;
            written += n as u64;
        }
        if written != size_u64 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "source file size changed while reading",
            ));
        }

        // Patch CRC32 in local file header at offset + 14.
        let end_pos = zip_file.stream_position()?;
        zip_file.seek(SeekFrom::Start(offset + 14))?;
        zip_file.write_all(&crc.to_le_bytes())?;
        zip_file.seek(SeekFrom::Start(end_pos))?;

        central.push(ZipCentralEntry {
            name: name_bytes,
            crc32: crc,
            size,
            local_header_offset: local_offset,
        });
        offset = end_pos;
    }

    let cd_offset = u32::try_from(offset)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "archive exceeds 4 GiB zip32 limit"))?;
    let mut cd_size: u32 = 0;
    for entry in &central {
        let name_len = entry.name.len() as u16;
        let mut cd_hdr = [0u8; 46];
        cd_hdr[0..4].copy_from_slice(&0x0201_4B50u32.to_le_bytes());
        cd_hdr[4..6].copy_from_slice(&20u16.to_le_bytes());
        cd_hdr[6..8].copy_from_slice(&20u16.to_le_bytes());
        cd_hdr[8..10].copy_from_slice(&0x0800u16.to_le_bytes());
        cd_hdr[10..12].copy_from_slice(&0u16.to_le_bytes()); // Store
        cd_hdr[16..20].copy_from_slice(&entry.crc32.to_le_bytes());
        cd_hdr[20..24].copy_from_slice(&entry.size.to_le_bytes());
        cd_hdr[24..28].copy_from_slice(&entry.size.to_le_bytes());
        cd_hdr[28..30].copy_from_slice(&name_len.to_le_bytes());
        cd_hdr[42..46].copy_from_slice(&entry.local_header_offset.to_le_bytes());
        zip_file.write_all(&cd_hdr)?;
        zip_file.write_all(&entry.name)?;
        cd_size = cd_size
            .checked_add(46 + u32::from(name_len))
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "central directory overflow"))?;
    }

    let count = u16::try_from(central.len())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "too many entries for zip32"))?;
    let mut eocd = [0u8; 22];
    eocd[0..4].copy_from_slice(&0x0605_4B50u32.to_le_bytes());
    eocd[8..10].copy_from_slice(&count.to_le_bytes());
    eocd[10..12].copy_from_slice(&count.to_le_bytes());
    eocd[12..16].copy_from_slice(&cd_size.to_le_bytes());
    eocd[16..20].copy_from_slice(&cd_offset.to_le_bytes());
    zip_file.write_all(&eocd)?;
    zip_file.flush()?;
    let total_len = zip_file.stream_position()?;
    zip_file.seek(SeekFrom::Start(0))?;
    Ok((zip_file, temp_path, total_len))
}

pub async fn get_gallery_zip(
    _owner: OwnerPrincipal,
    State(state): State<Arc<AppState>>,
    StrictQuery(query): StrictQuery<GalleryQuery>,
) -> Result<Response, ApiError> {
    let filter = parse_gallery_filter(&query)?;
    let mut cursor: Option<(i64, String)> = None;
    let mut entries: Vec<(String, std::path::PathBuf)> = Vec::new();

    loop {
        let (rows, next) = state.db.query_gallery(&filter, 100, cursor).await?;
        for row in rows {
            let (verified_row, canon_path, _) = verify_image_file_ready(&state, &row.image_id).await?;
            entries.push((
                zip_entry_name(&verified_row.id, &row.filename, &verified_row.mime_type),
                canon_path,
            ));
        }
        match next {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }

    let read_permit = state.admission.try_acquire_read()?;
    let staging_dir = state.config.staging_dir.clone();
    let (std_file, temp_path, total_len) =
        tokio::task::spawn_blocking(move || build_zip_store_archive(&staging_dir, entries))
            .await
            .map_err(|_| ApiError::Internal)?
            .map_err(|err| {
                tracing::error!(error = %err, "failed to build gallery zip archive");
                ApiError::Unavailable {
                    retry_after_secs: Some(2),
                }
            })?;

    let tokio_file = tokio::fs::File::from_std(std_file);
    let stream = PermittedFileStream {
        inner: ReaderStream::with_capacity(tokio_file, STREAM_CHUNK_SIZE),
        _permit: read_permit,
        _temp_path: Some(temp_path),
    };
    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    if let Ok(cl) = HeaderValue::from_str(&total_len.to_string()) {
        resp.headers_mut().insert(header::CONTENT_LENGTH, cl);
    }
    resp.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"private-photos-backup.zip\""),
    );
    Ok(resp)
}
