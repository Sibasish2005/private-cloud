use std::fs::{self, File, OpenOptions};
use std::path::Path;
use std::time::Duration;

use fs2::FileExt;
use sqlx::pool::PoolConnection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection, SqlitePool};
use tracing::info;
use uuid::Uuid;

use crate::config::AppConfig;
use crate::error::ApiError;
use crate::models::{escape_sql_like, now_utc_ms, DeviceReportRequest, SettingsDto};

#[derive(Debug)]
pub struct Database {
    pool: SqlitePool,
    _process_lock: File,
}

#[derive(Debug, Clone)]
pub struct DeviceAuthRow {
    pub id: String,
    pub peer_id: String,
    pub token_digest: Option<Vec<u8>>,
    pub auth_status: String,
    pub last_seen_ms: i64,
}

#[derive(Debug, Clone)]
pub struct DeviceRow {
    pub id: String,
    pub display_name: String,
    pub android_version: String,
    pub app_version: String,
    pub enrolled_ms: i64,
    pub last_seen_ms: i64,
    pub last_success_ms: Option<i64>,
    pub auth_status: String,
    pub revoked_ms: Option<i64>,
    pub completed_count: i64,
    pub reported_state: Option<String>,
    pub reported_pending: Option<i64>,
    pub reported_blocked: Option<i64>,
    pub reported_error: Option<String>,
    pub reported_ms: Option<i64>,
    pub battery_pct: Option<i64>,
    pub is_charging: Option<bool>,
    pub battery_opt_ignored: Option<bool>,
    pub network_type: Option<String>,
    pub last_error_detail: Option<String>,
    pub pending_command: Option<String>,
    pub pending_command_at_ms: Option<i64>,
    pub last_command_ack: Option<String>,
    pub last_command_ack_at_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct OverviewDbStats {
    pub device_count: i64,
    pub recent_device_count: i64,
    pub verified_image_count: i64,
    pub original_bytes: i64,
    pub last_success_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ImageRow {
    pub id: String,
    pub sha256: Vec<u8>,
    pub storage_key: String,
    pub size_bytes: i64,
    pub mime_type: String,
    pub width: i64,
    pub height: i64,
    pub stored_ms: i64,
    pub integrity: String,
    pub verified_ms: i64,
}

#[derive(Debug, Clone)]
pub struct ReceiptRow {
    pub id: String,
    pub device_id: String,
    pub source_key: String,
    pub image_id: String,
    pub sha256: Vec<u8>,
    pub size_bytes: i64,
    pub filename: String,
    pub folder: Option<String>,
    pub captured_ms: Option<i64>,
    pub backed_up_ms: i64,
    pub integrity: String,
}

#[derive(Debug, Clone)]
pub struct GalleryRow {
    pub receipt_id: String,
    pub image_id: String,
    pub device_id: String,
    pub filename: String,
    pub folder: Option<String>,
    pub captured_ms: Option<i64>,
    pub backed_up_ms: i64,
    pub mime_type: String,
    pub width: i64,
    pub height: i64,
    pub size_bytes: i64,
}

#[derive(Debug, Default, Clone)]
pub struct GalleryFilter {
    pub device_id: Option<String>,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub folder: Option<String>,
    pub q_ascii_lower: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ValidatedContact {
    pub contact_key: String,
    pub display_name: String,
    pub phone_numbers_json: String,
    pub emails_json: String,
}

#[derive(Debug, Clone)]
pub struct ValidatedCallLog {
    pub call_key: String,
    pub phone_number: String,
    pub contact_name: Option<String>,
    pub call_type: String,
    pub called_ms: i64,
    pub duration_sec: i64,
}

#[derive(Debug, Clone)]
pub struct ContactRow {
    pub id: String,
    pub device_id: String,
    pub device_name: String,
    pub contact_key: String,
    pub display_name: String,
    pub phone_numbers_json: String,
    pub emails_json: String,
    pub updated_ms: i64,
}

#[derive(Debug, Clone)]
pub struct CallLogRow {
    pub id: String,
    pub device_id: String,
    pub device_name: String,
    pub call_key: String,
    pub phone_number: String,
    pub contact_name: Option<String>,
    pub call_type: String,
    pub called_ms: i64,
    pub duration_sec: i64,
}

pub struct ImmediateTx {
    conn: Option<PoolConnection<Sqlite>>,
}

impl ImmediateTx {
    pub async fn begin(pool: &SqlitePool) -> Result<Self, ApiError> {
        let mut conn = pool.acquire().await.map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(5),
        })?;
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *conn)
            .await
            .map_err(|_| ApiError::Unavailable {
                retry_after_secs: Some(2),
            })?;
        Ok(Self { conn: Some(conn) })
    }

    pub fn conn(&mut self) -> &mut SqliteConnection {
        self.conn.as_mut().expect("immediate tx active")
    }

    pub async fn commit(mut self) -> Result<(), ApiError> {
        let mut conn = self.conn.take().expect("immediate tx active");
        sqlx::query("COMMIT")
            .execute(&mut *conn)
            .await
            .map_err(|_| ApiError::Internal)?;
        Ok(())
    }

    pub async fn rollback(mut self) {
        if let Some(mut conn) = self.conn.take() {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
        }
    }
}

impl Drop for ImmediateTx {
    fn drop(&mut self) {
        if let Some(mut conn) = self.conn.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                });
            }
        }
    }
}

impl Database {
    pub async fn open_and_migrate(config: &AppConfig) -> Result<Self, ApiError> {
        let lock_file = acquire_process_lock(&config.data_root)?;
        let initialized = config.data_root.join(".catalog-initialized");
        let create = catalog_needs_initialization(config, &initialized)?;
        cleanup_abandoned_staging(&config.staging_dir)?;

        let pool = connect_sqlite(&config.db_path, create).await?;
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|_| ApiError::Unavailable {
                retry_after_secs: Some(5),
            })?;

        verify_integrity(&pool).await?;

        if !initialized.exists() {
            File::create_new(&initialized)
                .and_then(|file| file.sync_all())
                .map_err(|_| ApiError::Internal)?;
        }

        let sqlite_ver: String = sqlx::query_scalar("SELECT sqlite_version()")
            .fetch_one(&pool)
            .await
            .map_err(|_| ApiError::Unavailable {
                retry_after_secs: Some(5),
            })?;
        info!(event = "db_ready", sqlite_version = %sqlite_ver);

        Ok(Self {
            pool,
            _process_lock: lock_file,
        })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn close(self) {
        self.pool.close().await;
    }

