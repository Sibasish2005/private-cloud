use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use sha2::{Digest, Sha256};

use crate::auth::{decode_device_secret, AppState, InvitePrincipal, StrictJson};
use crate::error::ApiError;
use crate::models::{
    format_ms_rfc3339, now_utc_ms, validate_bounded_text, validate_canonical_uuid, EnrollRequest,
    EnrollResponse,
};

pub async fn post_enroll(
    invite: InvitePrincipal,
    State(state): State<Arc<AppState>>,
    StrictJson(req): StrictJson<EnrollRequest>,
) -> Result<(StatusCode, Json<EnrollResponse>), ApiError> {
    let device_uuid = validate_canonical_uuid(&req.id)
        .map_err(|_| ApiError::InvalidFields("id must be a canonical lowercase UUID"))?;
    let secret_bytes = decode_device_secret(&req.device_secret)?;
    validate_bounded_text(&req.display_name, 1, 80, "invalid display_name")
        .map_err(ApiError::InvalidFields)?;
    validate_bounded_text(&req.android_version, 1, 32, "invalid android_version")
        .map_err(ApiError::InvalidFields)?;
    validate_bounded_text(&req.app_version, 1, 32, "invalid app_version")
        .map_err(ApiError::InvalidFields)?;

    let token_digest: [u8; 32] = Sha256::digest(secret_bytes).into();
    let device_id_str = device_uuid.hyphenated().to_string();

    let _redemption_guard = state.invites.redemption_lock.lock().await;
    let now_ms = now_utc_ms();
    if !invite.grant_id.is_nil() {
        state.invites.verify_still_valid(invite.grant_id, now_ms)?;
    }

    let stored_peer_id = if invite.peer_id == "*" {
        format!("public-{device_id_str}")
    } else {
        invite.peer_id.clone()
    };

    state
        .db
        .insert_enrolled_device(
            &device_id_str,
            &stored_peer_id,
            &token_digest,
            &req.display_name,
            &req.android_version,
            &req.app_version,
            now_ms,
        )
        .await?;

    if !invite.grant_id.is_nil() {
        state.invites.consume(invite.grant_id)?;
    }

    let enrolled_at = format_ms_rfc3339(now_ms).map_err(|_| ApiError::Internal)?;
    Ok((
        StatusCode::CREATED,
        Json(EnrollResponse {
            id: device_id_str,
            enrolled_at,
        }),
    ))
}
