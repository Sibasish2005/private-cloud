use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use crate::config::AppConfig;
use crate::db::{connect_existing_pool, stored_recovery_epoch, verify_integrity, Database};
use crate::error::ApiError;
use crate::models::{
    encode_sha256_lowercase_hex, format_ms_rfc3339, now_utc_ms, parse_sha256_lowercase_hex,
};
use crate::storage::{
    canonical_path_from_storage_key, create_private_dir_all_pub, hash_and_verify_file,
    reconcile_on_startup, AdmissionManager,
};

const STREAM_BUF_SIZE: usize = 64 * 1024;
const MANIFEST_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct ScrubReport {
    pub checked_images: usize,
    pub verified_ok: usize,
    pub corrupted: usize,
    pub missing: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManifestObject {
    pub storage_key: String,
    pub sha256: String,
    pub size_bytes: i64,
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RecoveryManifest {
    pub format_version: u32,
    pub created_at: String,
    pub api_version: String,
    pub sqlite_version: String,
    pub applied_migrations: Vec<i64>,
    pub recovery_epoch: String,
    pub db_sha256: String,
    pub image_count: usize,
    pub device_count: i64,
    pub total_original_bytes: i64,
    pub objects: Vec<ManifestObject>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RecoveryExportSummary {
    pub manifest_path: PathBuf,
    pub complete_marker_path: PathBuf,
    pub db_sha256: String,
    pub manifest_sha256: String,
    pub object_count: usize,
    pub total_original_bytes: i64,
    pub applied_migrations: Vec<i64>,
    pub recovery_epoch: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RestoreOptions {
    pub revoke_all_devices: bool,
    pub open_intake: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RestoreSummary {
    pub target_data_root: PathBuf,
    pub restored_images: usize,
    pub restored_bytes: i64,
    pub revoked_devices: u64,
    pub previous_recovery_epoch: String,
    pub new_recovery_epoch: String,
    pub backup_created_at: String,
    pub accepting_writes: bool,
}

pub async fn scrub_storage(
    db: &Database,
    objects_dir: &Path,
    admission: &AdmissionManager,
) -> Result<ScrubReport, ApiError> {
    let mut report = ScrubReport::default();
    let rows = db.list_images_for_reconciliation().await?;
    let now_ms = now_utc_ms();

    for row in rows {
        report.checked_images += 1;
        let Ok(canon_path) = canonical_path_from_storage_key(objects_dir, &row.storage_key) else {
            let _ = db.mark_image_integrity(&row.id, "corrupt").await;
            admission.integrity_hold.store(true, Ordering::Release);
            report.corrupted += 1;
            continue;
        };

        let expected_sha: [u8; 32] = match row.sha256.as_slice().try_into() {
            Ok(arr) => arr,
            Err(_) => {
                let _ = db.mark_image_integrity(&row.id, "corrupt").await;
                admission.integrity_hold.store(true, Ordering::Release);
                report.corrupted += 1;
                continue;
            }
        };

        let meta_res = fs::symlink_metadata(&canon_path);
        match meta_res {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let _ = db.mark_image_integrity(&row.id, "missing").await;
                admission.integrity_hold.store(true, Ordering::Release);
                report.missing += 1;
                continue;
            }
            Err(_) => {
                let _ = db.mark_image_integrity(&row.id, "corrupt").await;
                admission.integrity_hold.store(true, Ordering::Release);
                report.corrupted += 1;
                continue;
            }
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    let _ = db.mark_image_integrity(&row.id, "corrupt").await;
                    admission.integrity_hold.store(true, Ordering::Release);
                    report.corrupted += 1;
                    continue;
                }
            }
        }

        if hash_and_verify_file(&canon_path, row.size_bytes, &expected_sha).is_err() {
            let _ = db.mark_image_integrity(&row.id, "corrupt").await;
            admission.integrity_hold.store(true, Ordering::Release);
            report.corrupted += 1;
            continue;
        }

        if row.integrity != "verified" {
            admission.integrity_hold.store(true, Ordering::Release);
            if row.integrity == "missing" {
                report.missing += 1;
            } else {
                report.corrupted += 1;
            }
            continue;
        }

        let _ = db.touch_image_verified(&row.id, now_ms).await;
        report.verified_ok += 1;
    }

    Ok(report)
}

pub async fn export_recovery_set(
    config: &AppConfig,
    db: &Database,
    dest_dir: &Path,
) -> Result<RecoveryExportSummary, ApiError> {
    export_recovery_set_from_pool(config, db.pool(), dest_dir).await
}

pub async fn export_recovery_set_from_pool(
    config: &AppConfig,
    pool: &SqlitePool,
    dest_dir: &Path,
) -> Result<RecoveryExportSummary, ApiError> {
    ensure_no_parent_traversal(dest_dir)?;
    if fs::symlink_metadata(dest_dir.join("COMPLETE")).is_ok() {
        return Err(ApiError::Conflict(
            "destination already contains a COMPLETE recovery generation",
        ));
    }

    create_private_dir_all_pub(dest_dir).map_err(|_| ApiError::Internal)?;
    let dest_meta = fs::symlink_metadata(dest_dir).map_err(|_| ApiError::Internal)?;
    if dest_meta.file_type().is_symlink() || !dest_meta.is_dir() {
        return Err(ApiError::InvalidFields("destination must be a regular directory"));
    }

    let canon_data_root = fs::canonicalize(&config.data_root).map_err(|_| ApiError::Internal)?;
    let canon_dest = fs::canonicalize(dest_dir).map_err(|_| ApiError::Internal)?;
    if canon_dest.starts_with(&canon_data_root) || canon_data_root.starts_with(&canon_dest) {
        return Err(ApiError::InvalidFields(
            "recovery export directory must be outside server data_root",
        ));
    }

    let dest_objects_dir = dest_dir.join("objects");
    create_private_dir_all_pub(&dest_objects_dir).map_err(|_| ApiError::Internal)?;

    let tmp_db_path = dest_dir.join("db.sqlite.tmp");
    if fs::symlink_metadata(&tmp_db_path).is_ok() {
        fs::remove_file(&tmp_db_path).map_err(|_| ApiError::Internal)?;
    }

    let tmp_db_str = tmp_db_path
        .to_str()
        .ok_or(ApiError::InvalidFields("snapshot path must be valid UTF-8"))?;
    sqlx::query("VACUUM INTO ?1")
        .bind(tmp_db_str)
        .execute(pool)
        .await
        .map_err(|_| ApiError::Internal)?;
    set_private_file_mode(&tmp_db_path)?;

    let snap_pool = connect_existing_pool(&tmp_db_path).await?;
    let snapshot_epoch = stored_recovery_epoch(&snap_pool).await;
    let snap_read = read_snapshot_manifest_data(&snap_pool).await;
    snap_pool.close().await;
    let (sqlite_version, applied_migrations, device_count, manifest_objects, total_original_bytes) =
        snap_read?;

    // Copy any SQLite WAL/SHM created if opened briefly; remove them cleanly before finalizing.
    for sidecar in ["db.sqlite.tmp-wal", "db.sqlite.tmp-shm", "db.sqlite-wal", "db.sqlite-shm"] {
        let p = dest_dir.join(sidecar);
        if fs::symlink_metadata(&p).is_ok() {
            let _ = fs::remove_file(&p);
        }
    }

    let db_sha256_bytes = stream_sha256_file(&tmp_db_path)?;
    let db_sha256 = encode_sha256_lowercase_hex(&db_sha256_bytes);
    let final_db_path = dest_dir.join("db.sqlite");
    fs::rename(&tmp_db_path, &final_db_path).map_err(|_| ApiError::Internal)?;
    set_private_file_mode(&final_db_path)?;

    for item in &manifest_objects {
        let sha_arr = parse_sha256_lowercase_hex(&item.sha256)
            .map_err(|_| ApiError::IntegrityHold)?;
        let src_obj = canonical_path_from_storage_key(&config.objects_dir, &item.storage_key)?;
        hash_and_verify_file(&src_obj, item.size_bytes, &sha_arr)?;

        let dst_obj = canonical_path_from_storage_key(&dest_objects_dir, &item.storage_key)?;
        if fs::symlink_metadata(&dst_obj).is_ok() {
            hash_and_verify_file(&dst_obj, item.size_bytes, &sha_arr)?;
            continue;
        }

        if let Some(parent) = dst_obj.parent() {
            create_private_dir_all_pub(parent).map_err(|_| ApiError::Internal)?;
        }
        let tmp_obj = dst_obj.with_extension(format!("tmp-{}", Uuid::new_v4().hyphenated()));
        copy_and_verify_file(&src_obj, &tmp_obj, item.size_bytes, &sha_arr)?;
        fs::rename(&tmp_obj, &dst_obj).map_err(|_| {
            let _ = fs::remove_file(&tmp_obj);
            ApiError::Internal
        })?;
        set_private_file_mode(&dst_obj)?;
        hash_and_verify_file(&dst_obj, item.size_bytes, &sha_arr)?;
    }

    let created_at = format_ms_rfc3339(now_utc_ms()).map_err(|_| ApiError::Internal)?;
    let recovery_epoch = snapshot_epoch?.unwrap_or(config.recovery_epoch).to_string();
    let object_count = manifest_objects.len();

    let manifest = RecoveryManifest {
        format_version: MANIFEST_FORMAT_VERSION,
        created_at: created_at.clone(),
        api_version: env!("CARGO_PKG_VERSION").to_string(),
        sqlite_version,
        applied_migrations: applied_migrations.clone(),
        recovery_epoch: recovery_epoch.clone(),
        db_sha256: db_sha256.clone(),
        image_count: object_count,
        device_count,
        total_original_bytes,
        objects: manifest_objects,
    };

    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|_| ApiError::Internal)?;
    let manifest_sha256_bytes: [u8; 32] = Sha256::digest(&manifest_bytes).into();
    let manifest_sha256 = encode_sha256_lowercase_hex(&manifest_sha256_bytes);

    let manifest_path = dest_dir.join("manifest.json");
    write_private_atomic(&manifest_path, &manifest_bytes)?;

    let complete_marker_path = dest_dir.join("COMPLETE");
    let complete_content = format!("manifest_sha256={manifest_sha256}\n");
    write_private_atomic(&complete_marker_path, complete_content.as_bytes())?;

    Ok(RecoveryExportSummary {
        manifest_path,
        complete_marker_path,
        db_sha256,
        manifest_sha256,
        object_count,
        total_original_bytes,
        applied_migrations,
        recovery_epoch,
        created_at,
    })
}

pub async fn restore_from_recovery_set(
    export_dir: &Path,
    target_data_root: &Path,
    options: RestoreOptions,
) -> Result<RestoreSummary, ApiError> {
    ensure_no_parent_traversal(export_dir)?;
    ensure_no_parent_traversal(target_data_root)?;

    let export_meta = fs::symlink_metadata(export_dir)
        .map_err(|_| ApiError::InvalidFields("export directory not found"))?;
    if export_meta.file_type().is_symlink() || !export_meta.is_dir() {
        return Err(ApiError::InvalidFields("export_dir must be a regular directory"));
    }

    let complete_path = export_dir.join("COMPLETE");
    ensure_regular_non_symlink_path(&complete_path)?;
    let complete_text = fs::read_to_string(&complete_path).map_err(|_| ApiError::IntegrityHold)?;
    let expected_manifest_hex = complete_text
        .trim()
        .strip_prefix("manifest_sha256=")
        .ok_or(ApiError::IntegrityHold)?;
    let expected_manifest_sha =
        parse_sha256_lowercase_hex(expected_manifest_hex).map_err(|_| ApiError::IntegrityHold)?;

    let manifest_path = export_dir.join("manifest.json");
    ensure_regular_non_symlink_path(&manifest_path)?;
    let manifest_bytes = fs::read(&manifest_path).map_err(|_| ApiError::IntegrityHold)?;
    let actual_manifest_sha: [u8; 32] = Sha256::digest(&manifest_bytes).into();
    if actual_manifest_sha != expected_manifest_sha {
        return Err(ApiError::IntegrityHold);
    }

    let manifest: RecoveryManifest =
        serde_json::from_slice(&manifest_bytes).map_err(|_| ApiError::IntegrityHold)?;
    if manifest.format_version != MANIFEST_FORMAT_VERSION {
        return Err(ApiError::IntegrityHold);
    }
    if manifest.objects.len() != manifest.image_count {
        return Err(ApiError::IntegrityHold);
    }

    let src_db_path = export_dir.join("db.sqlite");
    ensure_regular_non_symlink_path(&src_db_path)?;
    let expected_db_sha =
        parse_sha256_lowercase_hex(&manifest.db_sha256).map_err(|_| ApiError::IntegrityHold)?;
    let db_len = i64::try_from(fs::symlink_metadata(&src_db_path).map_err(|_| ApiError::IntegrityHold)?.len())
        .map_err(|_| ApiError::IntegrityHold)?;
    hash_and_verify_file(&src_db_path, db_len, &expected_db_sha)?;

    let src_objects_dir = export_dir.join("objects");
    for item in &manifest.objects {
        let sha_arr =
            parse_sha256_lowercase_hex(&item.sha256).map_err(|_| ApiError::IntegrityHold)?;
        let src_obj = canonical_path_from_storage_key(&src_objects_dir, &item.storage_key)?;
        hash_and_verify_file(&src_obj, item.size_bytes, &sha_arr)?;
    }

    let target_name = target_data_root
        .file_name()
        .ok_or(ApiError::InvalidFields("restore target needs a directory name"))?;
    let target_parent = target_data_root
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let export_root = fs::canonicalize(export_dir).map_err(|_| ApiError::Internal)?;
    create_private_dir_all_pub(target_parent).map_err(|_| ApiError::Internal)?;
    let target_parent = fs::canonicalize(target_parent).map_err(|_| ApiError::Internal)?;
    let target = target_parent.join(target_name);
    if target.starts_with(&export_root) || export_root.starts_with(&target) {
        return Err(ApiError::InvalidFields("restore target and source must be separate"));
    }
    match target.symlink_metadata() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(ApiError::Conflict("restore target already exists")),
    }

    let workspace = tempfile::Builder::new()
        .prefix(".private-photos-restore-")
        .tempdir_in(&target_parent)
        .map_err(|_| ApiError::Internal)?;
    let staging_root = workspace.path();
    let incomplete = staging_root.join(".restore-incomplete");
    write_private_atomic(&incomplete, b"Restore in progress\n")?;
    sync_restore_directory(staging_root)?;

    let target_db_dir = staging_root.join("db");
    let target_db_path = target_db_dir.join("private_photos.sqlite");
    let target_objects_dir = staging_root.join("objects");
    let target_staging_dir = staging_root.join("staging");
    let target_previews_dir = staging_root.join("previews");
    create_private_dir_all_pub(&target_db_dir).map_err(|_| ApiError::Internal)?;
    create_private_dir_all_pub(&target_objects_dir).map_err(|_| ApiError::Internal)?;
    create_private_dir_all_pub(&target_staging_dir).map_err(|_| ApiError::Internal)?;
    create_private_dir_all_pub(&target_previews_dir).map_err(|_| ApiError::Internal)?;

    copy_and_verify_file(&src_db_path, &target_db_path, db_len, &expected_db_sha)?;
    let snapshot = connect_existing_pool(&target_db_path).await?;
    let snapshot_data = read_snapshot_manifest_data(&snapshot).await;
    snapshot.close().await;
    let (_, migrations, device_count, objects, size) = snapshot_data?;
    if migrations != manifest.applied_migrations || device_count != manifest.device_count ||
        objects != manifest.objects || size != manifest.total_original_bytes
    {
        return Err(ApiError::IntegrityHold);
    }

    for item in &manifest.objects {
        let sha_arr =
            parse_sha256_lowercase_hex(&item.sha256).map_err(|_| ApiError::IntegrityHold)?;
        let src_obj = canonical_path_from_storage_key(&src_objects_dir, &item.storage_key)?;
        let dst_obj = canonical_path_from_storage_key(&target_objects_dir, &item.storage_key)?;
        if let Some(parent) = dst_obj.parent() {
            create_private_dir_all_pub(parent).map_err(|_| ApiError::Internal)?;
        }
        copy_and_verify_file(&src_obj, &dst_obj, item.size_bytes, &sha_arr)?;
    }

    // Validate restored database schema, integrity, FK constraints, and restored object provenance
    let new_epoch = Uuid::new_v4();
    let cfg = build_restore_verify_config(
        staging_root,
        &target_db_path,
        &target_objects_dir,
        &target_staging_dir,
        &target_previews_dir,
        new_epoch,
    )?;

    let db = Database::open_and_migrate(&cfg).await?;

    let admission = AdmissionManager::new(0);
    let rec = reconcile_on_startup(
        &db,
        &target_objects_dir,
        &target_staging_dir,
        &target_previews_dir,
        &admission,
    )
    .await?;
    let scrub = scrub_storage(&db, &target_objects_dir, &admission).await?;
    if rec.integrity_incidents > 0 || scrub.corrupted > 0 || scrub.missing > 0 {
        db.close().await;
        return Err(ApiError::IntegrityHold);
    }

    let policy = db.apply_restore_policy(new_epoch, options.open_intake, options.revoke_all_devices).await;
    db.close().await;
    let revoked_devices = policy?;
    sync_restore_tree(staging_root)?;
    fs::remove_file(incomplete).map_err(|_| ApiError::Internal)?;
    sync_restore_directory(staging_root)?;
    fs::rename(staging_root, target).map_err(|_| ApiError::Conflict("could not publish restore target"))?;
    sync_restore_directory(&target_parent)?;

    Ok(RestoreSummary {
        target_data_root: target_data_root.to_path_buf(),
        restored_images: scrub.verified_ok,
        restored_bytes: manifest.total_original_bytes,
        revoked_devices,
        previous_recovery_epoch: manifest.recovery_epoch,
        new_recovery_epoch: new_epoch.hyphenated().to_string(),
        backup_created_at: manifest.created_at,
        accepting_writes: options.open_intake,
    })
}