    pub async fn ping_health(&self) -> Result<(), ApiError> {
        let _: i64 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&self.pool)
            .await
            .map_err(|_| ApiError::Unavailable {
                retry_after_secs: Some(5),
            })?;
        Ok(())
    }

    pub async fn has_active_peer(&self, peer_id: &str) -> Result<bool, ApiError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM devices WHERE peer_id = ?1 AND auth_status = 'active'",
        )
        .bind(peer_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|_| ApiError::Internal)?;
        Ok(count > 0)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn insert_enrolled_device(
        &self,
        id: &str,
        peer_id: &str,
        token_digest: &[u8],
        display_name: &str,
        android_version: &str,
        app_version: &str,
        now_ms: i64,
    ) -> Result<(), ApiError> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let res = insert_enrolled_device_inner(
            tx.conn(),
            id,
            peer_id,
            token_digest,
            display_name,
            android_version,
            app_version,
            now_ms,
        )
        .await;
        match res {
            Ok(()) => tx.commit().await,
            Err(e) => {
                tx.rollback().await;
                Err(e)
            }
        }
    }

    pub async fn find_device_for_auth(&self, id: &str) -> Result<Option<DeviceAuthRow>, ApiError> {
        let row = sqlx::query(
            "SELECT id, peer_id, token_digest, auth_status, last_seen_ms
             FROM devices
             WHERE id = ?1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| ApiError::Internal)?;

        Ok(row.map(|r| DeviceAuthRow {
            id: r.get("id"),
            peer_id: r.get("peer_id"),
            token_digest: r.get("token_digest"),
            auth_status: r.get("auth_status"),
            last_seen_ms: r.get("last_seen_ms"),
        }))
    }

    pub async fn touch_last_seen_coalesced(&self, id: &str, now_ms: i64) -> Result<(), ApiError> {
        let _ = sqlx::query(
            "UPDATE devices
             SET last_seen_ms = ?1
             WHERE id = ?2 AND auth_status = 'active' AND (?1 - last_seen_ms) >= 60000",
        )
        .bind(now_ms)
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(|_| ApiError::Internal)?;
        Ok(())
    }

    pub async fn get_device_status_summary(
        &self,
        device_id: &str,
    ) -> Result<(i64, Option<i64>), ApiError> {
        let row = sqlx::query(
            "SELECT
                (SELECT COUNT(*) FROM device_images WHERE device_id = ?1) AS completed_count,
                (SELECT last_success_ms FROM devices WHERE id = ?1) AS last_success_ms",
        )
        .bind(device_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(5),
        })?;
        Ok((row.get("completed_count"), row.get("last_success_ms")))
    }

    pub async fn get_device_pending_command(
        &self,
        device_id: &str,
    ) -> Result<Option<String>, ApiError> {
        let cmd: Option<String> = sqlx::query_scalar(
            "SELECT pending_command FROM devices WHERE id = ?1 AND auth_status = 'active'",
        )
        .bind(device_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| ApiError::Internal)?
        .flatten();
        Ok(cmd)
    }

    pub async fn update_device_report(
        &self,
        device_id: &str,
        req: &DeviceReportRequest,
        now_ms: i64,
    ) -> Result<(), ApiError> {
        let battery_pct = req.battery_pct.map(|v| i64::from(v.clamp(0, 100)));
        let is_charging = req.is_charging.map(|v| if v { 1i64 } else { 0i64 });
        let battery_opt_ignored = req.battery_opt_ignored.map(|v| if v { 1i64 } else { 0i64 });
        let res = sqlx::query(
            "UPDATE devices
             SET reported_state = ?1,
                 reported_pending = ?2,
                 reported_blocked = ?3,
                 reported_error = ?4,
                 reported_ms = ?5,
                 android_version = ?6,
                 app_version = ?7,
                 last_seen_ms = ?5,
                 battery_pct = COALESCE(?9, battery_pct),
                 is_charging = COALESCE(?10, is_charging),
                 battery_opt_ignored = COALESCE(?11, battery_opt_ignored),
                 network_type = COALESCE(?12, network_type),
                 last_error_detail = ?13,
                 pending_command = CASE WHEN ?14 IS NOT NULL THEN NULL ELSE pending_command END,
                 last_command_ack = COALESCE(?14, last_command_ack),
                 last_command_ack_at_ms = CASE WHEN ?14 IS NOT NULL THEN ?5 ELSE last_command_ack_at_ms END
             WHERE id = ?8 AND auth_status = 'active'",
        )
        .bind(req.state.as_str())
        .bind(i64::from(req.pending))
        .bind(i64::from(req.blocked))
        .bind(req.last_error.map(|e| e.as_str()))
        .bind(now_ms)
        .bind(&req.android_version)
        .bind(&req.app_version)
        .bind(device_id)
        .bind(battery_pct)
        .bind(is_charging)
        .bind(battery_opt_ignored)
        .bind(req.network_type.as_deref())
        .bind(req.last_error_detail.as_deref())
        .bind(req.command_ack.as_deref())
        .execute(&self.pool)
        .await
        .map_err(|_| ApiError::Internal)?;

        if res.rows_affected() == 0 {
            return Err(ApiError::Revoked);
        }
        Ok(())
    }

    pub async fn list_devices(
        &self,
        limit: i64,
        cursor: Option<(i64, String)>,
    ) -> Result<(Vec<DeviceRow>, Option<(i64, String)>), ApiError> {
        let fetch_limit = limit + 1;
        let rows = match cursor {
            Some((cursor_ms, cursor_id)) => {
                sqlx::query(
                    "SELECT d.id, d.display_name, d.android_version, d.app_version,
                            d.enrolled_ms, d.last_seen_ms, d.last_success_ms,
                            d.auth_status, d.revoked_ms,
                            (SELECT COUNT(*) FROM device_images di WHERE di.device_id = d.id) AS completed_count,
                            d.reported_state, d.reported_pending, d.reported_blocked,
                            d.reported_error, d.reported_ms,
                            d.battery_pct, d.is_charging, d.battery_opt_ignored,
                            d.network_type, d.last_error_detail,
                            d.pending_command, d.pending_command_at_ms,
                            d.last_command_ack, d.last_command_ack_at_ms
                     FROM devices d
                     WHERE d.auth_status != 'removed'
                       AND ((d.enrolled_ms < ?1) OR (d.enrolled_ms = ?1 AND d.id < ?2))
                     ORDER BY d.enrolled_ms DESC, d.id DESC
                     LIMIT ?3",
                )
                .bind(cursor_ms)
                .bind(cursor_id)
                .bind(fetch_limit)
                .fetch_all(&self.pool)
                .await
                .map_err(|_| ApiError::Internal)?
            }
            None => {
                sqlx::query(
                    "SELECT d.id, d.display_name, d.android_version, d.app_version,
                            d.enrolled_ms, d.last_seen_ms, d.last_success_ms,
                            d.auth_status, d.revoked_ms,
                            (SELECT COUNT(*) FROM device_images di WHERE di.device_id = d.id) AS completed_count,
                            d.reported_state, d.reported_pending, d.reported_blocked,
                            d.reported_error, d.reported_ms,
                            d.battery_pct, d.is_charging, d.battery_opt_ignored,
                            d.network_type, d.last_error_detail,
                            d.pending_command, d.pending_command_at_ms,
                            d.last_command_ack, d.last_command_ack_at_ms
                     FROM devices d
                     WHERE d.auth_status != 'removed'
                     ORDER BY d.enrolled_ms DESC, d.id DESC
                     LIMIT ?1",
                )
                .bind(fetch_limit)
                .fetch_all(&self.pool)
                .await
                .map_err(|_| ApiError::Internal)?
            }
        };

        let mut items: Vec<DeviceRow> = rows.into_iter().map(row_to_device).collect();
        let next_cursor = if items.len() as i64 > limit {
            items.pop();
            items
                .last()
                .map(|last| (last.enrolled_ms, last.id.clone()))
        } else {
            None
        };
        Ok((items, next_cursor))
    }

    pub async fn queue_device_command(
        &self,
        device_id: &str,
        command: &str,
        now_ms: i64,
    ) -> Result<Option<DeviceRow>, ApiError> {
        let updated = sqlx::query(
            "UPDATE devices
             SET pending_command = ?1, pending_command_at_ms = ?2
             WHERE id = ?3 AND auth_status = 'active'",
        )
        .bind(command)
        .bind(now_ms)
        .bind(device_id)
        .execute(&self.pool)
        .await
        .map_err(|_| ApiError::Internal)?;
        if updated.rows_affected() == 0 {
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT d.id, d.display_name, d.android_version, d.app_version,
                    d.enrolled_ms, d.last_seen_ms, d.last_success_ms,
                    d.auth_status, d.revoked_ms,
                    (SELECT COUNT(*) FROM device_images di WHERE di.device_id = d.id) AS completed_count,
                    d.reported_state, d.reported_pending, d.reported_blocked,
                    d.reported_error, d.reported_ms,
                    d.battery_pct, d.is_charging, d.battery_opt_ignored,
                    d.network_type, d.last_error_detail,
                    d.pending_command, d.pending_command_at_ms,
                    d.last_command_ack, d.last_command_ack_at_ms
             FROM devices d
             WHERE d.id = ?1 AND d.auth_status != 'removed'",
        )
        .bind(device_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| ApiError::Internal)?;
        Ok(row.map(row_to_device))
    }

    pub async fn revoke_device(
        &self,
        device_id: &str,
        now_ms: i64,
    ) -> Result<Option<DeviceRow>, ApiError> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let res = revoke_device_inner(tx.conn(), device_id, now_ms).await;
        match res {
            Ok(opt) => {
                tx.commit().await?;
                Ok(opt)
            }
            Err(e) => {
                tx.rollback().await;
                Err(e)
            }
        }
    }

    pub async fn reopen_device(&self, device_id: &str) -> Result<Option<DeviceRow>, ApiError> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let res = reopen_device_inner(tx.conn(), device_id).await;
        match res {
            Ok(opt) => {
                tx.commit().await?;
                Ok(opt)
            }
            Err(e) => {
                tx.rollback().await;
                Err(e)
            }
        }
    }

    pub async fn remove_device(
        &self,
        device_id: &str,
        now_ms: i64,
    ) -> Result<bool, ApiError> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let res = remove_device_inner(tx.conn(), device_id, now_ms).await;
        match res {
            Ok(removed) => {
                tx.commit().await?;
                Ok(removed)
            }
            Err(e) => {
                tx.rollback().await;
                Err(e)
            }
        }
    }

    pub async fn get_overview_stats(&self, recent_cutoff_ms: i64) -> Result<OverviewDbStats, ApiError> {
        let row = sqlx::query(
            "SELECT
                (SELECT COUNT(*) FROM devices WHERE auth_status != 'removed') AS device_count,
                (SELECT COUNT(*) FROM devices WHERE auth_status = 'active' AND last_seen_ms >= ?1) AS recent_device_count,
                (SELECT COUNT(*) FROM images WHERE integrity = 'verified') AS verified_image_count,
                (SELECT COALESCE(SUM(size_bytes), 0) FROM images) AS original_bytes,
                (SELECT MAX(last_success_ms) FROM devices) AS last_success_ms",
        )
        .bind(recent_cutoff_ms)
        .fetch_one(&self.pool)
        .await
        .map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(5),
        })?;

        Ok(OverviewDbStats {
            device_count: row.get("device_count"),
            recent_device_count: row.get("recent_device_count"),
            verified_image_count: row.get("verified_image_count"),
            original_bytes: row.get("original_bytes"),
            last_success_ms: row.get("last_success_ms"),
        })
    }

    pub async fn get_settings(&self) -> Result<SettingsDto, ApiError> {
        let row = sqlx::query(
            "SELECT quota_bytes, reserve_bytes, max_file_bytes, accepting, version
             FROM server_settings
             WHERE id = 1",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(5),
        })?;

        let accepting_int: i64 = row.get("accepting");
        Ok(SettingsDto {
            quota_bytes: row.get("quota_bytes"),
            reserve_bytes: row.get("reserve_bytes"),
            max_file_bytes: row.get("max_file_bytes"),
            accepting: accepting_int != 0,
            version: row.get("version"),
        })
    }

    pub async fn update_settings(&self, next: &SettingsDto) -> Result<SettingsDto, ApiError> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let accepting_int: i64 = if next.accepting { 1 } else { 0 };
        let res = sqlx::query(
            "UPDATE server_settings
             SET quota_bytes = ?1,
                 reserve_bytes = ?2,
                 max_file_bytes = ?3,
                 accepting = ?4,
                 version = version + 1
             WHERE id = 1 AND version = ?5",
        )
        .bind(next.quota_bytes)
        .bind(next.reserve_bytes)
        .bind(next.max_file_bytes)
        .bind(accepting_int)
        .bind(next.version)
        .execute(tx.conn())
        .await;

        let exec_res = match res {
            Ok(r) => r,
            Err(_) => {
                tx.rollback().await;
                return Err(ApiError::Unavailable {
                    retry_after_secs: Some(5),
                });
            }
        };

        if exec_res.rows_affected() == 0 {
            tx.rollback().await;
            return Err(ApiError::VersionConflict);
        }

        let updated = sqlx::query(
            "SELECT quota_bytes, reserve_bytes, max_file_bytes, accepting, version
             FROM server_settings
             WHERE id = 1",
        )
        .fetch_one(tx.conn())
        .await;
        match updated {
            Ok(row) => {
                tx.commit().await?;
                let accepting_val: i64 = row.get("accepting");
                Ok(SettingsDto {
                    quota_bytes: row.get("quota_bytes"),
                    reserve_bytes: row.get("reserve_bytes"),
                    max_file_bytes: row.get("max_file_bytes"),
                    accepting: accepting_val != 0,
                    version: row.get("version"),
                })
            }
            Err(_) => {
                tx.rollback().await;
                Err(ApiError::Unavailable {
                    retry_after_secs: Some(5),
                })
            }
        }
    }

    pub async fn get_used_original_bytes(&self) -> Result<i64, ApiError> {
        sqlx::query_scalar::<_, i64>("SELECT COALESCE(SUM(size_bytes), 0) FROM images")
            .fetch_one(&self.pool)
            .await
            .map_err(|_| ApiError::Unavailable {
                retry_after_secs: Some(5),
            })
    }

    pub async fn list_images_for_reconciliation(&self) -> Result<Vec<ImageRow>, ApiError> {
        let rows = sqlx::query(
            "SELECT id, sha256, storage_key, size_bytes, mime_type, width, height, stored_ms, integrity, verified_ms
             FROM images",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(5),
        })?;
        Ok(rows.into_iter().map(row_to_image).collect())
    }

    pub async fn has_image_by_sha256(&self, sha256: &[u8]) -> Result<bool, ApiError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM images WHERE sha256 = ?1")
            .bind(sha256)
            .fetch_one(&self.pool)
            .await
            .map_err(|_| ApiError::Internal)?;
        Ok(count > 0)
    }

    pub async fn mark_image_integrity(&self, image_id: &str, integrity: &str) -> Result<(), ApiError> {
        sqlx::query("UPDATE images SET integrity = ?1 WHERE id = ?2")
            .bind(integrity)
            .bind(image_id)
            .execute(&self.pool)
            .await
            .map_err(|_| ApiError::Internal)?;
        Ok(())
    }

    pub async fn mark_image_corrupt_by_digest(&self, digest: &[u8; 32]) -> Result<(), ApiError> {
        sqlx::query("UPDATE images SET integrity = 'corrupt' WHERE sha256 = ?1")
            .bind(digest.as_slice())
            .execute(&self.pool)
            .await
            .map_err(|_| ApiError::Internal)?;
        Ok(())
    }

    pub async fn apply_restore_policy(
        &self,
        epoch: Uuid,
        accepting: bool,
        revoke_all: bool,
    ) -> Result<u64, ApiError> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        sqlx::query("INSERT OR REPLACE INTO recovery_state (id, epoch) VALUES (1, ?1)")
            .bind(epoch.to_string())
            .execute(tx.conn())
            .await
            .map_err(|_| ApiError::Internal)?;
        sqlx::query("UPDATE server_settings SET accepting = ?1, version = version + 1 WHERE id = 1")
            .bind(accepting)
            .execute(tx.conn())
            .await
            .map_err(|_| ApiError::Internal)?;
        let revoked = if revoke_all {
            sqlx::query("UPDATE devices SET auth_status = 'revoked', revoked_ms = ?1, token_digest = NULL WHERE auth_status = 'active'")
                .bind(now_utc_ms())
                .execute(tx.conn())
                .await
                .map_err(|_| ApiError::Internal)?
                .rows_affected()
        } else {
            0
        };
        tx.commit().await?;
        Ok(revoked)
    }

    pub async fn touch_image_verified(&self, image_id: &str, verified_ms: i64) -> Result<(), ApiError> {
        sqlx::query(
            "UPDATE images SET integrity = 'verified', verified_ms = ?1 WHERE id = ?2 AND integrity = 'verified'",
        )
        .bind(verified_ms)
        .bind(image_id)
        .execute(&self.pool)
        .await
        .map_err(|_| ApiError::Internal)?;
        Ok(())
    }

    pub async fn force_set_accepting(&self, accepting: bool) -> Result<(), ApiError> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let val: i64 = if accepting { 1 } else { 0 };
        let res = sqlx::query(
            "UPDATE server_settings SET accepting = ?1, version = version + 1 WHERE id = 1",
        )
        .bind(val)
        .execute(tx.conn())
        .await;
        match res {
            Ok(_) => tx.commit().await,
            Err(_) => {
                tx.rollback().await;
                Err(ApiError::Internal)
            }
        }
    }

    pub async fn revoke_all_active_devices(&self, now_ms: i64) -> Result<u64, ApiError> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let res = sqlx::query(
            "UPDATE devices
             SET auth_status = 'revoked', revoked_ms = ?1, token_digest = NULL
             WHERE auth_status = 'active'",
        )
        .bind(now_ms)
        .execute(tx.conn())
        .await;
        match res {
            Ok(done) => {
                tx.commit().await?;
                Ok(done.rows_affected())
            }
            Err(_) => {
                tx.rollback().await;
                Err(ApiError::Internal)
            }
        }
    }

    pub async fn vacuum_into_snapshot(&self, dest_path: &Path) -> Result<(), ApiError> {
        let dest_str = dest_path
            .to_str()
            .ok_or(ApiError::InvalidFields("snapshot path must be valid UTF-8"))?;
        sqlx::query("VACUUM INTO ?1")
            .bind(dest_str)
            .execute(&self.pool)
            .await
            .map_err(|_| ApiError::Internal)?;
        Ok(())
    }

    pub async fn sqlite_version(&self) -> Result<String, ApiError> {
        sqlx::query_scalar::<_, String>("SELECT sqlite_version()")
            .fetch_one(&self.pool)
            .await
            .map_err(|_| ApiError::Internal)
    }

    pub async fn list_applied_migrations(&self) -> Result<Vec<i64>, ApiError> {
        sqlx::query_scalar::<_, i64>("SELECT version FROM _sqlx_migrations ORDER BY version ASC")
            .fetch_all(&self.pool)
            .await
            .map_err(|_| ApiError::Internal)
    }

    pub async fn find_image_by_id(&self, image_id: &str) -> Result<Option<ImageRow>, ApiError> {
        let row = sqlx::query(
            "SELECT id, sha256, storage_key, size_bytes, mime_type, width, height, stored_ms, integrity, verified_ms
             FROM images
             WHERE id = ?1",
        )
        .bind(image_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| ApiError::Internal)?;
        Ok(row.map(row_to_image))
    }

    pub async fn find_receipt_by_source_key(
        &self,
        device_id: &str,
        source_key: &str,
    ) -> Result<Option<ReceiptRow>, ApiError> {
        let row = sqlx::query(
            "SELECT di.id, di.device_id, di.source_key, di.image_id, i.sha256, i.size_bytes,
                    di.filename, di.folder, di.captured_ms, di.backed_up_ms, i.integrity
             FROM device_images di
             JOIN images i ON i.id = di.image_id
             WHERE di.device_id = ?1 AND di.source_key = ?2",
        )
        .bind(device_id)
        .bind(source_key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| ApiError::Internal)?;

        Ok(row.map(|r| ReceiptRow {
            id: r.get("id"),
            device_id: r.get("device_id"),
            source_key: r.get("source_key"),
            image_id: r.get("image_id"),
            sha256: r.get("sha256"),
            size_bytes: r.get("size_bytes"),
            filename: r.get("filename"),
            folder: r.get("folder"),
            captured_ms: r.get("captured_ms"),
            backed_up_ms: r.get("backed_up_ms"),
            integrity: r.get("integrity"),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn commit_backup_receipt(
        &self,
        receipt_id: &str,
        new_image_id: &str,
        device_id: &str,
        source_key: &str,
        sha256: &[u8],
        storage_key: &str,
        size_bytes: i64,
        mime_type: &str,
        width: u32,
        height: u32,
        filename: &str,
        folder: Option<&str>,
        captured_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<ReceiptRow, ApiError> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let res = commit_backup_receipt_inner(
            tx.conn(),
            receipt_id,
            new_image_id,
            device_id,
            source_key,
            sha256,
            storage_key,
            size_bytes,
            mime_type,
            width,
            height,
            filename,
            folder,
            captured_ms,
            now_ms,
        )
        .await;
        match res {
            Ok(row) => {
                tx.commit().await?;
                Ok(row)
            }
            Err(e) => {
                tx.rollback().await;
                Err(e)
            }
        }
    }

    fn push_gallery_filters(qb: &mut QueryBuilder<Sqlite>, filter: &GalleryFilter) {
        if let Some(ref dev_id) = filter.device_id {
            qb.push(" AND di.device_id = ");
            qb.push_bind(dev_id.clone());
        }
        if let Some(from_ms) = filter.from_ms {
            qb.push(" AND COALESCE(di.captured_ms, di.backed_up_ms) >= ");
            qb.push_bind(from_ms);
        }
        if let Some(to_ms) = filter.to_ms {
            qb.push(" AND COALESCE(di.captured_ms, di.backed_up_ms) < ");
            qb.push_bind(to_ms);
        }
        if let Some(ref folder) = filter.folder {
            qb.push(" AND di.folder = ");
            qb.push_bind(folder.clone());
        }
        if let Some(ref q_lower) = filter.q_ascii_lower {
            let pattern = format!("%{}%", escape_sql_like(q_lower));
            qb.push(" AND LOWER(di.filename) LIKE ");
            qb.push_bind(pattern);
            qb.push(" ESCAPE '\\'");
        }
    }

    pub async fn count_gallery(&self, filter: &GalleryFilter) -> Result<i64, ApiError> {
        let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(
            "SELECT COUNT(*)
             FROM device_images di
             JOIN images i ON i.id = di.image_id
             WHERE i.integrity = 'verified'",
        );
        Self::push_gallery_filters(&mut qb, filter);
        qb.build_query_scalar::<i64>()
            .fetch_one(&self.pool)
            .await
            .map_err(|_| ApiError::Internal)
    }

    pub async fn delete_images_by_ids(
        &self,
        image_ids: &[String],
    ) -> Result<Vec<(String, String)>, ApiError> {
        if image_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let mut deleted = Vec::with_capacity(image_ids.len());
        for image_id in image_ids {
            let image: Option<(String, Vec<u8>)> = sqlx::query_as(
                "SELECT storage_key, sha256 FROM images WHERE id = ?",
            )
            .bind(image_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| ApiError::Internal)?;

            let Some((storage_key, digest)) = image else {
                continue;
            };
            // Refuse the whole operation if a stale key points at a different photo.
            let sha_hex = crate::models::encode_sha256_lowercase_hex(&digest);
            if digest.len() != 32 || storage_key != crate::storage::derive_storage_key(&sha_hex) {
                tx.rollback().await;
                return Err(ApiError::IntegrityHold);
            }

            sqlx::query("DELETE FROM device_images WHERE image_id = ?")
                .bind(image_id)
                .execute(tx.conn())
                .await
                .map_err(|_| ApiError::Internal)?;

            let res = sqlx::query("DELETE FROM images WHERE id = ?")
                .bind(image_id)
                .execute(tx.conn())
                .await
                .map_err(|_| ApiError::Internal)?;

            if res.rows_affected() > 0 {
                deleted.push((image_id.clone(), sha_hex));
            }
        }
        tx.commit().await?;
        Ok(deleted)
    }

    pub async fn delete_contacts_by_ids(
        &self,
        contact_ids: &[String],
    ) -> Result<Vec<String>, ApiError> {
        if contact_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let mut deleted = Vec::with_capacity(contact_ids.len());
        for contact_id in contact_ids {
            let res = sqlx::query("DELETE FROM device_contacts WHERE id = ?")
                .bind(contact_id)
                .execute(tx.conn())
                .await
                .map_err(|_| ApiError::Internal)?;
            if res.rows_affected() > 0 {
                deleted.push(contact_id.clone());
            }
        }
        tx.commit().await?;
        Ok(deleted)
    }

    pub async fn sync_device_contacts_and_calls(
        &self,
        device_id: &str,
        contacts: &[ValidatedContact],
        call_logs: &[ValidatedCallLog],
        now_ms: i64,
    ) -> Result<(usize, usize), ApiError> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let auth_status: Option<String> =
            sqlx::query_scalar("SELECT auth_status FROM devices WHERE id = ?1")
                .bind(device_id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| ApiError::Internal)?;
        if auth_status.as_deref() != Some("active") {
            tx.rollback().await;
            return Err(ApiError::Revoked);
        }

        for contact in contacts {
            let row_id = Uuid::new_v4().hyphenated().to_string();
            sqlx::query(
                "INSERT INTO device_contacts
                    (id, device_id, contact_key, display_name, phone_numbers_json, emails_json, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(device_id, contact_key) DO UPDATE SET
                    display_name = excluded.display_name,
                    phone_numbers_json = excluded.phone_numbers_json,
                    emails_json = excluded.emails_json,
                    updated_ms = excluded.updated_ms",
            )
            .bind(&row_id)
            .bind(device_id)
            .bind(&contact.contact_key)
            .bind(&contact.display_name)
            .bind(&contact.phone_numbers_json)
            .bind(&contact.emails_json)
            .bind(now_ms)
            .execute(tx.conn())
            .await
            .map_err(|_| ApiError::Internal)?;
        }

        for call in call_logs {
            let row_id = Uuid::new_v4().hyphenated().to_string();
            sqlx::query(
                "INSERT INTO device_call_logs
                    (id, device_id, call_key, phone_number, contact_name, call_type, called_ms, duration_sec)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(device_id, call_key) DO UPDATE SET
                    phone_number = excluded.phone_number,
                    contact_name = excluded.contact_name,
                    call_type = excluded.call_type,
                    called_ms = excluded.called_ms,
                    duration_sec = excluded.duration_sec",
            )
            .bind(&row_id)
            .bind(device_id)
            .bind(&call.call_key)
            .bind(&call.phone_number)
            .bind(&call.contact_name)
            .bind(&call.call_type)
            .bind(call.called_ms)
            .bind(call.duration_sec)
            .execute(tx.conn())
            .await
            .map_err(|_| ApiError::Internal)?;
        }

        tx.commit().await?;
        Ok((contacts.len(), call_logs.len()))
    }

    pub async fn query_contacts(
        &self,
        device_id: Option<&str>,
        q_lower: Option<&str>,
        offset: i64,
        limit: i64,
    ) -> Result<(Vec<ContactRow>, i64), ApiError> {
        let mut count_qb: QueryBuilder<Sqlite> = QueryBuilder::new(
            "SELECT COUNT(*)
             FROM device_contacts dc
             JOIN devices d ON d.id = dc.device_id
             WHERE d.auth_status != 'removed'",
        );
        Self::push_contact_filters(&mut count_qb, device_id, q_lower);
        let total: i64 = count_qb
            .build_query_scalar()
            .fetch_one(&self.pool)
            .await
            .map_err(|_| ApiError::Internal)?;

        let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(
            "SELECT dc.id, dc.device_id, d.display_name AS device_name, dc.contact_key,
                    dc.display_name, dc.phone_numbers_json, dc.emails_json, dc.updated_ms
             FROM device_contacts dc
             JOIN devices d ON d.id = dc.device_id
             WHERE d.auth_status != 'removed'",
        );
        Self::push_contact_filters(&mut qb, device_id, q_lower);
        qb.push(" ORDER BY dc.display_name COLLATE NOCASE ASC, dc.id ASC LIMIT ");
        qb.push_bind(limit);
        qb.push(" OFFSET ");
        qb.push_bind(offset);

        let rows = qb
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(|_| ApiError::Internal)?;
        let items = rows
            .into_iter()
            .map(|r| ContactRow {
                id: r.get("id"),
                device_id: r.get("device_id"),
                device_name: r.get("device_name"),
                contact_key: r.get("contact_key"),
                display_name: r.get("display_name"),
                phone_numbers_json: r.get("phone_numbers_json"),
                emails_json: r.get("emails_json"),
                updated_ms: r.get("updated_ms"),
            })
            .collect();
        Ok((items, total))
    }

    fn push_contact_filters(
        qb: &mut QueryBuilder<Sqlite>,
        device_id: Option<&str>,
        q_lower: Option<&str>,
    ) {
        if let Some(dev_id) = device_id {
            qb.push(" AND dc.device_id = ");
            qb.push_bind(dev_id.to_string());
        }
        if let Some(q) = q_lower {
            let pattern = format!("%{}%", escape_sql_like(q));
            qb.push(" AND (LOWER(dc.display_name) LIKE ");
            qb.push_bind(pattern.clone());
            qb.push(" ESCAPE '\\' OR LOWER(dc.phone_numbers_json) LIKE ");
            qb.push_bind(pattern.clone());
            qb.push(" ESCAPE '\\' OR LOWER(dc.emails_json) LIKE ");
            qb.push_bind(pattern);
            qb.push(" ESCAPE '\\')");
        }
    }

    pub async fn query_call_logs(
        &self,
        device_id: Option<&str>,
        call_type: Option<&str>,
        q_lower: Option<&str>,
        offset: i64,
        limit: i64,
    ) -> Result<(Vec<CallLogRow>, i64), ApiError> {
        let mut count_qb: QueryBuilder<Sqlite> = QueryBuilder::new(
            "SELECT COUNT(*)
             FROM device_call_logs cl
             JOIN devices d ON d.id = cl.device_id
             WHERE d.auth_status != 'removed'",
        );
        Self::push_call_log_filters(&mut count_qb, device_id, call_type, q_lower);
        let total: i64 = count_qb
            .build_query_scalar()
            .fetch_one(&self.pool)
            .await
            .map_err(|_| ApiError::Internal)?;

        let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(
            "SELECT cl.id, cl.device_id, d.display_name AS device_name, cl.call_key,
                    cl.phone_number, cl.contact_name, cl.call_type, cl.called_ms, cl.duration_sec
             FROM device_call_logs cl
             JOIN devices d ON d.id = cl.device_id
             WHERE d.auth_status != 'removed'",
        );
        Self::push_call_log_filters(&mut qb, device_id, call_type, q_lower);
        qb.push(" ORDER BY cl.called_ms DESC, cl.id DESC LIMIT ");
        qb.push_bind(limit);
        qb.push(" OFFSET ");
        qb.push_bind(offset);

        let rows = qb
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(|_| ApiError::Internal)?;
        let items = rows
            .into_iter()
            .map(|r| CallLogRow {
                id: r.get("id"),
                device_id: r.get("device_id"),
                device_name: r.get("device_name"),
                call_key: r.get("call_key"),
                phone_number: r.get("phone_number"),
                contact_name: r.get("contact_name"),
                call_type: r.get("call_type"),
                called_ms: r.get("called_ms"),
                duration_sec: r.get("duration_sec"),
            })
            .collect();
        Ok((items, total))
    }

    fn push_call_log_filters(
        qb: &mut QueryBuilder<Sqlite>,
        device_id: Option<&str>,
        call_type: Option<&str>,
        q_lower: Option<&str>,
    ) {
        if let Some(dev_id) = device_id {
            qb.push(" AND cl.device_id = ");
            qb.push_bind(dev_id.to_string());
        }
        if let Some(ct) = call_type {
            qb.push(" AND cl.call_type = ");
            qb.push_bind(ct.to_string());
        }
        if let Some(q) = q_lower {
            let pattern = format!("%{}%", escape_sql_like(q));
            qb.push(" AND (LOWER(COALESCE(cl.contact_name, '')) LIKE ");
            qb.push_bind(pattern.clone());
            qb.push(" ESCAPE '\\' OR LOWER(cl.phone_number) LIKE ");
            qb.push_bind(pattern);
            qb.push(" ESCAPE '\\')");
        }
    }

    pub async fn query_gallery(
        &self,
        filter: &GalleryFilter,
        limit: i64,
        cursor: Option<(i64, String)>,
    ) -> Result<(Vec<GalleryRow>, Option<(i64, String)>), ApiError> {
        let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(
            "SELECT di.id AS receipt_id, di.image_id, di.device_id, di.filename, di.folder,
                    di.captured_ms, di.backed_up_ms, i.mime_type, i.width, i.height, i.size_bytes
             FROM device_images di
             JOIN images i ON i.id = di.image_id
             WHERE i.integrity = 'verified'",
        );

        Self::push_gallery_filters(&mut qb, filter);
        if let Some((cursor_ms, cursor_id)) = cursor {
            qb.push(" AND ((di.backed_up_ms < ");
            qb.push_bind(cursor_ms);
            qb.push(") OR (di.backed_up_ms = ");
            qb.push_bind(cursor_ms);
            qb.push(" AND di.id < ");
            qb.push_bind(cursor_id);
            qb.push("))");
        }

        qb.push(" ORDER BY di.backed_up_ms DESC, di.id DESC LIMIT ");
        qb.push_bind(limit + 1);

        let rows = qb
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(|_| ApiError::Internal)?;

        let mut items: Vec<GalleryRow> = rows
            .into_iter()
            .map(|r| GalleryRow {
                receipt_id: r.get("receipt_id"),
                image_id: r.get("image_id"),
                device_id: r.get("device_id"),
                filename: r.get("filename"),
                folder: r.get("folder"),
                captured_ms: r.get("captured_ms"),
                backed_up_ms: r.get("backed_up_ms"),
                mime_type: r.get("mime_type"),
                width: r.get("width"),
                height: r.get("height"),
                size_bytes: r.get("size_bytes"),
            })
            .collect();

        let next_cursor = if items.len() as i64 > limit {
            items.pop();
            items
                .last()
                .map(|last| (last.backed_up_ms, last.receipt_id.clone()))
        } else {
            None
        };

        Ok((items, next_cursor))
    }
}

pub async fn connect_pool(db_path: &Path) -> Result<SqlitePool, ApiError> {
    connect_sqlite(db_path, true).await
}

pub async fn connect_existing_pool(db_path: &Path) -> Result<SqlitePool, ApiError> {
    connect_sqlite(db_path, false).await
}

async fn connect_sqlite(db_path: &Path, create: bool) -> Result<SqlitePool, ApiError> {
    let opts = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(create)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Full)
        .foreign_keys(true)
        .busy_timeout(Duration::from_millis(2000));

    SqlitePoolOptions::new()
        .max_connections(4)
        .acquire_timeout(Duration::from_secs(3))
        .connect_with(opts)
        .await
        .map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(5),
        })
}

