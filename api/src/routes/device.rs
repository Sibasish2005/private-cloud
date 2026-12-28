use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::Json;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::{bounded_body, AppState, DevicePrincipal, StrictJson, BODY_IDLE_TIMEOUT};
use crate::db::{ReceiptRow, ValidatedCallLog, ValidatedContact};
use crate::error::ApiError;
use crate::models::{
    encode_sha256_lowercase_hex, format_ms_rfc3339, now_utc_ms, parse_rfc3339_ms,
    parse_sha256_lowercase_hex, validate_bounded_text, validate_filename, validate_folder,
    DeviceContactsSyncRequest, DeviceContactsSyncResponse, DeviceReportRequest, DeviceStatusQuery,
    DeviceStatusResponse, ReceiptDto, SettingsDto, SourceMeta, MAX_FILE_BYTES_CAP,
};
use crate::routes::{StrictPathUuid, StrictQuery};
use crate::storage::{
    create_staging_file, map_io_storage_error,
    publish_or_verify_existing, spawn_decoder, validate_staged_image, DB_FS_SAFETY_MARGIN_BYTES,
};

const MAX_META_PART_BYTES: usize = 4096;
const MULTIPART_ENVELOPE_OVERHEAD_BYTES: usize = 32 * 1024;
const UPLOAD_WALL_TIMEOUT: Duration = Duration::from_secs(480);
const DECODE_TIMEOUT: Duration = Duration::from_secs(15);

pub struct HeadroomBreakdown {
    pub quota_headroom_bytes: i64,
    pub disk_headroom_bytes: i64,
    pub effective_headroom_bytes: i64,
}

pub fn compute_headroom(
    avail_fs_bytes: u64,
    settings: &SettingsDto,
    used_original_bytes: i64,
    outstanding_original_bytes: i64,
    unwritten_reserved_bytes: i64,
) -> HeadroomBreakdown {
    let quota_headroom_bytes =
        (settings.quota_bytes - used_original_bytes - outstanding_original_bytes).max(0);
    let avail_i64 = i64::try_from(avail_fs_bytes).unwrap_or(i64::MAX);
    let disk_headroom_bytes = (avail_i64
        - unwritten_reserved_bytes
        - settings.reserve_bytes
        - DB_FS_SAFETY_MARGIN_BYTES)
        .max(0);
    let effective_headroom_bytes = quota_headroom_bytes.min(disk_headroom_bytes);
    HeadroomBreakdown {
        quota_headroom_bytes,
        disk_headroom_bytes,
        effective_headroom_bytes,
    }
}

pub fn evaluate_acceptance(
    state: &AppState,
    settings: &SettingsDto,
    headroom: &HeadroomBreakdown,
    candidate_size: Option<i64>,
) -> (bool, &'static str) {
    if state.admission.integrity_hold.load(Ordering::Acquire) {
        (false, "integrity_hold")
    } else if !state.healthy.load(Ordering::Acquire) {
        (false, "recovering")
    } else if !settings.accepting {
        (false, "owner_paused")
    } else if candidate_size.is_some_and(|sz| sz > settings.max_file_bytes) {
        (false, "too_large")
    } else if headroom.disk_headroom_bytes <= 0
        || candidate_size.is_some_and(|sz| sz > headroom.disk_headroom_bytes)
    {
        (false, "disk_low")
    } else if headroom.quota_headroom_bytes <= 0
        || candidate_size.is_some_and(|sz| sz > headroom.quota_headroom_bytes)
    {
        (false, "quota")
    } else {
        (true, "ok")
    }
}

