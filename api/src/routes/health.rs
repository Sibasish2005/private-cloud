use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::State;
use axum::Json;

use crate::auth::{AppState, OwnerOrDevice};
use crate::error::ApiError;
use crate::models::{format_ms_rfc3339, now_utc_ms, HealthResponse};

pub async fn get_health(
    _principal: OwnerOrDevice,
    State(state): State<Arc<AppState>>,
) -> Result<Json<HealthResponse>, ApiError> {
    state.db.ping_health().await?;
    let ready = state.healthy.load(Ordering::Acquire)
        && !state.admission.integrity_hold.load(Ordering::Acquire);
    let time = format_ms_rfc3339(now_utc_ms()).map_err(|_| ApiError::Internal)?;
    Ok(Json(HealthResponse {
        state: if ready { "ready" } else { "degraded" },
        time,
    }))
}