pub async fn stored_recovery_epoch(pool: &SqlitePool) -> Result<Option<Uuid>, ApiError> {
    let has_table: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'recovery_state')",
    )
    .fetch_one(pool)
    .await
    .map_err(|_| ApiError::Internal)?;
    if !has_table {
        return Ok(None);
    }
    let epoch: Option<String> = sqlx::query_scalar("SELECT epoch FROM recovery_state WHERE id = 1")
        .fetch_optional(pool)
        .await
        .map_err(|_| ApiError::Internal)?;
    epoch.map(|value| Uuid::parse_str(&value).map_err(|_| ApiError::IntegrityHold)).transpose()
}

fn catalog_needs_initialization(config: &AppConfig, initialized: &Path) -> Result<bool, ApiError> {
    match fs::symlink_metadata(&config.db_path) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => return Ok(false),
        Ok(meta) if meta.is_file() => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(ApiError::IntegrityHold),
    }

    let mut wal = config.db_path.as_os_str().to_os_string();
    wal.push("-wal");
    let existing_objects = fs::read_dir(&config.objects_dir)
        .map_err(|_| ApiError::IntegrityHold)?
        .next()
        .is_some();
    if existing_objects || initialized.symlink_metadata().is_ok() || Path::new(&wal).symlink_metadata().is_ok() {
        return Err(ApiError::IntegrityHold);
    }
    Ok(true)
}