pub async fn get_status(
    device: DevicePrincipal,
    State(state): State<Arc<AppState>>,
    StrictQuery(query): StrictQuery<DeviceStatusQuery>,
) -> Result<Json<DeviceStatusResponse>, ApiError> {
    if let Some(size_bytes) = query.size_bytes {
        if !(1..=MAX_FILE_BYTES_CAP).contains(&size_bytes) {
            return Err(ApiError::BadRequest(
                "size_bytes must be between 1 and 67108864",
            ));
        }
    }

    let settings = state.db.get_settings().await?;
    let (completed_count, last_success_ms) =
        state.db.get_device_status_summary(&device.id_str).await?;
    let used_original_bytes = state.db.get_used_original_bytes().await?;
    let avail_bytes = fs2::available_space(&state.config.objects_dir).map_err(|_| {
        ApiError::Unavailable {
            retry_after_secs: Some(5),
        }
    })?;
    let (outstanding_orig, unwritten_res, _, _) = state.admission.snapshot();
    let headroom = compute_headroom(
        avail_bytes,
        &settings,
        used_original_bytes,
        outstanding_orig,
        unwritten_res,
    );

    let (accepting, reason) = evaluate_acceptance(&state, &settings, &headroom, query.size_bytes);
    let pending_command = state.db.get_device_pending_command(&device.id_str).await?;
    let last_success_at = match last_success_ms {
        Some(ms) => Some(format_ms_rfc3339(ms).map_err(|_| ApiError::Internal)?),
        None => None,
    };

    Ok(Json(DeviceStatusResponse {
        id: device.id_str,
        completed_count,
        last_success_at,
        accepting,
        reason,
        max_file_bytes: settings.max_file_bytes,
        recovery_epoch: state.config.recovery_epoch.hyphenated().to_string(),
        pending_command,
    }))
}

