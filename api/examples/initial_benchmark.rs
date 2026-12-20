use std::io::Cursor;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use image::{ImageBuffer, ImageFormat, Rgb, RgbImage};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::Row;
use tempfile::TempDir;
use uuid::Uuid;

use private_photos_api::build_app_state;
use private_photos_api::config::AppConfig;
use private_photos_api::db::GalleryFilter;
use private_photos_api::models::{encode_sha256_lowercase_hex, now_utc_ms};
use private_photos_api::peer::StubPeerResolver;
use private_photos_api::recovery::{
    export_recovery_set, restore_from_recovery_set, scrub_storage, RestoreOptions,
};
use private_photos_api::storage::{
    create_staging_file, derive_preview_path, derive_storage_key, generate_preview_jpeg,
    publish_or_verify_existing, validate_staged_image,
};

fn make_synthetic_jpeg(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let img: RgbImage = ImageBuffer::from_fn(w, h, |x, y| {
        Rgb([
            (x as u8).wrapping_add(seed),
            (y as u8).wrapping_mul(3),
            ((x ^ y) as u8).wrapping_add(seed),
        ])
    });
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

fn write_certs(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let cert = rcgen::generate_simple_self_signed(vec!["bench.test.ts.net".to_string()]).unwrap();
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

fn make_config(root: &Path) -> AppConfig {
    let (cert_path, key_path) = write_certs(root);
    let data_root = root.join("data");
    let cfg = AppConfig {
        bind_addrs: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)],
        service_hostname: "bench.test.ts.net".to_string(),
        owner_node_id: "owner-bench".to_string(),
        allowed_origins: vec!["https://dashboard.example.test".to_string()],
        recovery_epoch: Uuid::new_v4(),
        db_path: data_root.join("db").join("bench.sqlite"),
        objects_dir: data_root.join("objects"),
        staging_dir: data_root.join("staging"),
        previews_dir: data_root.join("previews"),
        data_root,
        tls_cert_path: cert_path,
        tls_key_path: key_path,
        tailscaled_socket_path: root.join("sock"),
        allow_loopback_bind: true,
        allow_public_devices: false,
        allow_open_enroll: false,
        web_dist_dir: None,
    };
    cfg.validate().unwrap();
    cfg
}

fn percentile_ms(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 * p).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx]
}