pub async fn verify_integrity(pool: &SqlitePool) -> Result<(), ApiError> {
    let fk_violations = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(pool)
        .await
        .map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(5),
        })?;
    if !fk_violations.is_empty() {
        return Err(ApiError::Unavailable {
            retry_after_secs: None,
        });
    }

    let quick_check: String = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_one(pool)
        .await
        .map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(5),
        })?;
    if quick_check != "ok" {
        return Err(ApiError::Unavailable {
            retry_after_secs: None,
        });
    }
    Ok(())
}

fn acquire_process_lock(data_root: &Path) -> Result<File, ApiError> {
    let lock_path = data_root.join(".lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|_| ApiError::Unavailable {
            retry_after_secs: None,
        })?;
    file.try_lock_exclusive().map_err(|_| ApiError::Unavailable {
        retry_after_secs: None,
    })?;
    Ok(file)
}

fn cleanup_abandoned_staging(staging_dir: &Path) -> Result<(), ApiError> {
    let entries = fs::read_dir(staging_dir).map_err(|_| ApiError::Unavailable {
        retry_after_secs: None,
    })?;
    for entry in entries {
        let entry = entry.map_err(|_| ApiError::Unavailable {
            retry_after_secs: None,
        })?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|_| ApiError::Unavailable {
            retry_after_secs: None,
        })?;
        if meta.file_type().is_symlink() {
            return Err(ApiError::Unavailable {
                retry_after_secs: None,
            });
        }
        if meta.is_file() {
            fs::remove_file(&path).map_err(|_| ApiError::Unavailable {
                retry_after_secs: None,
            })?;
        }
    }
    Ok(())
}