#[cfg(unix)]
fn sync_restore_directory(path: &Path) -> Result<(), ApiError> {
    File::open(path).and_then(|dir| dir.sync_all()).map_err(|_| ApiError::Internal)
}

#[cfg(not(unix))]
fn sync_restore_directory(_path: &Path) -> Result<(), ApiError> {
    Ok(())
}

fn sync_restore_tree(path: &Path) -> Result<(), ApiError> {
    for entry in fs::read_dir(path).map_err(|_| ApiError::Internal)? {
        let entry = entry.map_err(|_| ApiError::Internal)?;
        if entry.file_type().map_err(|_| ApiError::Internal)?.is_dir() {
            sync_restore_tree(&entry.path())?;
        }
    }
    sync_restore_directory(path)
}

async fn read_snapshot_manifest_data(
    pool: &SqlitePool,
) -> Result<(String, Vec<i64>, i64, Vec<ManifestObject>, i64), ApiError> {
    verify_integrity(pool).await?;

    let sqlite_version: String = sqlx::query_scalar("SELECT sqlite_version()")
        .fetch_one(pool)
        .await
        .map_err(|_| ApiError::IntegrityHold)?;
    let applied_migrations: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version ASC")
            .fetch_all(pool)
            .await
            .map_err(|_| ApiError::IntegrityHold)?;
    let device_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM devices")
        .fetch_one(pool)
        .await
        .map_err(|_| ApiError::IntegrityHold)?;

    let has_damaged_images: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM images WHERE integrity <> 'verified')")
            .fetch_one(pool)
            .await
            .map_err(|_| ApiError::IntegrityHold)?;
    if has_damaged_images {
        return Err(ApiError::IntegrityHold);
    }

    let rows = sqlx::query(
        "SELECT sha256, storage_key, size_bytes, mime_type
         FROM images
         ORDER BY storage_key ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|_| ApiError::IntegrityHold)?;

    let mut objects = Vec::with_capacity(rows.len());
    let mut total_bytes: i64 = 0;
    for r in rows {
        let sha_vec: Vec<u8> = r.get("sha256");
        let storage_key: String = r.get("storage_key");
        let size_bytes: i64 = r.get("size_bytes");
        let mime_type: String = r.get("mime_type");
        if sha_vec.len() != 32 {
            return Err(ApiError::IntegrityHold);
        }
        total_bytes = total_bytes.saturating_add(size_bytes);
        objects.push(ManifestObject {
            storage_key,
            sha256: encode_sha256_lowercase_hex(&sha_vec),
            size_bytes,
            mime_type,
        });
    }

    Ok((
        sqlite_version,
        applied_migrations,
        device_count,
        objects,
        total_bytes,
    ))
}

