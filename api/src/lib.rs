pub mod auth;
pub mod config;
pub mod db;
pub mod error;
pub mod models;
pub mod peer;
pub mod recovery;
pub mod routes;
pub mod server;
pub mod storage;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use auth::{AppState, InviteStore, RateLimiter};
use config::AppConfig;
use db::Database;
use error::ApiError;
use peer::PeerIdentityResolver;
use storage::{dir_regular_file_bytes, reconcile_on_startup, AdmissionManager};

pub async fn build_app_state(
    mut config: AppConfig,
    peer_resolver: Arc<dyn PeerIdentityResolver>,
) -> Result<Arc<AppState>, ApiError> {
    config.validate().map_err(|_| ApiError::Unavailable {
        retry_after_secs: None,
    })?;
    if config.data_root.join(".restore-incomplete").symlink_metadata().is_ok() {
        return Err(ApiError::IntegrityHold);
    }
    let db = Database::open_and_migrate(&config).await?;
    if let Some(epoch) = db::stored_recovery_epoch(db.pool()).await? {
        config.recovery_epoch = epoch;
    }
    let preview_bytes = dir_regular_file_bytes(&config.previews_dir)?;
    let admission = AdmissionManager::new(preview_bytes);
    let _report = reconcile_on_startup(
        &db,
        &config.objects_dir,
        &config.staging_dir,
        &config.previews_dir,
        &admission,
    )
    .await?;

    Ok(Arc::new(AppState {
        config,
        db,
        peer_resolver,
        invites: InviteStore::new(),
        rate_limiter: RateLimiter::new(),
        admission,
        healthy: AtomicBool::new(true),
    }))
}