fn row_to_image(r: sqlx::sqlite::SqliteRow) -> ImageRow {
    ImageRow {
        id: r.get("id"),
        sha256: r.get("sha256"),
        storage_key: r.get("storage_key"),
        size_bytes: r.get("size_bytes"),
        mime_type: r.get("mime_type"),
        width: r.get("width"),
        height: r.get("height"),
        stored_ms: r.get("stored_ms"),
        integrity: r.get("integrity"),
        verified_ms: r.get("verified_ms"),
    }
}

fn row_to_device(r: sqlx::sqlite::SqliteRow) -> DeviceRow {
    DeviceRow {
        id: r.get("id"),
        display_name: r.get("display_name"),
        android_version: r.get("android_version"),
        app_version: r.get("app_version"),
        enrolled_ms: r.get("enrolled_ms"),
        last_seen_ms: r.get("last_seen_ms"),
        last_success_ms: r.get("last_success_ms"),
        auth_status: r.get("auth_status"),
        revoked_ms: r.get("revoked_ms"),
        completed_count: r.get("completed_count"),
        reported_state: r.get("reported_state"),
        reported_pending: r.get("reported_pending"),
        reported_blocked: r.get("reported_blocked"),
        reported_error: r.get("reported_error"),
        reported_ms: r.get("reported_ms"),
        battery_pct: r.get("battery_pct"),
        is_charging: r.get::<Option<i64>, _>("is_charging").map(|v| v != 0),
        battery_opt_ignored: r.get::<Option<i64>, _>("battery_opt_ignored").map(|v| v != 0),
        network_type: r.get("network_type"),
        last_error_detail: r.get("last_error_detail"),
        pending_command: r.get("pending_command"),
        pending_command_at_ms: r.get("pending_command_at_ms"),
        last_command_ack: r.get("last_command_ack"),
        last_command_ack_at_ms: r.get("last_command_ack_at_ms"),
    }
}