pub async fn put_report(
    device: DevicePrincipal,
    State(state): State<Arc<AppState>>,
    StrictJson(req): StrictJson<DeviceReportRequest>,
) -> Result<StatusCode, ApiError> {
    if req.pending < 0 || req.blocked < 0 {
        return Err(ApiError::InvalidFields(
            "pending and blocked counts must be non-negative",
        ));
    }
    validate_bounded_text(&req.android_version, 1, 32, "invalid android_version")
        .map_err(ApiError::InvalidFields)?;
    validate_bounded_text(&req.app_version, 1, 32, "invalid app_version")
        .map_err(ApiError::InvalidFields)?;
    if let Some(ref net) = req.network_type {
        validate_bounded_text(net, 1, 24, "invalid network_type")
            .map_err(ApiError::InvalidFields)?;
    }
    if let Some(ref detail) = req.last_error_detail {
        validate_bounded_text(detail, 1, 160, "invalid last_error_detail")
            .map_err(ApiError::InvalidFields)?;
    }
    if let Some(ref ack) = req.command_ack {
        validate_bounded_text(ack, 1, 32, "invalid command_ack")
            .map_err(ApiError::InvalidFields)?;
    }

    state
        .db
        .update_device_report(&device.id_str, &req, now_utc_ms())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_backup_receipt(
    device: DevicePrincipal,
    State(state): State<Arc<AppState>>,
    StrictPathUuid(source_key): StrictPathUuid,
) -> Result<Json<ReceiptDto>, ApiError> {
    let source_key_str = source_key.hyphenated().to_string();
    let Some(row) = state
        .db
        .find_receipt_by_source_key(&device.id_str, &source_key_str)
        .await?
    else {
        return Err(ApiError::NotFound);
    };
    Ok(Json(map_receipt_row(row)?))
}

struct StagingCleanupGuard(Option<PathBuf>);

impl Drop for StagingCleanupGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

pub async fn put_backup(
    device: DevicePrincipal,
    State(state): State<Arc<AppState>>,
    StrictPathUuid(source_key): StrictPathUuid,
    req: Request,
) -> Result<(StatusCode, Json<ReceiptDto>), ApiError> {
    let (parts, body) = req.into_parts();

    if let Some(enc) = parts
        .headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
    {
        if !enc.trim().eq_ignore_ascii_case("identity") {
            return Err(ApiError::UnsupportedMediaType);
        }
    }

    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .ok_or(ApiError::UnsupportedMediaType)?;
    let boundary = multer::parse_boundary(content_type)
        .map_err(|_| ApiError::UnsupportedMediaType)?;

    let _ingest_permit = state.admission.try_acquire_ingest()?;
    let settings = state.db.get_settings().await?;
    let envelope_cap = usize::try_from(settings.max_file_bytes)
        .unwrap_or(MAX_FILE_BYTES_CAP as usize)
        .saturating_add(MULTIPART_ENVELOPE_OVERHEAD_BYTES);

    if let Some(cl_str) = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
    {
        if let Ok(cl) = cl_str.trim().parse::<usize>() {
            if cl > envelope_cap {
                return Err(ApiError::PayloadTooLarge);
            }
        }
    }

    let source_key_str = source_key.hyphenated().to_string();

    let mut multipart = multer::Multipart::new(bounded_body(body, envelope_cap, BODY_IDLE_TIMEOUT), boundary);

    tokio::time::timeout(
        UPLOAD_WALL_TIMEOUT,
        process_backup_upload(
            &state,
            &device,
            &source_key_str,
            &settings,
            &mut multipart,
        ),
    )
    .await
    .map_err(|_| ApiError::Unavailable {
        retry_after_secs: Some(5),
    })?
}

async fn process_backup_upload(
    state: &Arc<AppState>,
    device: &DevicePrincipal,
    source_key_str: &str,
    settings: &SettingsDto,
    multipart: &mut multer::Multipart<'_>,
) -> Result<(StatusCode, Json<ReceiptDto>), ApiError> {
    let meta_field = multipart
        .next_field()
        .await
        .map_err(map_multer_err)?
        .ok_or(ApiError::BadRequest("missing meta multipart field"))?;
    if meta_field.name() != Some("meta") {
        return Err(ApiError::BadRequest("first multipart field must be meta"));
    }

    let mut meta_bytes = Vec::with_capacity(512);
    {
        let mut meta_stream = meta_field;
        while let Some(chunk) = meta_stream.chunk().await.map_err(map_multer_err)? {
            if meta_bytes.len().saturating_add(chunk.len()) > MAX_META_PART_BYTES {
                return Err(ApiError::PayloadTooLarge);
            }
            meta_bytes.extend_from_slice(&chunk);
        }
    }

    let meta: SourceMeta = match serde_json::from_slice(&meta_bytes) {
        Ok(m) => m,
        Err(err) if err.is_syntax() || err.is_eof() => {
            return Err(ApiError::BadRequest("malformed meta JSON"));
        }
        Err(_) => return Err(ApiError::InvalidFields("invalid or unknown meta fields")),
    };

    validate_filename(&meta.filename).map_err(ApiError::InvalidFields)?;
    if let Some(ref folder) = meta.folder {
        validate_folder(folder).map_err(ApiError::InvalidFields)?;
    }
    let captured_ms = match meta.captured_at.as_deref() {
        Some(ts) => Some(parse_rfc3339_ms(ts).map_err(ApiError::InvalidFields)?),
        None => None,
    };
    if meta.size_bytes <= 0 {
        return Err(ApiError::InvalidFields("size_bytes must be positive"));
    }
    if meta.size_bytes > MAX_FILE_BYTES_CAP || meta.size_bytes > settings.max_file_bytes {
        return Err(ApiError::PayloadTooLarge);
    }
    let expected_sha =
        parse_sha256_lowercase_hex(&meta.sha256).map_err(ApiError::InvalidFields)?;
    if !matches!(
        meta.mime_type.as_str(),
        "image/jpeg" | "image/png" | "image/webp"
    ) {
        return Err(ApiError::UnsupportedFormat(
            "only JPEG, PNG, and still WebP are supported",
        ));
    }

    let file_field = multipart
        .next_field()
        .await
        .map_err(map_multer_err)?
        .ok_or(ApiError::BadRequest("missing file multipart field"))?;
    if file_field.name() != Some("file") {
        return Err(ApiError::BadRequest("second multipart field must be file"));
    }

    // Check if this (device_id, source_key) already exists before writing to disk
    if let Some(existing) = state
        .db
        .find_receipt_by_source_key(&device.id_str, source_key_str)
        .await?
    {
        let meta_matches = existing.size_bytes == meta.size_bytes
            && existing.sha256.as_slice() == expected_sha
            && existing.filename == meta.filename
            && existing.folder == meta.folder
            && existing.captured_ms == captured_ms;
        if !meta_matches {
            return Err(ApiError::SourceConflict);
        }

        let (observed_bytes, actual_sha) =
            stream_and_hash_only(file_field, meta.size_bytes).await?;
        ensure_no_extra_part(multipart).await?;
        if observed_bytes != meta.size_bytes || actual_sha != expected_sha {
            return Err(ApiError::SourceConflict);
        }
        return Ok((StatusCode::OK, Json(map_receipt_row(existing)?)));
    }

    let used_original_bytes = state.db.get_used_original_bytes().await?;
    let avail_bytes = fs2::available_space(&state.config.objects_dir).map_err(|_| {
        ApiError::Unavailable {
            retry_after_secs: Some(5),
        }
    })?;
    let mut reservation = state.admission.reserve_for_upload(
        meta.size_bytes,
        settings,
        used_original_bytes,
        avail_bytes,
        &state.config.previews_dir,
    )?;

    let (staged_path, mut staged_file) = create_staging_file(&state.config.staging_dir)?;
    let staging_cleanup = StagingCleanupGuard(Some(staged_path.clone()));

    let mut hasher = Sha256::new();
    let mut observed_bytes: i64 = 0;
    {
        let mut file_stream = file_field;
        while let Some(chunk) = file_stream.chunk().await.map_err(map_multer_err)? {
            observed_bytes = observed_bytes.saturating_add(chunk.len() as i64);
            if observed_bytes > meta.size_bytes {
                return Err(ApiError::DigestMismatch);
            }
            staged_file
                .write_all(&chunk)
                .map_err(|e| map_io_storage_error(&e))?;
            hasher.update(&chunk);
            reservation.record_staged_bytes(chunk.len() as i64);
        }
    }
    staged_file
        .sync_all()
        .map_err(|e| map_io_storage_error(&e))?;
    drop(staged_file);

    ensure_no_extra_part(multipart).await?;

    let actual_sha: [u8; 32] = hasher.finalize().into();
    if observed_bytes != meta.size_bytes || actual_sha != expected_sha {
        return Err(ApiError::DigestMismatch);
    }

    let (validated, staging_cleanup, mut reservation) = {
        let decoder_permit = state.admission.acquire_decoder().await?;
        let path_clone = staged_path.clone();
        let mime_clone = meta.mime_type.clone();
        let size_expected = meta.size_bytes;
        tokio::time::timeout(
            DECODE_TIMEOUT,
            spawn_decoder(decoder_permit, move || {
                let result = validate_staged_image(&path_clone, &mime_clone, size_expected, &expected_sha);
                (result, staging_cleanup, reservation)
            }),
        )
        .await
        .map_err(|_| ApiError::InvalidImage("image validation timed out"))?
        .map_err(|_| ApiError::Internal)?
    };
    let validated = validated?;

    let objects_dir = state.config.objects_dir.clone();
    let sha_hex_clone = validated.sha256_hex.clone();
    let publish_state = state.clone();
    let runtime = tokio::runtime::Handle::current();
    let mutation = state.admission.original_mutations.clone().lock_owned().await;
    let (storage_key, _mutation) = tokio::task::spawn_blocking(move || {
        let _staging_cleanup = staging_cleanup;
        let result = publish_or_verify_existing(
            &staged_path,
            &objects_dir,
            &sha_hex_clone,
            validated.size_bytes,
            &expected_sha,
        );
        if matches!(result, Err(ApiError::IntegrityHold)) {
            publish_state.admission.integrity_hold.store(true, Ordering::Release);
            runtime.block_on(publish_state.db.mark_image_corrupt_by_digest(&expected_sha))?;
        }
        result.map(|(_, key, _)| (key, mutation))
    })
    .await
    .map_err(|_| ApiError::Internal)??;

    // Published originals survive holds, failed commits and cancelled requests.
    // A retry verifies and reuses the existing bytes before creating a receipt.
    state.admission.invalidate_fs_cache();
    if state.admission.integrity_hold.load(Ordering::Acquire) {
        return Err(ApiError::IntegrityHold);
    }

    let receipt_id = Uuid::new_v4().hyphenated().to_string();
    let new_image_id = Uuid::new_v4().hyphenated().to_string();
    let now_ms = now_utc_ms();

    let receipt_row = state
        .db
        .commit_backup_receipt(
            &receipt_id,
            &new_image_id,
            &device.id_str,
            source_key_str,
            &validated.sha256,
            &storage_key,
            validated.size_bytes,
            validated.mime_type,
            validated.width,
            validated.height,
            &meta.filename,
            meta.folder.as_deref(),
            captured_ms,
            now_ms,
        )
        .await?;

    reservation.mark_published_committed();
    Ok((StatusCode::CREATED, Json(map_receipt_row(receipt_row)?)))
}

async fn stream_and_hash_only(
    mut field: multer::Field<'_>,
    expected_size: i64,
) -> Result<(i64, [u8; 32]), ApiError> {
    let mut hasher = Sha256::new();
    let mut observed: i64 = 0;
    while let Some(chunk) = field.chunk().await.map_err(map_multer_err)? {
        observed = observed.saturating_add(chunk.len() as i64);
        if observed > expected_size {
            return Err(ApiError::SourceConflict);
        }
        hasher.update(&chunk);
    }
    Ok((observed, hasher.finalize().into()))
}

async fn ensure_no_extra_part(multipart: &mut multer::Multipart<'_>) -> Result<(), ApiError> {
    if multipart
        .next_field()
        .await
        .map_err(map_multer_err)?
        .is_some()
    {
        return Err(ApiError::BadRequest(
            "multipart request must contain exactly meta and file parts",
        ));
    }
    Ok(())
}

fn map_multer_err(err: multer::Error) -> ApiError {
    match err {
        multer::Error::StreamSizeExceeded { .. } | multer::Error::FieldSizeExceeded { .. } => {
            ApiError::PayloadTooLarge
        }
        multer::Error::StreamReadFailed(inner) => match inner.downcast_ref::<ApiError>() {
            Some(ApiError::RequestTimeout) => ApiError::RequestTimeout,
            Some(ApiError::PayloadTooLarge) => ApiError::PayloadTooLarge,
            _ => ApiError::BadRequest("stream read error"),
        },
        _ => ApiError::BadRequest("invalid multipart backup payload"),
    }
}

fn map_receipt_row(row: ReceiptRow) -> Result<ReceiptDto, ApiError> {
    let backed_up_at = format_ms_rfc3339(row.backed_up_ms).map_err(|_| ApiError::Internal)?;
    Ok(ReceiptDto {
        id: row.id,
        source_key: row.source_key,
        image_id: row.image_id,
        sha256: encode_sha256_lowercase_hex(&row.sha256),
        size_bytes: row.size_bytes,
        backed_up_at,
        integrity: row.integrity,
    })
}

pub async fn put_contacts_sync(
    device: DevicePrincipal,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Result<Json<DeviceContactsSyncResponse>, ApiError> {
    let (parts, req_body) = req.into_parts();
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if media_type != "application/json" {
        return Err(ApiError::UnsupportedMediaType);
    }

    const MAX_CONTACTS_JSON_BYTES: usize = 256 * 1024;
    let mut stream = Box::pin(bounded_body(
        req_body,
        MAX_CONTACTS_JSON_BYTES,
        BODY_IDLE_TIMEOUT,
    ));
    let bytes = tokio::time::timeout(BODY_IDLE_TIMEOUT, async {
        let mut buf = Vec::new();
        while let Some(chunk) = stream.next().await {
            buf.extend_from_slice(&chunk?);
        }
        Ok::<_, ApiError>(buf)
    })
    .await
    .map_err(|_| ApiError::RequestTimeout)??;

    let body: DeviceContactsSyncRequest = serde_json::from_slice(&bytes).map_err(|err| {
        if err.is_syntax() || err.is_eof() {
            ApiError::BadRequest("malformed JSON body")
        } else {
            ApiError::InvalidFields("invalid or unknown JSON fields")
        }
    })?;
    if body.contacts.len() > 500 || body.call_logs.len() > 500 {
        return Err(ApiError::BadRequest(
            "contacts and call_logs batches must each contain at most 500 items",
        ));
    }

    let mut contacts = Vec::with_capacity(body.contacts.len());
    for item in body.contacts {
        validate_bounded_text(&item.contact_key, 1, 128, "invalid contact_key")
            .map_err(ApiError::BadRequest)?;
        validate_bounded_text(&item.display_name, 1, 200, "invalid display_name")
            .map_err(ApiError::BadRequest)?;
        if item.phone_numbers.len() > 32 || item.emails.len() > 32 {
            return Err(ApiError::BadRequest("too many phone numbers or emails"));
        }
        for num in &item.phone_numbers {
            validate_bounded_text(num, 1, 64, "invalid phone_number")
                .map_err(ApiError::BadRequest)?;
        }
        for email in &item.emails {
            validate_bounded_text(email, 1, 200, "invalid email")
                .map_err(ApiError::BadRequest)?;
        }
        let phone_numbers_json =
            serde_json::to_string(&item.phone_numbers).map_err(|_| ApiError::Internal)?;
        let emails_json = serde_json::to_string(&item.emails).map_err(|_| ApiError::Internal)?;
        contacts.push(ValidatedContact {
            contact_key: item.contact_key,
            display_name: item.display_name,
            phone_numbers_json,
            emails_json,
        });
    }

    let mut call_logs = Vec::with_capacity(body.call_logs.len());
    for item in body.call_logs {
        validate_bounded_text(&item.call_key, 1, 128, "invalid call_key")
            .map_err(ApiError::BadRequest)?;
        validate_bounded_text(&item.phone_number, 1, 64, "invalid phone_number")
            .map_err(ApiError::BadRequest)?;
        if let Some(ref name) = item.contact_name {
            validate_bounded_text(name, 1, 200, "invalid contact_name")
                .map_err(ApiError::BadRequest)?;
        }
        if !matches!(
            item.call_type.as_str(),
            "incoming" | "outgoing" | "missed" | "other"
        ) {
            return Err(ApiError::BadRequest("invalid call_type"));
        }
        if item.duration_sec < 0 {
            return Err(ApiError::BadRequest("duration_sec must be non-negative"));
        }
        let called_ms = parse_rfc3339_ms(&item.called_at).map_err(ApiError::BadRequest)?;
        call_logs.push(ValidatedCallLog {
            call_key: item.call_key,
            phone_number: item.phone_number,
            contact_name: item.contact_name,
            call_type: item.call_type,
            called_ms,
            duration_sec: item.duration_sec,
        });
    }

    let dev_id_str = device.id.hyphenated().to_string();
    let (contacts_synced, call_logs_synced) = state
        .db
        .sync_device_contacts_and_calls(&dev_id_str, &contacts, &call_logs, now_utc_ms())
        .await?;

    Ok(Json(DeviceContactsSyncResponse {
        contacts_synced,
        call_logs_synced,
    }))
}