fn ensure_no_parent_traversal(path: &Path) -> Result<(), ApiError> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(ApiError::InvalidFields("path must not contain '..'"));
    }
    Ok(())
}

fn ensure_regular_non_symlink_path(path: &Path) -> Result<(), ApiError> {
    let meta = fs::symlink_metadata(path).map_err(|_| ApiError::IntegrityHold)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ApiError::IntegrityHold);
    }
    Ok(())
}

fn stream_sha256_file(path: &Path) -> Result<[u8; 32], ApiError> {
    let file = File::open(path).map_err(|_| ApiError::Internal)?;
    let mut reader = BufReader::with_capacity(STREAM_BUF_SIZE, file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; STREAM_BUF_SIZE];
    loop {
        let n = reader.read(&mut buf).map_err(|_| ApiError::Internal)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

fn copy_and_verify_file(
    src: &Path,
    tmp_dst: &Path,
    expected_size: i64,
    expected_sha: &[u8; 32],
) -> Result<(), ApiError> {
    let in_file = File::open(src).map_err(|_| ApiError::Internal)?;
    let mut reader = BufReader::with_capacity(STREAM_BUF_SIZE, in_file);
    let mut out_file = create_private_tmp_file(tmp_dst)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; STREAM_BUF_SIZE];
    let mut total: i64 = 0;
    loop {
        let n = reader.read(&mut buf).map_err(|_| ApiError::Internal)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(i64::try_from(n).unwrap_or(0));
        out_file.write_all(&buf[..n]).map_err(|_| ApiError::Internal)?;
        hasher.update(&buf[..n]);
    }
    out_file.sync_all().map_err(|_| ApiError::Internal)?;
    drop(out_file);

    let actual_sha: [u8; 32] = hasher.finalize().into();
    if total != expected_size || &actual_sha != expected_sha {
        let _ = fs::remove_file(tmp_dst);
        return Err(ApiError::IntegrityHold);
    }
    Ok(())
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), ApiError> {
    let tmp = path.with_extension(format!("tmp-{}", Uuid::new_v4().hyphenated()));
    let mut f = create_private_tmp_file(&tmp)?;
    f.write_all(bytes).map_err(|_| ApiError::Internal)?;
    f.sync_all().map_err(|_| ApiError::Internal)?;
    drop(f);
    fs::rename(&tmp, path).map_err(|_| {
        let _ = fs::remove_file(&tmp);
        ApiError::Internal
    })?;
    set_private_file_mode(path)?;
    Ok(())
}

#[cfg(unix)]
fn create_private_tmp_file(path: &Path) -> Result<File, ApiError> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| ApiError::Internal)
}