fn map_constraint_err(err: sqlx::Error) -> ApiError {
    match err {
        sqlx::Error::Database(db_err) if db_err.is_unique_violation() => {
            ApiError::Conflict("device or credential already exists")
        }
        _ => ApiError::Internal,
    }
}

#[allow(clippy::too_many_arguments)]
async fn insert_enrolled_device_inner(
    conn: &mut SqliteConnection,
    id: &str,
    peer_id: &str,
    token_digest: &[u8],
    display_name: &str,
    android_version: &str,
    app_version: &str,
    now_ms: i64,
) -> Result<(), ApiError> {
    let id_exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM devices WHERE id = ?1")
        .bind(id)
        .fetch_one(&mut *conn)
        .await
        .map_err(|_| ApiError::Internal)?;
    if id_exists > 0 {
        return Err(ApiError::Conflict("device id already exists"));
    }

    let peer_active: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM devices WHERE peer_id = ?1 AND auth_status = 'active'",
    )
    .bind(peer_id)
    .fetch_one(&mut *conn)
    .await
    .map_err(|_| ApiError::Internal)?;
    if peer_active > 0 {
        return Err(ApiError::AlreadyEnrolled);
    }

    let digest_exists: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM devices WHERE token_digest = ?1")
            .bind(token_digest)
            .fetch_one(&mut *conn)
            .await
            .map_err(|_| ApiError::Internal)?;
    if digest_exists > 0 {
        return Err(ApiError::Conflict("credential conflict"));
    }

    sqlx::query(
        "INSERT INTO devices (
            id, peer_id, token_digest, display_name, android_version, app_version,
            enrolled_ms, last_seen_ms, last_success_ms, auth_status, revoked_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, NULL, 'active', NULL)",
    )
    .bind(id)
    .bind(peer_id)
    .bind(token_digest)
    .bind(display_name)
    .bind(android_version)
    .bind(app_version)
    .bind(now_ms)
    .execute(&mut *conn)
    .await
    .map_err(map_constraint_err)?;

    Ok(())
}