#[tokio::main]
async fn main() {
    let dir = TempDir::new().unwrap();
    let cfg = make_config(dir.path());
    let resolver = Arc::new(StubPeerResolver::new());

    // 1. Clean startup timing
    let t0 = Instant::now();
    let state = build_app_state(cfg.clone(), resolver.clone()).await.unwrap();
    let clean_startup_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let sqlite_ver = state.db.sqlite_version().await.unwrap();

    // Enroll test device
    let dev_id = Uuid::new_v4().hyphenated().to_string();
    let now = now_utc_ms();
    state
        .db
        .insert_enrolled_device(&dev_id, "bench-phone", &[1u8; 32], "Bench Phone", "15", "0.1.0", now)
        .await
        .unwrap();

    // 2. Benchmark synthetic photo validation + publication + SQLite commit (12x 1920x1080 JPEGs)
    let mut sample_jpegs = Vec::new();
    for s in 0..12u8 {
        sample_jpegs.push(make_synthetic_jpeg(1920, 1080, s.wrapping_mul(17)));
    }
    let mut total_ingested_bytes = 0usize;
    let mut first_canon_path = None;
    let mut first_sha_hex = String::new();

    let ingest_start = Instant::now();
    for (idx, bytes) in sample_jpegs.iter().enumerate() {
        let sha: [u8; 32] = Sha256::digest(bytes).into();
        let (stage_path, mut f) = create_staging_file(&cfg.staging_dir).unwrap();
        std::io::Write::write_all(&mut f, bytes).unwrap();
        f.sync_all().unwrap();
        drop(f);

        let validated =
            validate_staged_image(&stage_path, "image/jpeg", bytes.len() as i64, &sha).unwrap();
        let (canon_path, storage_key, _created) = publish_or_verify_existing(
            &stage_path,
            &cfg.objects_dir,
            &validated.sha256_hex,
            validated.size_bytes,
            &validated.sha256,
        )
        .unwrap();
        if first_canon_path.is_none() {
            first_canon_path = Some(canon_path);
            first_sha_hex = validated.sha256_hex.clone();
        }
        state
            .db
            .commit_backup_receipt(
                &Uuid::new_v4().hyphenated().to_string(),
                &Uuid::new_v4().hyphenated().to_string(),
                &dev_id,
                &Uuid::new_v4().hyphenated().to_string(),
                &validated.sha256,
                &storage_key,
                validated.size_bytes,
                validated.mime_type,
                validated.width,
                validated.height,
                &format!("IMG_{idx:04}.jpg"),
                Some("DCIM/Camera"),
                Some(now + idx as i64),
                now + idx as i64,
            )
            .await
            .unwrap();
        total_ingested_bytes += bytes.len();
    }
    let ingest_secs = ingest_start.elapsed().as_secs_f64();
    let ingest_mib_per_s = (total_ingested_bytes as f64 / (1024.0 * 1024.0)) / ingest_secs;

    // 3. Cold preview generation latency from 1920x1080 JPEG
    let prev_path = derive_preview_path(&cfg.previews_dir, &first_sha_hex);
    let prev_t0 = Instant::now();
    let prev_size = generate_preview_jpeg(
        first_canon_path.as_ref().unwrap(),
        &prev_path,
        "image/jpeg",
    )
    .unwrap();
    let cold_preview_ms = prev_t0.elapsed().as_secs_f64() * 1000.0;

    // 4. Seed 10,000 synthetic metadata receipts for DB scale benchmarks
    let mut tx = state.db.pool().begin().await.unwrap();
    let img_ids: Vec<(String, String)> = (0..250)
        .map(|i| {
            let mut sha = [0u8; 32];
            sha[0..4].copy_from_slice(&(i as u32).to_be_bytes());
            let hex = encode_sha256_lowercase_hex(&sha);
            let key = derive_storage_key(&hex);
            let id = Uuid::new_v4().hyphenated().to_string();
            (id, key)
        })
        .collect();

    // Reuse one valid physical object path check only in SQL bench DB before testing startup
    for (idx, (img_id, _key)) in img_ids.iter().enumerate() {
        let mut sha = [0u8; 32];
        sha[0..4].copy_from_slice(&((idx + 100) as u32).to_be_bytes());
        let hex = encode_sha256_lowercase_hex(&sha);
        let obj_key = derive_storage_key(&hex);
        sqlx::query(
            "INSERT INTO images (
                id, sha256, storage_key, size_bytes, mime_type, width, height,
                stored_ms, integrity, verified_ms
            ) VALUES (?1, ?2, ?3, 1024, 'image/jpeg', 64, 48, ?4, 'verified', ?4)",
        )
        .bind(img_id)
        .bind(sha.as_slice())
        .bind(obj_key)
        .bind(now)
        .execute(&mut *tx)
        .await
        .unwrap();
    }

    for r in 0..10_000usize {
        let (ref img_id, _) = img_ids[r % img_ids.len()];
        let folder = match r % 4 {
            0 => Some("DCIM/Camera"),
            1 => Some("Pictures/Screenshots"),
            2 => Some("Download"),
            _ => None,
        };
        let filename = format!("IMG_{r:05}.jpg");
        sqlx::query(
            "INSERT INTO device_images (
                id, device_id, image_id, source_key, filename, folder, captured_ms,
                backed_up_ms, backup_status
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'complete')",
        )
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind(&dev_id)
        .bind(img_id)
        .bind(Uuid::new_v4().hyphenated().to_string())
        .bind(filename)
        .bind(folder)
        .bind(now + r as i64)
        .bind(now + r as i64)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();

    // 5. Capture EXPLAIN QUERY PLAN for indexed gallery read and folder+device query
    let eqp_rows = sqlx::query(
        "EXPLAIN QUERY PLAN
         SELECT di.id, di.image_id, di.device_id, di.filename, di.folder,
                di.captured_ms, di.backed_up_ms, i.mime_type, i.width, i.height, i.size_bytes
         FROM device_images di
         JOIN images i ON i.id = di.image_id
         WHERE i.integrity = 'verified' AND di.device_id = ?1
         ORDER BY di.backed_up_ms DESC, di.id DESC
         LIMIT 41",
    )
    .bind(&dev_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap();
    let explain_device_plan: Vec<String> = eqp_rows
        .into_iter()
        .map(|r| r.get::<String, _>("detail"))
        .collect();

    let eqp_folder = sqlx::query(
        "EXPLAIN QUERY PLAN
         SELECT di.id, di.image_id
         FROM device_images di
         JOIN images i ON i.id = di.image_id
         WHERE i.integrity = 'verified' AND di.folder = 'DCIM/Camera'
         ORDER BY di.backed_up_ms DESC, di.id DESC
         LIMIT 41",
    )
    .fetch_all(state.db.pool())
    .await
    .unwrap();
    let explain_folder_plan: Vec<String> = eqp_folder
        .into_iter()
        .map(|r| r.get::<String, _>("detail"))
        .collect();

    // 6. Measure 500 warm mixed gallery queries (10,000+ receipts)
    let mut mixed_ms = Vec::with_capacity(500);
    for i in 0..500usize {
        let filter = match i % 4 {
            0 => GalleryFilter::default(),
            1 => GalleryFilter {
                device_id: Some(dev_id.clone()),
                ..Default::default()
            },
            2 => GalleryFilter {
                folder: Some("DCIM/Camera".to_string()),
                ..Default::default()
            },
            _ => GalleryFilter {
                device_id: Some(dev_id.clone()),
                from_ms: Some(now),
                to_ms: Some(now + 5000),
                ..Default::default()
            },
        };
        let q_start = Instant::now();
        let _ = state.db.query_gallery(&filter, 40, None).await.unwrap();
        mixed_ms.push(q_start.elapsed().as_secs_f64() * 1000.0);
    }
    mixed_ms.sort_by(|a, b| a.total_cmp(b));

    // Measure 100 warm literal LIKE filename search queries
    let mut search_ms = Vec::with_capacity(100);
    for i in 0..100usize {
        let filter = GalleryFilter {
            q_ascii_lower: Some(format!("img_{:02}", i % 99)),
            ..Default::default()
        };
        let q_start = Instant::now();
        let _ = state.db.query_gallery(&filter, 40, None).await.unwrap();
        search_ms.push(q_start.elapsed().as_secs_f64() * 1000.0);
    }
    search_ms.sort_by(|a, b| a.total_cmp(b));

    // Delete placeholder virtual image rows before export/restore benchmark so physical objects match 1:1
    sqlx::query("DELETE FROM device_images WHERE image_id NOT IN (SELECT id FROM images WHERE size_bytes > 1024)")
        .execute(state.db.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM images WHERE size_bytes = 1024")
        .execute(state.db.pool())
        .await
        .unwrap();

    // 7. Benchmark full SHA-256 scrub, export recovery set, and isolated restore
    let scrub_t0 = Instant::now();
    let scrub_rep = scrub_storage(&state.db, &cfg.objects_dir, &state.admission)
        .await
        .unwrap();
    let scrub_ms = scrub_t0.elapsed().as_secs_f64() * 1000.0;

    let export_dir = dir.path().join("bench-export");
    let exp_t0 = Instant::now();
    let exp_summary = export_recovery_set(&cfg, &state.db, &export_dir)
        .await
        .unwrap();
    let export_ms = exp_t0.elapsed().as_secs_f64() * 1000.0;

    drop(state);

    let restore_dir = dir.path().join("bench-restore");
    let rst_t0 = Instant::now();
    let rst_summary = restore_from_recovery_set(&export_dir, &restore_dir, RestoreOptions::default())
        .await
        .unwrap();
    let restore_ms = rst_t0.elapsed().as_secs_f64() * 1000.0;

    let report = json!({
        "sqlite_version": sqlite_ver,
        "clean_startup_ms": clean_startup_ms,
        "synthetic_ingest": {
            "files": 12,
            "dimensions": "1920x1080 JPEG",
            "total_bytes": total_ingested_bytes,
            "elapsed_secs": ingest_secs,
            "throughput_mib_per_s": ingest_mib_per_s,
        },
        "cold_preview_1080p_ms": cold_preview_ms,
        "preview_bytes": prev_size,
        "db_10012_receipts": {
            "explain_device_plan": explain_device_plan,
            "explain_folder_plan": explain_folder_plan,
            "warm_mixed_p50_ms": percentile_ms(&mixed_ms, 0.50),
            "warm_mixed_p95_ms": percentile_ms(&mixed_ms, 0.95),
            "literal_like_p50_ms": percentile_ms(&search_ms, 0.50),
            "literal_like_p95_ms": percentile_ms(&search_ms, 0.95),
        },
        "recovery_and_scrub": {
            "scrub_images": scrub_rep.checked_images,
            "scrub_ms": scrub_ms,
            "export_objects": exp_summary.object_count,
            "export_ms": export_ms,
            "restored_images": rst_summary.restored_images,
            "restore_ms": restore_ms,
        }
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
}