#[cfg(not(unix))]
fn create_private_tmp_file(path: &Path) -> Result<File, ApiError> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|_| ApiError::Internal)
}

#[cfg(unix)]
fn set_private_file_mode(path: &Path) -> Result<(), ApiError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|_| ApiError::Internal)
}

#[cfg(not(unix))]
fn set_private_file_mode(_path: &Path) -> Result<(), ApiError> {
    Ok(())
}

fn build_restore_verify_config(
    data_root: &Path,
    db_path: &Path,
    objects_dir: &Path,
    staging_dir: &Path,
    previews_dir: &Path,
    recovery_epoch: Uuid,
) -> Result<AppConfig, ApiError> {
    Ok(AppConfig {
        bind_addrs: vec![],
        service_hostname: "restore-verify.local".to_string(),
        owner_node_id: "restore-verify-owner".to_string(),
        allowed_origins: vec![],
        recovery_epoch,
        data_root: data_root.to_path_buf(),
        db_path: db_path.to_path_buf(),
        objects_dir: objects_dir.to_path_buf(),
        staging_dir: staging_dir.to_path_buf(),
        previews_dir: previews_dir.to_path_buf(),
        tls_cert_path: PathBuf::new(),
        tls_key_path: PathBuf::new(),
        tailscaled_socket_path: PathBuf::new(),
        allow_loopback_bind: false,
        allow_public_devices: false,
        allow_open_enroll: false,
        web_dist_dir: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use tempfile::TempDir;

    use crate::models::now_utc_ms;
    use crate::storage::{derive_storage_key, publish_or_verify_existing};

    fn make_cfg(root: &Path, cert_path: &Path, key_path: &Path) -> AppConfig {
        let data_root = root.join("data");
        let cfg = AppConfig {
            bind_addrs: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)],
            service_hostname: "photos.test.ts.net".to_string(),
            owner_node_id: "owner-1".to_string(),
            allowed_origins: vec!["https://dash.example.test".to_string()],
            recovery_epoch: Uuid::new_v4(),
            db_path: data_root.join("db").join("private_photos.sqlite"),
            objects_dir: data_root.join("objects"),
            staging_dir: data_root.join("staging"),
            previews_dir: data_root.join("previews"),
            data_root,
            tls_cert_path: cert_path.to_path_buf(),
            tls_key_path: key_path.to_path_buf(),
            tailscaled_socket_path: root.join("sock"),
            allow_loopback_bind: true,
            allow_public_devices: false,
        allow_open_enroll: false,
            web_dist_dir: None,
        };
        cfg.validate().unwrap();
        cfg
    }

    fn write_certs(dir: &Path) -> (PathBuf, PathBuf) {
        let cert = rcgen::generate_simple_self_signed(vec!["photos.test.ts.net".to_string()]).unwrap();
        let cert_path = dir.join("cert.pem");
        let key_path = dir.join("key.pem");
        fs::write(&cert_path, cert.cert.pem()).unwrap();
        fs::write(&key_path, cert.key_pair.serialize_pem()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        (cert_path, key_path)
    }

    #[tokio::test]
    async fn export_scrub_bitrot_and_isolated_restore_work_safely() {
        let dir = TempDir::new().unwrap();
        let (cert, key) = write_certs(dir.path());
        let cfg = make_cfg(dir.path(), &cert, &key);
        let db = Database::open_and_migrate(&cfg).await.unwrap();

        let dev1 = Uuid::new_v4().hyphenated().to_string();
        let now = now_utc_ms();
        db.insert_enrolled_device(&dev1, "peer-1", &[7u8; 32], "Phone 1", "15", "0.1.0", now)
            .await
            .unwrap();

        let dev_rev = Uuid::new_v4().hyphenated().to_string();
        db.insert_enrolled_device(&dev_rev, "peer-rev", &[8u8; 32], "Old Phone", "14", "0.1.0", now)
            .await
            .unwrap();
        db.revoke_device(&dev_rev, now + 10).await.unwrap();

        let sample = b"synthetic-canonical-bytes-for-recovery-test";
        let sha: [u8; 32] = Sha256::digest(sample).into();
        let sha_hex = encode_sha256_lowercase_hex(&sha);
        let stage_path = cfg.staging_dir.join("seed.tmp");
        fs::write(&stage_path, sample).unwrap();
        let (canon_path, storage_key, created) =
            publish_or_verify_existing(&stage_path, &cfg.objects_dir, &sha_hex, sample.len() as i64, &sha)
                .unwrap();
        assert!(created);
        assert_eq!(storage_key, derive_storage_key(&sha_hex));

        // Leave disposable preview + staging files that export must exclude
        fs::write(cfg.previews_dir.join("ignore-preview.jpg"), b"preview").unwrap();
        fs::write(cfg.staging_dir.join("ignore-stage.tmp"), b"staging").unwrap();

        let img_id = Uuid::new_v4().hyphenated().to_string();
        let rec_id = Uuid::new_v4().hyphenated().to_string();
        let src_key = Uuid::new_v4().hyphenated().to_string();
        db.commit_backup_receipt(
            &rec_id,
            &img_id,
            &dev1,
            &src_key,
            &sha,
            &storage_key,
            sample.len() as i64,
            "image/jpeg",
            64,
            48,
            "IMG_0001.jpg",
            Some("Camera"),
            Some(now),
            now + 20,
        )
        .await
        .unwrap();

        // Healthy scrub passes
        let admission = AdmissionManager::new(0);
        let scrub1 = scrub_storage(&db, &cfg.objects_dir, &admission).await.unwrap();
        assert_eq!(scrub1, ScrubReport {
            checked_images: 1,
            verified_ok: 1,
            corrupted: 0,
            missing: 0,
        });
        assert!(!admission.integrity_hold.load(Ordering::Acquire));

        // Exercise a legacy catalog without a stored recovery epoch.
        sqlx::raw_sql("DROP TABLE recovery_state; DELETE FROM _sqlx_migrations WHERE version = 3")
            .execute(db.pool())
            .await
            .unwrap();

        // Online backup export succeeds and writes COMPLETE
        let export_dir = dir.path().join("recovery-gen-1");
        let summary = export_recovery_set(&cfg, &db, &export_dir).await.unwrap();
        assert_eq!(summary.object_count, 1);
        assert!(export_dir.join("COMPLETE").is_file());
        assert!(!export_dir.join("previews").exists());
        assert!(!export_dir.join("staging").exists());

        // Re-exporting over COMPLETE dir is rejected
        assert!(matches!(
            export_recovery_set(&cfg, &db, &export_dir).await,
            Err(ApiError::Conflict(_))
        ));

        // Restore without COMPLETE marker fails
        let incomplete_dir = dir.path().join("recovery-incomplete");
        fs::create_dir_all(&incomplete_dir).unwrap();
        assert!(matches!(
            restore_from_recovery_set(&incomplete_dir, &dir.path().join("bad-restore"), RestoreOptions::default()).await,
            Err(ApiError::IntegrityHold)
        ));

        // Restore onto clean isolated target preserves revoked state, sets fresh epoch, closes intake
        let restore_target = dir.path().join("isolated-restore-1");
        let restored = restore_from_recovery_set(
            &export_dir,
            &restore_target,
            RestoreOptions {
                revoke_all_devices: false,
                open_intake: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(restored.restored_images, 1);
        assert_ne!(restored.new_recovery_epoch, restored.previous_recovery_epoch);
        assert!(!restored.accepting_writes);

        // Verify restored DB settings (accepting == false) and revoked device stayed revoked
        let restored_pool = connect_existing_pool(&restore_target.join("db").join("private_photos.sqlite"))
            .await
            .unwrap();
        assert_eq!(
            stored_recovery_epoch(&restored_pool).await.unwrap().unwrap().to_string(),
            restored.new_recovery_epoch,
        );
        let accepting: i64 = sqlx::query_scalar("SELECT accepting FROM server_settings WHERE id = 1")
            .fetch_one(&restored_pool)
            .await
            .unwrap();
        assert_eq!(accepting, 0);
        let rev_status: String = sqlx::query_scalar("SELECT auth_status FROM devices WHERE id = ?1")
            .bind(&dev_rev)
            .fetch_one(&restored_pool)
            .await
            .unwrap();
        assert_eq!(rev_status, "revoked");
        restored_pool.close().await;

        // Restore with revoke_all_devices revokes dev1 cleanly (defense against post-snapshot revocation rollback)
        let restore_target2 = dir.path().join("isolated-restore-2");
        let restored2 = restore_from_recovery_set(
            &export_dir,
            &restore_target2,
            RestoreOptions {
                revoke_all_devices: true,
                open_intake: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(restored2.revoked_devices, 1);

        // Corrupt canonical object bit-for-bit same length on source -> scrub catches bitrot!
        let mut flipped = sample.to_vec();
        flipped[0] ^= 0xFF;
        fs::write(&canon_path, &flipped).unwrap();
        let scrub2 = scrub_storage(&db, &cfg.objects_dir, &admission).await.unwrap();
        assert_eq!(scrub2.corrupted, 1);
        assert!(admission.integrity_hold.load(Ordering::Acquire));

        db.close().await;
    }
}