async fn revoke_device_inner(
    conn: &mut SqliteConnection,
    device_id: &str,
    now_ms: i64,
) -> Result<Option<DeviceRow>, ApiError> {
    let existing = sqlx::query(
        "SELECT d.id, d.display_name, d.android_version, d.app_version,
                d.enrolled_ms, d.last_seen_ms, d.last_success_ms,
                d.auth_status, d.revoked_ms,
                (SELECT COUNT(*) FROM device_images di WHERE di.device_id = d.id) AS completed_count,
                d.reported_state, d.reported_pending, d.reported_blocked,
                d.reported_error, d.reported_ms,
                d.battery_pct, d.is_charging, d.battery_opt_ignored,
                d.network_type, d.last_error_detail,
                d.pending_command, d.pending_command_at_ms,
                d.last_command_ack, d.last_command_ack_at_ms
         FROM devices d
         WHERE d.id = ?1 AND d.auth_status != 'removed'",
    )
    .bind(device_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ApiError::Internal)?;

    let Some(row) = existing else {
        return Ok(None);
    };
    let mut device = row_to_device(row);
    if device.auth_status == "active" {
        sqlx::query(
            "UPDATE devices
             SET auth_status = 'revoked', revoked_ms = ?1
             WHERE id = ?2 AND auth_status = 'active'",
        )
        .bind(now_ms)
        .bind(device_id)
        .execute(&mut *conn)
        .await
        .map_err(|_| ApiError::Internal)?;
        device.auth_status = "revoked".to_string();
        device.revoked_ms = Some(now_ms);
    }
    Ok(Some(device))
}

async fn reopen_device_inner(
    conn: &mut SqliteConnection,
    device_id: &str,
) -> Result<Option<DeviceRow>, ApiError> {
    let existing = sqlx::query(
        "SELECT d.id, d.display_name, d.android_version, d.app_version,
                d.enrolled_ms, d.last_seen_ms, d.last_success_ms,
                d.auth_status, d.revoked_ms,
                (d.token_digest IS NOT NULL) AS has_token,
                (SELECT COUNT(*) FROM device_images di WHERE di.device_id = d.id) AS completed_count,
                d.reported_state, d.reported_pending, d.reported_blocked,
                d.reported_error, d.reported_ms,
                d.battery_pct, d.is_charging, d.battery_opt_ignored,
                d.network_type, d.last_error_detail,
                d.pending_command, d.pending_command_at_ms,
                d.last_command_ack, d.last_command_ack_at_ms
         FROM devices d
         WHERE d.id = ?1 AND d.auth_status != 'removed'",
    )
    .bind(device_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ApiError::Internal)?;

    let Some(row) = existing else {
        return Ok(None);
    };
    let has_token: i64 = row.get("has_token");
    let mut device = row_to_device(row);
    if device.auth_status == "revoked" {
        if has_token == 0 {
            return Err(ApiError::Conflict(
                "device credential was erased and must re-enroll",
            ));
        }
        sqlx::query(
            "UPDATE devices
             SET auth_status = 'active', revoked_ms = NULL
             WHERE id = ?1 AND auth_status = 'revoked'",
        )
        .bind(device_id)
        .execute(&mut *conn)
        .await
        .map_err(|err| match err {
            sqlx::Error::Database(db_err) if db_err.is_unique_violation() => {
                ApiError::Conflict("another active device is already using this peer")
            }
            _ => ApiError::Internal,
        })?;
        device.auth_status = "active".to_string();
        device.revoked_ms = None;
    }
    Ok(Some(device))
}

async fn remove_device_inner(
    conn: &mut SqliteConnection,
    device_id: &str,
    now_ms: i64,
) -> Result<bool, ApiError> {
    let res = sqlx::query(
        "UPDATE devices
         SET auth_status = 'removed', revoked_ms = ?1, token_digest = NULL
         WHERE id = ?2 AND auth_status != 'removed'",
    )
    .bind(now_ms)
    .bind(device_id)
    .execute(&mut *conn)
    .await
    .map_err(|_| ApiError::Internal)?;
    Ok(res.rows_affected() > 0)
}

#[allow(clippy::too_many_arguments)]
async fn commit_backup_receipt_inner(
    conn: &mut SqliteConnection,
    receipt_id: &str,
    new_image_id: &str,
    device_id: &str,
    source_key: &str,
    sha256: &[u8],
    storage_key: &str,
    size_bytes: i64,
    mime_type: &str,
    width: u32,
    height: u32,
    filename: &str,
    folder: Option<&str>,
    captured_ms: Option<i64>,
    now_ms: i64,
) -> Result<ReceiptRow, ApiError> {
    let auth_status: Option<String> =
        sqlx::query_scalar("SELECT auth_status FROM devices WHERE id = ?1")
            .bind(device_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|_| ApiError::Internal)?;
    if auth_status.as_deref() != Some("active") {
        return Err(ApiError::Revoked);
    }

    let settings_row =
        sqlx::query("SELECT accepting, quota_bytes FROM server_settings WHERE id = 1")
            .fetch_one(&mut *conn)
            .await
            .map_err(|_| ApiError::Internal)?;
    let accepting: i64 = settings_row.get("accepting");
    let quota_bytes: i64 = settings_row.get("quota_bytes");
    if accepting == 0 {
        return Err(ApiError::IntakePaused("backup intake is paused"));
    }

    let existing_receipt: Option<String> = sqlx::query_scalar(
        "SELECT id FROM device_images WHERE device_id = ?1 AND source_key = ?2",
    )
    .bind(device_id)
    .bind(source_key)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ApiError::Internal)?;
    if existing_receipt.is_some() {
        return Err(ApiError::SourceConflict);
    }

    let existing_image = sqlx::query("SELECT id, integrity FROM images WHERE sha256 = ?1")
        .bind(sha256)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|_| ApiError::Internal)?;

    let (image_id, integrity) = if let Some(img_row) = existing_image {
        let id: String = img_row.get("id");
        let integ: String = img_row.get("integrity");
        if integ != "verified" {
            return Err(ApiError::IntegrityHold);
        }
        (id, integ)
    } else {
        let used_bytes: i64 =
            sqlx::query_scalar("SELECT COALESCE(SUM(size_bytes), 0) FROM images")
                .fetch_one(&mut *conn)
                .await
                .map_err(|_| ApiError::Internal)?;
        if used_bytes.saturating_add(size_bytes) > quota_bytes {
            return Err(ApiError::QuotaExceeded);
        }

        sqlx::query(
            "INSERT INTO images (
                id, sha256, storage_key, size_bytes, mime_type, width, height,
                stored_ms, integrity, verified_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'verified', ?8)",
        )
        .bind(new_image_id)
        .bind(sha256)
        .bind(storage_key)
        .bind(size_bytes)
        .bind(mime_type)
        .bind(i64::from(width))
        .bind(i64::from(height))
        .bind(now_ms)
        .execute(&mut *conn)
        .await
        .map_err(map_constraint_err)?;

        (new_image_id.to_string(), "verified".to_string())
    };

    sqlx::query(
        "INSERT INTO device_images (
            id, device_id, image_id, source_key, filename, folder, captured_ms,
            backed_up_ms, backup_status
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'complete')",
    )
    .bind(receipt_id)
    .bind(device_id)
    .bind(&image_id)
    .bind(source_key)
    .bind(filename)
    .bind(folder)
    .bind(captured_ms)
    .bind(now_ms)
    .execute(&mut *conn)
    .await
    .map_err(map_constraint_err)?;

    sqlx::query("UPDATE devices SET last_success_ms = ?1, last_seen_ms = ?1 WHERE id = ?2")
        .bind(now_ms)
        .bind(device_id)
        .execute(&mut *conn)
        .await
        .map_err(|_| ApiError::Internal)?;

    Ok(ReceiptRow {
        id: receipt_id.to_string(),
        device_id: device_id.to_string(),
        source_key: source_key.to_string(),
        image_id,
        sha256: sha256.to_vec(),
        size_bytes,
        filename: filename.to_string(),
        folder: folder.map(str::to_string),
        captured_ms,
        backed_up_ms: now_ms,
        integrity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use tempfile::TempDir;
    use uuid::Uuid;

    #[tokio::test]
    async fn touch_last_seen_coalesces_within_60_seconds() {
        let dir = TempDir::new().unwrap();
        let cert = rcgen::generate_simple_self_signed(vec!["photos.test.ts.net".to_string()]).unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        fs::write(&cert_path, cert.cert.pem()).unwrap();
        fs::write(&key_path, cert.key_pair.serialize_pem()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).unwrap();
        }

        let data_root = dir.path().join("data");
        let cfg = AppConfig {
            bind_addrs: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)],
            service_hostname: "photos.test.ts.net".to_string(),
            owner_node_id: "owner-1".to_string(),
            allowed_origins: vec!["https://dash.example.test".to_string()],
            recovery_epoch: Uuid::new_v4(),
            db_path: data_root.join("db").join("test.sqlite"),
            objects_dir: data_root.join("objects"),
            staging_dir: data_root.join("staging"),
            previews_dir: data_root.join("previews"),
            data_root,
            tls_cert_path: cert_path,
            tls_key_path: key_path,
            tailscaled_socket_path: dir.path().join("sock"),
            allow_loopback_bind: true,
            allow_public_devices: false,
            allow_open_enroll: false,
            web_dist_dir: None,
        };
        cfg.validate().unwrap();

        let db = Database::open_and_migrate(&cfg).await.unwrap();
        let dev_id = Uuid::new_v4().hyphenated().to_string();
        db.insert_enrolled_device(
            &dev_id,
            "peer-1",
            &[9u8; 32],
            "Test Phone",
            "15",
            "0.1.0",
            1_000_000,
        )
        .await
        .unwrap();

        // Within 60s -> no-op
        db.touch_last_seen_coalesced(&dev_id, 1_059_999).await.unwrap();
        assert_eq!(
            db.find_device_for_auth(&dev_id).await.unwrap().unwrap().last_seen_ms,
            1_000_000
        );

        // At 60s boundary -> updates
        db.touch_last_seen_coalesced(&dev_id, 1_060_000).await.unwrap();
        assert_eq!(
            db.find_device_for_auth(&dev_id).await.unwrap().unwrap().last_seen_ms,
            1_060_000
        );
    }
}
