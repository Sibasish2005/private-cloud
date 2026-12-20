use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use image::codecs::jpeg::{JpegDecoder, JpegEncoder};
use image::codecs::png::PngDecoder;
use image::codecs::webp::WebPDecoder;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, Limits};
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::warn;
use uuid::Uuid;

use crate::db::Database;
use crate::error::ApiError;
use crate::models::{encode_sha256_lowercase_hex, parse_sha256_lowercase_hex, SettingsDto};

pub const MAX_PREVIEW_EDGE_PX: u32 = 384;
pub const MAX_PREVIEW_BYTES: usize = 256 * 1024;
pub const MAX_DECODER_PIXELS: u64 = 64_000_000;
pub const MAX_DECODER_DIM_PX: u32 = 16_384;
pub const MAX_DECODER_ALLOC_BYTES: u64 = 96 * 1024 * 1024;
pub const MAX_STAGING_PLUS_PREVIEW_BYTES: i64 = 2_000_000_000;
pub const MAX_CONCURRENT_METADATA_REQUESTS: usize = 16;
pub const MAX_JPEG_MARKERS: usize = 8192;
pub const MAX_APP1_INSPECT_BYTES: usize = 256 * 1024;
pub const DB_FS_SAFETY_MARGIN_BYTES: i64 = 16_777_216;

pub fn spawn_decoder<T: Send + 'static>(
    permit: tokio::sync::OwnedSemaphorePermit,
    decode: impl FnOnce() -> T + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        decode()
    })
}
const STREAM_BUF_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedImage {
    pub mime_type: &'static str,
    pub width: u32,
    pub height: u32,
    pub sha256: [u8; 32],
    pub sha256_hex: String,
    pub size_bytes: i64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReconcileReport {
    pub removed_staging: usize,
    pub removed_orphan_objects: usize,
    pub integrity_incidents: usize,
}

#[derive(Debug, Default)]
pub struct ReservationState {
    pub outstanding_original_bytes: i64,
    pub unwritten_reserved_bytes: i64,
    pub staging_bytes: i64,
    pub preview_bytes: i64,
}

pub struct AdmissionManager {
    ingest_sem: Arc<Semaphore>,
    decoder_sem: Arc<Semaphore>,
    read_sem: Arc<Semaphore>,
    metadata_sem: Arc<Semaphore>,
    pub integrity_hold: AtomicBool,
    state: Arc<Mutex<ReservationState>>,
    fs_space_cache: Mutex<Option<(Instant, u64, u64)>>,
}

pub struct ReservationGuard {
    state: Arc<Mutex<ReservationState>>,
    reserved_original: i64,
    unwritten: i64,
    staged: i64,
    released: bool,
}

impl ReservationGuard {
    pub fn record_staged_bytes(&mut self, written: i64) {
        if self.released || written <= 0 {
            return;
        }
        let delta = written.min(self.unwritten);
        self.unwritten -= delta;
        self.staged += delta;
        if let Ok(mut guard) = self.state.lock() {
            guard.unwritten_reserved_bytes = (guard.unwritten_reserved_bytes - delta).max(0);
            guard.staging_bytes += delta;
        }
    }

    pub fn mark_published_committed(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        if let Ok(mut guard) = self.state.lock() {
            guard.outstanding_original_bytes =
                (guard.outstanding_original_bytes - self.reserved_original).max(0);
            guard.unwritten_reserved_bytes =
                (guard.unwritten_reserved_bytes - self.unwritten).max(0);
            guard.staging_bytes = (guard.staging_bytes - self.staged).max(0);
        }
    }
}

impl Drop for ReservationGuard {
    fn drop(&mut self) {
        if !self.released {
            if let Ok(mut guard) = self.state.lock() {
                guard.outstanding_original_bytes =
                    (guard.outstanding_original_bytes - self.reserved_original).max(0);
                guard.unwritten_reserved_bytes =
                    (guard.unwritten_reserved_bytes - self.unwritten).max(0);
                guard.staging_bytes = (guard.staging_bytes - self.staged).max(0);
            }
        }
    }
}

impl AdmissionManager {
    pub fn new(initial_preview_bytes: i64) -> Self {
        Self {
            ingest_sem: Arc::new(Semaphore::new(1)),
            decoder_sem: Arc::new(Semaphore::new(1)),
            read_sem: Arc::new(Semaphore::new(2)),
            metadata_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_METADATA_REQUESTS)),
            integrity_hold: AtomicBool::new(false),
            state: Arc::new(Mutex::new(ReservationState {
                preview_bytes: initial_preview_bytes.max(0),
                ..Default::default()
            })),
            fs_space_cache: Mutex::new(None),
        }
    }

    pub fn cached_fs_space(&self, path: &Path) -> Result<(u64, u64), ApiError> {
        let now = Instant::now();
        if let Ok(guard) = self.fs_space_cache.lock() {
            if let Some((at, total, avail)) = *guard {
                if now.duration_since(at) < Duration::from_secs(5) {
                    return Ok((total, avail));
                }
            }
        }
        let total = fs2::total_space(path).map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(5),
        })?;
        let avail = fs2::available_space(path).map_err(|_| ApiError::Unavailable {
            retry_after_secs: Some(5),
        })?;
        if let Ok(mut guard) = self.fs_space_cache.lock() {
            *guard = Some((now, total, avail));
        }
        Ok((total, avail))
    }

    pub fn invalidate_fs_cache(&self) {
        if let Ok(mut guard) = self.fs_space_cache.lock() {
            *guard = None;
        }
    }

    pub fn try_acquire_ingest(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        self.ingest_sem
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError::Busy {
                retry_after_secs: 5,
            })
    }

    pub fn try_acquire_decoder(&self) -> Option<OwnedSemaphorePermit> {
        self.decoder_sem.clone().try_acquire_owned().ok()
    }

    pub async fn acquire_decoder(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        self.decoder_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ApiError::Internal)
    }

    pub fn try_acquire_read(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        self.read_sem
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError::Busy {
                retry_after_secs: 2,
            })
    }

    pub fn try_acquire_metadata(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        self.metadata_sem
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError::Busy {
                retry_after_secs: 2,
            })
    }

    pub fn snapshot(&self) -> (i64, i64, i64, i64) {
        let g = self.state.lock().expect("reservation lock");
        (
            g.outstanding_original_bytes,
            g.unwritten_reserved_bytes,
            g.staging_bytes,
            g.preview_bytes,
        )
    }

    pub fn adjust_preview_bytes(&self, delta: i64) {
        if let Ok(mut g) = self.state.lock() {
            g.preview_bytes = (g.preview_bytes + delta).max(0);
        }
    }

    pub fn reserve_for_upload(
        &self,
        size_bytes: i64,
        settings: &SettingsDto,
        used_original_bytes: i64,
        avail_fs_bytes: u64,
        previews_dir: &Path,
    ) -> Result<ReservationGuard, ApiError> {
        if self.integrity_hold.load(Ordering::Acquire) {
            return Err(ApiError::IntegrityHold);
        }
        if !settings.accepting {
            return Err(ApiError::IntakePaused("backup intake is paused by owner"));
        }
        if size_bytes <= 0 {
            return Err(ApiError::InvalidFields("size_bytes must be positive"));
        }
        if size_bytes > settings.max_file_bytes {
            return Err(ApiError::PayloadTooLarge);
        }

        let mut guard = self.state.lock().map_err(|_| ApiError::Internal)?;

        if used_original_bytes
            .saturating_add(guard.outstanding_original_bytes)
            .saturating_add(size_bytes)
            > settings.quota_bytes
        {
            return Err(ApiError::QuotaExceeded);
        }

        let staging_plus_preview_needed = guard
            .staging_bytes
            .saturating_add(guard.preview_bytes)
            .saturating_add(size_bytes)
            .saturating_sub(MAX_STAGING_PLUS_PREVIEW_BYTES);
        if staging_plus_preview_needed > 0 {
            let reclaimed =
                evict_previews_to_fit(previews_dir, staging_plus_preview_needed, guard.preview_bytes);
            guard.preview_bytes = (guard.preview_bytes - reclaimed).max(0);
            if guard
                .staging_bytes
                .saturating_add(guard.preview_bytes)
                .saturating_add(size_bytes)
                > MAX_STAGING_PLUS_PREVIEW_BYTES
            {
                return Err(ApiError::DiskLow);
            }
        }

        let mut avail_i64 = i64::try_from(avail_fs_bytes).unwrap_or(i64::MAX);
        let needed_for_reserve = settings
            .reserve_bytes
            .saturating_add(DB_FS_SAFETY_MARGIN_BYTES)
            .saturating_add(guard.unwritten_reserved_bytes)
            .saturating_add(size_bytes)
            .saturating_sub(avail_i64);
        if needed_for_reserve > 0 {
            let reclaimed =
                evict_previews_to_fit(previews_dir, needed_for_reserve, guard.preview_bytes);
            guard.preview_bytes = (guard.preview_bytes - reclaimed).max(0);
            avail_i64 = avail_i64.saturating_add(reclaimed);
            let remaining_after = avail_i64
                .saturating_sub(guard.unwritten_reserved_bytes)
                .saturating_sub(size_bytes)
                .saturating_sub(DB_FS_SAFETY_MARGIN_BYTES);
            if remaining_after < settings.reserve_bytes {
                return Err(ApiError::DiskLow);
            }
        }

        guard.outstanding_original_bytes += size_bytes;
        guard.unwritten_reserved_bytes += size_bytes;

        Ok(ReservationGuard {
            state: Arc::clone(&self.state),
            reserved_original: size_bytes,
            unwritten: size_bytes,
            staged: 0,
            released: false,
        })
    }

    pub fn ensure_preview_budget(
        &self,
        estimated_bytes: i64,
        settings: &SettingsDto,
        avail_fs_bytes: u64,
        previews_dir: &Path,
    ) -> Result<(), ApiError> {
        let mut guard = self.state.lock().map_err(|_| ApiError::Internal)?;
        let over_cap = guard
            .staging_bytes
            .saturating_add(guard.preview_bytes)
            .saturating_add(estimated_bytes)
            .saturating_sub(MAX_STAGING_PLUS_PREVIEW_BYTES);
        if over_cap > 0 {
            let reclaimed = evict_previews_to_fit(previews_dir, over_cap, guard.preview_bytes);
            guard.preview_bytes = (guard.preview_bytes - reclaimed).max(0);
            if guard
                .staging_bytes
                .saturating_add(guard.preview_bytes)
                .saturating_add(estimated_bytes)
                > MAX_STAGING_PLUS_PREVIEW_BYTES
            {
                return Err(ApiError::DiskLow);
            }
        }

        let avail_i64 = i64::try_from(avail_fs_bytes).unwrap_or(i64::MAX);
        let remaining = avail_i64
            .saturating_sub(guard.unwritten_reserved_bytes)
            .saturating_sub(estimated_bytes)
            .saturating_sub(DB_FS_SAFETY_MARGIN_BYTES);
        if remaining < settings.reserve_bytes {
            return Err(ApiError::DiskLow);
        }
        Ok(())
    }
}

pub fn derive_storage_key(sha256_hex: &str) -> String {
    format!(
        "objects/{}/{}/{}",
        &sha256_hex[0..2],
        &sha256_hex[2..4],
        sha256_hex
    )
}

pub fn derive_preview_path(previews_dir: &Path, sha256_hex: &str) -> PathBuf {
    previews_dir
        .join(&sha256_hex[0..2])
        .join(&sha256_hex[2..4])
        .join(format!("{sha256_hex}.jpg"))
}

pub fn map_io_storage_error(err: &std::io::Error) -> ApiError {
    if err.kind() == std::io::ErrorKind::StorageFull {
        return ApiError::DiskLow;
    }
    if let Some(code) = err.raw_os_error() {
        // ENOSPC = 28 (Linux), EDQUOT = 122 (Linux), EROFS = 30 (Linux)
        // ERROR_DISK_FULL = 112 (Windows), ERROR_HANDLE_DISK_FULL = 39 (Windows)
        if matches!(code, 28 | 122 | 30 | 112 | 39) {
            return ApiError::DiskLow;
        }
    }
    ApiError::Internal
}

pub fn create_staging_file(staging_dir: &Path) -> Result<(PathBuf, File), ApiError> {
    let name = format!("stage-{}.tmp", Uuid::new_v4().hyphenated());
    let path = staging_dir.join(name);
    let file = create_exclusive_private_file(&path).map_err(|e| map_io_storage_error(&e))?;
    Ok((path, file))
}

#[cfg(unix)]
fn create_exclusive_private_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_exclusive_private_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(path)
}

#[cfg(unix)]
pub fn create_private_dir_all_pub(path: &Path) -> std::io::Result<()> {
    create_private_dir_all(path)
}

#[cfg(not(unix))]
pub fn create_private_dir_all_pub(path: &Path) -> std::io::Result<()> {
    create_private_dir_all(path)
}

#[cfg(unix)]
fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

#[cfg(not(unix))]
fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)
}

#[cfg(unix)]
fn sync_dir(path: &Path) {
    if let Ok(dir) = File::open(path) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_path: &Path) {}

pub fn validate_staged_image(
    path: &Path,
    expected_mime: &str,
    expected_size: i64,
    expected_sha256: &[u8; 32],
) -> Result<ValidatedImage, ApiError> {
    let meta = fs::symlink_metadata(path).map_err(|_| ApiError::Internal)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ApiError::Internal);
    }
    let file_len_u64 = meta.len();
    let actual_len =
        i64::try_from(file_len_u64).map_err(|_| ApiError::InvalidImage("size overflow"))?;
    if actual_len != expected_size {
        return Err(ApiError::DigestMismatch);
    }

    let (computed_sha, sniffed_mime) = stream_hash_and_sniff(path)?;
    if &computed_sha != expected_sha256 {
        return Err(ApiError::DigestMismatch);
    }
    if sniffed_mime != expected_mime {
        return Err(ApiError::UnsupportedFormat(
            "file container does not match claimed mime_type",
        ));
    }

    let struct_file = File::open(path).map_err(|_| ApiError::Internal)?;
    let mut struct_reader = BufReader::with_capacity(STREAM_BUF_SIZE, struct_file);
    match sniffed_mime {
        "image/jpeg" => validate_jpeg_reader(&mut struct_reader, file_len_u64)?,
        "image/png" => validate_png_reader(&mut struct_reader, file_len_u64)?,
        "image/webp" => validate_webp_reader(&mut struct_reader, file_len_u64)?,
        _ => return Err(ApiError::UnsupportedFormat("unsupported image format")),
    }

    let decode_file = File::open(path).map_err(|_| ApiError::Internal)?;
    let decode_reader = BufReader::with_capacity(STREAM_BUF_SIZE, decode_file);
    let (width, height) = decode_and_verify_pixels(decode_reader, sniffed_mime)?;
    let sha256_hex = encode_sha256_lowercase_hex(&computed_sha);

    Ok(ValidatedImage {
        mime_type: sniffed_mime,
        width,
        height,
        sha256: computed_sha,
        sha256_hex,
        size_bytes: actual_len,
    })
}

fn stream_hash_and_sniff(path: &Path) -> Result<([u8; 32], &'static str), ApiError> {
    let mut file = File::open(path).map_err(|_| ApiError::Internal)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; STREAM_BUF_SIZE];
    let mut magic = [0u8; 12];
    let mut magic_len = 0usize;

    loop {
        let n = file.read(&mut buf).map_err(|_| ApiError::Internal)?;
        if n == 0 {
            break;
        }
        if magic_len < magic.len() {
            let take = (magic.len() - magic_len).min(n);
            magic[magic_len..magic_len + take].copy_from_slice(&buf[..take]);
            magic_len += take;
        }
        hasher.update(&buf[..n]);
    }

    let computed_sha: [u8; 32] = hasher.finalize().into();
    let mime = sniff_image_mime(&magic[..magic_len])?;
    Ok((computed_sha, mime))
}

fn sniff_image_mime(bytes: &[u8]) -> Result<&'static str, ApiError> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Ok("image/jpeg")
    } else if bytes.len() >= 8 && bytes[..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        Ok("image/png")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Ok("image/webp")
    } else {
        Err(ApiError::UnsupportedFormat(
            "only baseline JPEG, PNG, and still WebP images are supported",
        ))
    }
}

fn read_u8_tracked<R: Read>(reader: &mut R, pos: &mut u64) -> Option<u8> {
    let mut b = [0u8; 1];
    match reader.read_exact(&mut b) {
        Ok(()) => {
            *pos += 1;
            Some(b[0])
        }
        Err(_) => None,
    }
}

fn read_exact_tracked<R: Read, const N: usize>(
    reader: &mut R,
    pos: &mut u64,
) -> Option<[u8; N]> {
    let mut buf = [0u8; N];
    match reader.read_exact(&mut buf) {
        Ok(()) => {
            *pos += N as u64;
            Some(buf)
        }
        Err(_) => None,
    }
}

fn validate_jpeg_reader<R: Read + Seek>(reader: &mut R, file_len: u64) -> Result<(), ApiError> {
    reader
        .seek(SeekFrom::Start(2))
        .map_err(|_| ApiError::InvalidImage("failed to seek JPEG stream"))?;
    let mut pos = 2u64;
    let mut marker_count = 0usize;
    let mut pending_marker: Option<u8> = None;

    while pos < file_len || pending_marker.is_some() {
        marker_count += 1;
        if marker_count > MAX_JPEG_MARKERS {
            return Err(ApiError::InvalidImage("excessive JPEG marker count"));
        }

        let marker = if let Some(m) = pending_marker.take() {
            m
        } else {
            let mut b = loop {
                match read_u8_tracked(reader, &mut pos) {
                    Some(0xFF) => break 0xFF,
                    Some(_) => continue,
                    None => return Err(ApiError::InvalidImage("missing JPEG EOI marker")),
                }
            };
            while b == 0xFF {
                b = read_u8_tracked(reader, &mut pos)
                    .ok_or(ApiError::InvalidImage("truncated JPEG marker stream"))?;
            }
            b
        };

        if marker == 0xD8 {
            return Err(ApiError::InvalidImage("unexpected JPEG SOI marker"));
        }
        if marker == 0xD9 {
            if pos != file_len {
                return Err(ApiError::UnsupportedFormat(
                    "JPEG with trailing payload or motion-photo container is unsupported",
                ));
            }
            return Ok(());
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }

        let len_bytes: [u8; 2] = read_exact_tracked(reader, &mut pos)
            .ok_or(ApiError::InvalidImage("truncated JPEG segment length"))?;
        let seg_len = u16::from_be_bytes(len_bytes) as u64;
        if seg_len < 2 || pos + (seg_len - 2) > file_len {
            return Err(ApiError::InvalidImage("invalid or truncated JPEG segment"));
        }
        let payload_len = seg_len - 2;

        if marker == 0xE1 && payload_len > 0 {
            let inspect_len = usize::try_from(payload_len.min(MAX_APP1_INSPECT_BYTES as u64))
                .unwrap_or(MAX_APP1_INSPECT_BYTES);
            let mut seg = vec![0u8; inspect_len];
            reader
                .read_exact(&mut seg)
                .map_err(|_| ApiError::InvalidImage("truncated JPEG APP1 segment"))?;
            pos += inspect_len as u64;
            if contains_motion_photo_xmp(&seg) {
                return Err(ApiError::UnsupportedFormat(
                    "motion-photo containers are unsupported",
                ));
            }
            let remaining = payload_len - inspect_len as u64;
            if remaining > 0 {
                let skip = i64::try_from(remaining)
                    .map_err(|_| ApiError::InvalidImage("JPEG segment overflow"))?;
                reader
                    .seek(SeekFrom::Current(skip))
                    .map_err(|_| ApiError::InvalidImage("truncated JPEG segment"))?;
                pos += remaining;
            }
        } else if payload_len > 0 {
            let skip = i64::try_from(payload_len)
                .map_err(|_| ApiError::InvalidImage("JPEG segment overflow"))?;
            reader
                .seek(SeekFrom::Current(skip))
                .map_err(|_| ApiError::InvalidImage("truncated JPEG segment"))?;
            pos += payload_len;
        }

        if marker == 0xDA {
            loop {
                let mut byte = read_u8_tracked(reader, &mut pos)
                    .ok_or(ApiError::InvalidImage("truncated JPEG scan before EOI"))?;
                while byte != 0xFF {
                    byte = read_u8_tracked(reader, &mut pos)
                        .ok_or(ApiError::InvalidImage("truncated JPEG scan before EOI"))?;
                }
                let mut next = read_u8_tracked(reader, &mut pos)
                    .ok_or(ApiError::InvalidImage("truncated JPEG scan marker"))?;
                while next == 0xFF {
                    next = read_u8_tracked(reader, &mut pos)
                        .ok_or(ApiError::InvalidImage("truncated JPEG scan marker"))?;
                }
                if next == 0x00 || (0xD0..=0xD7).contains(&next) {
                    continue;
                }
                if next == 0xD9 {
                    if pos != file_len {
                        return Err(ApiError::UnsupportedFormat(
                            "JPEG with trailing payload or motion-photo container is unsupported",
                        ));
                    }
                    return Ok(());
                }
                pending_marker = Some(next);
                break;
            }
        }
    }

    Err(ApiError::InvalidImage("missing JPEG EOI marker"))
}

fn contains_motion_photo_xmp(seg: &[u8]) -> bool {
    let s = String::from_utf8_lossy(seg);
    s.contains("GCamera:MotionPhoto=\"1\"")
        || s.contains("GCamera:MotionPhoto>1<")
        || s.contains("GCamera:MicroVideo=\"1\"")
}

fn validate_png_reader<R: Read + Seek>(reader: &mut R, file_len: u64) -> Result<(), ApiError> {
    reader
        .seek(SeekFrom::Start(8))
        .map_err(|_| ApiError::InvalidImage("truncated PNG header"))?;
    let mut pos = 8u64;
    let mut saw_ihdr = false;
    let mut saw_idat = false;

    while pos + 12 <= file_len {
        let hdr: [u8; 8] = read_exact_tracked(reader, &mut pos)
            .ok_or(ApiError::InvalidImage("truncated PNG chunk header"))?;
        let chunk_len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let Some(chunk_end) = pos.checked_add(chunk_len).and_then(|v| v.checked_add(4)) else {
            return Err(ApiError::InvalidImage("PNG chunk length overflow"));
        };
        if chunk_end > file_len {
            return Err(ApiError::InvalidImage("truncated PNG chunk"));
        }

        if !saw_ihdr {
            if &kind != b"IHDR" || chunk_len != 13 {
                return Err(ApiError::InvalidImage("PNG must start with valid IHDR"));
            }
            saw_ihdr = true;
        } else if &kind == b"IHDR" {
            return Err(ApiError::InvalidImage("duplicate PNG IHDR chunk"));
        } else if &kind == b"acTL" {
            return Err(ApiError::UnsupportedFormat(
                "animated PNG is unsupported",
            ));
        } else if &kind == b"IDAT" {
            saw_idat = true;
        } else if &kind == b"IEND" {
            if chunk_len != 0 || !saw_idat {
                return Err(ApiError::InvalidImage("invalid PNG IEND chunk"));
            }
            if chunk_end != file_len {
                return Err(ApiError::UnsupportedFormat(
                    "PNG with trailing payload is unsupported",
                ));
            }
            return Ok(());
        }

        let skip = i64::try_from(chunk_len + 4)
            .map_err(|_| ApiError::InvalidImage("PNG chunk seek overflow"))?;
        reader
            .seek(SeekFrom::Current(skip))
            .map_err(|_| ApiError::InvalidImage("truncated PNG chunk body"))?;
        pos = chunk_end;
    }

    Err(ApiError::InvalidImage("truncated PNG stream"))
}

fn validate_webp_reader<R: Read + Seek>(reader: &mut R, file_len: u64) -> Result<(), ApiError> {
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|_| ApiError::InvalidImage("truncated WebP header"))?;
    let mut pos = 0u64;
    let header: [u8; 12] = read_exact_tracked(reader, &mut pos)
        .ok_or(ApiError::InvalidImage("truncated WebP RIFF header"))?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WEBP" {
        return Err(ApiError::InvalidImage("invalid WebP RIFF header"));
    }
    let riff_size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as u64;
    if riff_size.checked_add(8) != Some(file_len) {
        return Err(ApiError::InvalidImage(
            "WebP RIFF size mismatch or trailing bytes",
        ));
    }

    let mut image_chunks = 0u32;
    while pos + 8 <= file_len {
        let hdr: [u8; 8] = read_exact_tracked(reader, &mut pos)
            .ok_or(ApiError::InvalidImage("truncated WebP chunk header"))?;
        let fourcc = [hdr[0], hdr[1], hdr[2], hdr[3]];
        let chunk_size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
        let padded = chunk_size.saturating_add(chunk_size & 1);
        let Some(next) = pos.checked_add(padded) else {
            return Err(ApiError::InvalidImage("WebP chunk overflow"));
        };
        if next > file_len {
            return Err(ApiError::InvalidImage("truncated WebP chunk"));
        }

        if &fourcc == b"ANIM" || &fourcc == b"ANMF" {
            return Err(ApiError::UnsupportedFormat(
                "animated WebP is unsupported",
            ));
        } else if &fourcc == b"VP8X" {
            if chunk_size < 10 {
                return Err(ApiError::InvalidImage("invalid WebP VP8X header"));
            }
            let flags = read_u8_tracked(reader, &mut pos)
                .ok_or(ApiError::InvalidImage("truncated WebP VP8X flags"))?;
            if (flags & 0x02) != 0 {
                return Err(ApiError::UnsupportedFormat(
                    "animated WebP is unsupported",
                ));
            }
            let remaining = i64::try_from(padded - 1)
                .map_err(|_| ApiError::InvalidImage("WebP chunk overflow"))?;
            reader
                .seek(SeekFrom::Current(remaining))
                .map_err(|_| ApiError::InvalidImage("truncated WebP VP8X chunk"))?;
            pos = next;
            continue;
        } else if matches!(&fourcc, b"VP8 " | b"VP8L") {
            image_chunks += 1;
            if image_chunks > 1 {
                return Err(ApiError::UnsupportedFormat(
                    "multi-frame WebP is unsupported",
                ));
            }
        }

        let skip = i64::try_from(padded)
            .map_err(|_| ApiError::InvalidImage("WebP chunk seek overflow"))?;
        reader
            .seek(SeekFrom::Current(skip))
            .map_err(|_| ApiError::InvalidImage("truncated WebP chunk payload"))?;
        pos = next;
    }

    if image_chunks != 1 || pos != file_len {
        return Err(ApiError::InvalidImage("invalid WebP frame structure"));
    }
    Ok(())
}

fn check_dimensions_and_budget(w: u32, h: u32, total_bytes: u64) -> Result<(), ApiError> {
    if w == 0 || h == 0 || w > MAX_DECODER_DIM_PX || h > MAX_DECODER_DIM_PX {
        return Err(ApiError::InvalidImage("image dimensions out of bounds"));
    }
    if u64::from(w).saturating_mul(u64::from(h)) > MAX_DECODER_PIXELS {
        return Err(ApiError::InvalidImage("image exceeds 64 megapixel limit"));
    }
    if total_bytes > MAX_DECODER_ALLOC_BYTES {
        return Err(ApiError::InvalidImage(
            "image decoded frame exceeds 96 MiB decoder memory budget",
        ));
    }
    Ok(())
}

fn make_decoder_limits() -> Limits {
    let mut limits = Limits::no_limits();
    limits.max_image_width = Some(MAX_DECODER_DIM_PX);
    limits.max_image_height = Some(MAX_DECODER_DIM_PX);
    limits.max_alloc = Some(MAX_DECODER_ALLOC_BYTES);
    limits
}

fn decode_and_verify_pixels<R: std::io::BufRead + Seek>(
    reader: R,
    mime: &str,
) -> Result<(u32, u32), ApiError> {
    match mime {
        "image/jpeg" => {
            let mut dec = JpegDecoder::new(reader)
                .map_err(|_| ApiError::InvalidImage("invalid JPEG header"))?;
            let (w, h) = dec.dimensions();
            check_dimensions_and_budget(w, h, dec.total_bytes())?;
            dec.set_limits(make_decoder_limits())
                .map_err(|_| ApiError::InvalidImage("JPEG exceeds decoder limits"))?;
            DynamicImage::from_decoder(dec)
                .map_err(|_| ApiError::InvalidImage("corrupt JPEG image payload"))?;
            Ok((w, h))
        }
        "image/png" => {
            let dec = PngDecoder::with_limits(reader, make_decoder_limits())
                .map_err(|_| ApiError::InvalidImage("invalid PNG or exceeds limits"))?;
            let (w, h) = dec.dimensions();
            check_dimensions_and_budget(w, h, dec.total_bytes())?;
            DynamicImage::from_decoder(dec)
                .map_err(|_| ApiError::InvalidImage("corrupt PNG image payload"))?;
            Ok((w, h))
        }
        "image/webp" => {
            let mut dec = WebPDecoder::new(reader)
                .map_err(|_| ApiError::InvalidImage("invalid WebP header"))?;
            if dec.has_animation() {
                return Err(ApiError::UnsupportedFormat("animated WebP is unsupported"));
            }
            let (w, h) = dec.dimensions();
            check_dimensions_and_budget(w, h, dec.total_bytes())?;
            dec.set_limits(make_decoder_limits())
                .map_err(|_| ApiError::InvalidImage("WebP exceeds decoder limits"))?;
            DynamicImage::from_decoder(dec)
                .map_err(|_| ApiError::InvalidImage("corrupt WebP image payload"))?;
            Ok((w, h))
        }
        _ => Err(ApiError::UnsupportedFormat("unsupported format")),
    }
}

pub fn generate_preview_jpeg(
    original_path: &Path,
    preview_path: &Path,
    expected_mime: &str,
) -> Result<u64, ApiError> {
    let orig_meta = fs::symlink_metadata(original_path).map_err(|_| ApiError::IntegrityHold)?;
    if orig_meta.file_type().is_symlink() || !orig_meta.is_file() {
        return Err(ApiError::IntegrityHold);
    }
    let file = File::open(original_path).map_err(|_| ApiError::Unavailable {
        retry_after_secs: Some(2),
    })?;
    let reader = BufReader::with_capacity(STREAM_BUF_SIZE, file);

    let (mut img, orientation) = match expected_mime {
        "image/jpeg" => {
            let mut dec = JpegDecoder::new(reader)
                .map_err(|_| ApiError::InvalidImage("corrupt original JPEG"))?;
            let (w, h) = dec.dimensions();
            check_dimensions_and_budget(w, h, dec.total_bytes())?;
            dec.set_limits(make_decoder_limits())
                .map_err(|_| ApiError::InvalidImage("JPEG exceeds limits"))?;
            let orient = dec.orientation().unwrap_or(Orientation::NoTransforms);
            let img = DynamicImage::from_decoder(dec)
                .map_err(|_| ApiError::InvalidImage("corrupt original JPEG"))?;
            (img, orient)
        }
        "image/png" => {
            let mut dec = PngDecoder::with_limits(reader, make_decoder_limits())
                .map_err(|_| ApiError::InvalidImage("corrupt original PNG"))?;
            let (w, h) = dec.dimensions();
            check_dimensions_and_budget(w, h, dec.total_bytes())?;
            let orient = dec.orientation().unwrap_or(Orientation::NoTransforms);
            let img = DynamicImage::from_decoder(dec)
                .map_err(|_| ApiError::InvalidImage("corrupt original PNG"))?;
            (img, orient)
        }
        "image/webp" => {
            let mut dec = WebPDecoder::new(reader)
                .map_err(|_| ApiError::InvalidImage("corrupt original WebP"))?;
            if dec.has_animation() {
                return Err(ApiError::UnsupportedFormat("animated WebP is unsupported"));
            }
            let (w, h) = dec.dimensions();
            check_dimensions_and_budget(w, h, dec.total_bytes())?;
            dec.set_limits(make_decoder_limits())
                .map_err(|_| ApiError::InvalidImage("WebP exceeds limits"))?;
            let orient = dec.orientation().unwrap_or(Orientation::NoTransforms);
            let img = DynamicImage::from_decoder(dec)
                .map_err(|_| ApiError::InvalidImage("corrupt original WebP"))?;
            (img, orient)
        }
        _ => return Err(ApiError::UnsupportedFormat("unsupported original MIME")),
    };

    img.apply_orientation(orientation);
    let thumb = if img.width().max(img.height()) > MAX_PREVIEW_EDGE_PX {
        img.thumbnail(MAX_PREVIEW_EDGE_PX, MAX_PREVIEW_EDGE_PX)
    } else {
        img
    };
    let rgb = thumb.to_rgb8();

    let mut encoded = Vec::new();
    let mut succeeded = false;
    for quality in [82u8, 70, 56, 42, 30, 20] {
        encoded.clear();
        let mut encoder = JpegEncoder::new_with_quality(&mut encoded, quality);
        encoder
            .encode_image(&rgb)
            .map_err(|_| ApiError::Internal)?;
        if encoded.len() <= MAX_PREVIEW_BYTES {
            succeeded = true;
            break;
        }
    }
    if !succeeded {
        return Err(ApiError::Internal);
    }

    if let Some(parent) = preview_path.parent() {
        create_private_dir_all(parent).map_err(|e| map_io_storage_error(&e))?;
    }
    let tmp_path = preview_path.with_extension(format!("tmp-{}", Uuid::new_v4().hyphenated()));
    let mut tmp_file = create_exclusive_private_file(&tmp_path).map_err(|e| map_io_storage_error(&e))?;
    tmp_file
        .write_all(&encoded)
        .map_err(|e| map_io_storage_error(&e))?;
    tmp_file
        .sync_all()
        .map_err(|e| map_io_storage_error(&e))?;
    drop(tmp_file);

    fs::rename(&tmp_path, preview_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        map_io_storage_error(&e)
    })?;
    if let Some(parent) = preview_path.parent() {
        sync_dir(parent);
    }

    Ok(encoded.len() as u64)
}

pub fn hash_and_verify_file(
    path: &Path,
    expected_size: i64,
    expected_sha256: &[u8; 32],
) -> Result<(), ApiError> {
    let meta = fs::symlink_metadata(path).map_err(|_| ApiError::IntegrityHold)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ApiError::IntegrityHold);
    }
    if i64::try_from(meta.len()).ok() != Some(expected_size) {
        return Err(ApiError::IntegrityHold);
    }
    let file = File::open(path).map_err(|_| ApiError::IntegrityHold)?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; STREAM_BUF_SIZE];
    loop {
        let n = reader.read(&mut buf).map_err(|_| ApiError::IntegrityHold)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual: [u8; 32] = hasher.finalize().into();
    if &actual != expected_sha256 {
        return Err(ApiError::IntegrityHold);
    }
    Ok(())
}

pub fn publish_or_verify_existing(
    staging_path: &Path,
    objects_dir: &Path,
    sha256_hex: &str,
    expected_size: i64,
    expected_sha256: &[u8; 32],
) -> Result<(PathBuf, String, bool), ApiError> {
    let storage_key = derive_storage_key(sha256_hex);
    let shard1 = objects_dir.join(&sha256_hex[0..2]);
    let shard2 = shard1.join(&sha256_hex[2..4]);
    let canon_path = shard2.join(sha256_hex);

    if fs::symlink_metadata(&canon_path).is_ok() {
        let _ = fs::remove_file(staging_path);
        hash_and_verify_file(&canon_path, expected_size, expected_sha256)?;
        return Ok((canon_path, storage_key, false));
    }

    create_private_dir_all(&shard2).map_err(|e| map_io_storage_error(&e))?;
    let staged_file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(staging_path)
        .map_err(|e| map_io_storage_error(&e))?;
    staged_file
        .sync_all()
        .map_err(|e| map_io_storage_error(&e))?;
    drop(staged_file);

    match fs::hard_link(staging_path, &canon_path) {
        Ok(()) => {
            let _ = fs::remove_file(staging_path);
            sync_dir(&shard2);
            sync_dir(&shard1);
            sync_dir(objects_dir);
            Ok((canon_path, storage_key, true))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(staging_path);
            hash_and_verify_file(&canon_path, expected_size, expected_sha256)?;
            Ok((canon_path, storage_key, false))
        }
        #[cfg(not(unix))]
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Unsupported
            ) =>
        {
            publish_windows_noreplace_fallback(
                staging_path,
                &canon_path,
                &storage_key,
                expected_size,
                expected_sha256,
            )
        }
        Err(e) => {
            let _ = fs::remove_file(staging_path);
            Err(map_io_storage_error(&e))
        }
    }
}

#[cfg(not(unix))]
fn publish_windows_noreplace_fallback(
    staging_path: &Path,
    canon_path: &Path,
    storage_key: &str,
    expected_size: i64,
    expected_sha256: &[u8; 32],
) -> Result<(PathBuf, String, bool), ApiError> {
    let mut dst = match OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(canon_path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(staging_path);
            hash_and_verify_file(canon_path, expected_size, expected_sha256)?;
            return Ok((canon_path.to_path_buf(), storage_key.to_string(), false));
        }
        Err(e) => {
            let _ = fs::remove_file(staging_path);
            return Err(map_io_storage_error(&e));
        }
    };

    let copy_res = (|| -> std::io::Result<()> {
        let mut src = File::open(staging_path)?;
        std::io::copy(&mut src, &mut dst)?;
        dst.sync_all()?;
        Ok(())
    })();

    drop(dst);
    let _ = fs::remove_file(staging_path);

    if let Err(e) = copy_res {
        let _ = fs::remove_file(canon_path);
        return Err(map_io_storage_error(&e));
    }

    Ok((canon_path.to_path_buf(), storage_key.to_string(), true))
}

pub fn canonical_path_from_storage_key(
    objects_dir: &Path,
    storage_key: &str,
) -> Result<PathBuf, ApiError> {
    let rest = storage_key
        .strip_prefix("objects/")
        .ok_or(ApiError::IntegrityHold)?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() != 3 {
        return Err(ApiError::IntegrityHold);
    }
    let hex = parts[2];
    parse_sha256_lowercase_hex(hex).map_err(|_| ApiError::IntegrityHold)?;
    if parts[0] != &hex[0..2] || parts[1] != &hex[2..4] {
        return Err(ApiError::IntegrityHold);
    }
    Ok(objects_dir.join(parts[0]).join(parts[1]).join(parts[2]))
}

pub fn dir_regular_file_bytes(dir: &Path) -> Result<i64, ApiError> {
    let mut total: i64 = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let entries = match fs::read_dir(&cur) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(ApiError::Unavailable {
                    retry_after_secs: Some(5),
                })
            }
        };
        for entry in entries {
            let entry = entry.map_err(|_| ApiError::Unavailable {
                retry_after_secs: Some(5),
            })?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|_| ApiError::Unavailable {
                retry_after_secs: Some(5),
            })?;
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total = total.saturating_add(i64::try_from(meta.len()).unwrap_or(0));
            }
        }
    }
    Ok(total)
}

pub fn evict_previews_to_fit(
    previews_dir: &Path,
    needed_bytes: i64,
    _current_preview_bytes: i64,
) -> i64 {
    if needed_bytes <= 0 {
        return 0;
    }
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut stack = vec![previews_dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                files.push((mtime, meta.len(), path));
            }
        }
    }
    files.sort_by_key(|(t, _, _)| *t);

    let mut reclaimed: i64 = 0;
    for (_, len, path) in files {
        if reclaimed >= needed_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            reclaimed = reclaimed.saturating_add(i64::try_from(len).unwrap_or(0));
        }
    }
    reclaimed
}

pub async fn reconcile_on_startup(
    db: &Database,
    objects_dir: &Path,
    staging_dir: &Path,
    previews_dir: &Path,
    admission: &AdmissionManager,
) -> Result<ReconcileReport, ApiError> {
    let mut report = ReconcileReport::default();

    // 1. Remove leftover staging files
    if let Ok(entries) = fs::read_dir(staging_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if let Ok(meta) = fs::symlink_metadata(&p) {
                if !meta.file_type().is_symlink() && meta.is_file() && fs::remove_file(&p).is_ok() {
                    report.removed_staging += 1;
                }
            }
        }
    }

    // 2. Verify DB image records have matching non-symlink files with expected size
    let db_images = db.list_images_for_reconciliation().await?;
    for row in db_images {
        let expected_path = match canonical_path_from_storage_key(objects_dir, &row.storage_key) {
            Ok(p) => p,
            Err(_) => {
                let _ = db.mark_image_integrity(&row.id, "corrupt").await;
                report.integrity_incidents += 1;
                continue;
            }
        };
        match fs::symlink_metadata(&expected_path) {
            Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() => {
                if i64::try_from(meta.len()).ok() != Some(row.size_bytes) {
                    let _ = db.mark_image_integrity(&row.id, "corrupt").await;
                    report.integrity_incidents += 1;
                } else if row.integrity != "verified" {
                    report.integrity_incidents += 1;
                }
            }
            _ => {
                let _ = db.mark_image_integrity(&row.id, "missing").await;
                report.integrity_incidents += 1;
            }
        }
    }

    // 3. Reclaim confirmed unreferenced canonical objects (never delete unexpected files if DB has incidents)
    if report.integrity_incidents == 0 {
        let mut stack = vec![objects_dir.to_path_buf()];
        while let Some(cur) = stack.pop() {
            let Ok(entries) = fs::read_dir(&cur) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                let Ok(meta) = fs::symlink_metadata(&p) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    warn!(event = "reconcile_unexpected_symlink");
                    report.integrity_incidents += 1;
                    continue;
                }
                if meta.is_dir() {
                    stack.push(p);
                } else if meta.is_file() {
                    let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if let Ok(sha_bytes) = parse_sha256_lowercase_hex(name) {
                        let expected = objects_dir
                            .join(&name[0..2])
                            .join(&name[2..4])
                            .join(name);
                        if expected == p && !db.has_image_by_sha256(&sha_bytes).await? && fs::remove_file(&p).is_ok() {
                            report.removed_orphan_objects += 1;
                        }
                    }
                }
            }
        }
    }

    if report.integrity_incidents > 0 {
        admission.integrity_hold.store(true, Ordering::Release);
        warn!(
            event = "reconcile_integrity_hold",
            incidents = report.integrity_incidents
        );
    }

    let preview_bytes = dir_regular_file_bytes(previews_dir)?;
    let (_, _, _, cur_prev) = admission.snapshot();
    admission.adjust_preview_bytes(preview_bytes - cur_prev);

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn decoder_permit_survives_the_waiters_timeout() {
        let admission = AdmissionManager::new(0);
        let permit = admission.try_acquire_decoder().unwrap();
        let (started, running) = tokio::sync::oneshot::channel();
        let (finish, hold) = std::sync::mpsc::channel();
        let mut job = spawn_decoder(permit, move || {
            let _ = started.send(());
            let _ = hold.recv();
        });
        running.await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut job).await.is_err());
        assert!(admission.try_acquire_decoder().is_none());
        finish.send(()).unwrap();
        job.await.unwrap();
        assert!(admission.try_acquire_decoder().is_some());
    }

    #[tokio::test]
    async fn cancelling_request_keeps_decoder_permit_until_job_finishes() {
        let admission = AdmissionManager::new(0);
        let permit = admission.try_acquire_decoder().unwrap();
        let (started, running) = tokio::sync::oneshot::channel();
        let (finish, hold) = std::sync::mpsc::channel();
        let request = tokio::spawn(async move {
            spawn_decoder(permit, move || {
                let _ = started.send(());
                let _ = hold.recv();
            })
            .await
        });

        running.await.unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert!(admission.try_acquire_decoder().is_none());

        finish.send(()).unwrap();
        let _next_permit = tokio::time::timeout(Duration::from_secs(5), admission.acquire_decoder())
            .await
            .expect("decoder did not release its permit")
            .unwrap();
    }

    use image::{ImageBuffer, ImageFormat, Rgb, RgbImage};
    use sha2::{Digest, Sha256};
    use std::io::Cursor;
    use tempfile::TempDir;

    fn make_synthetic_jpeg(w: u32, h: u32) -> Vec<u8> {
        let img: RgbImage = ImageBuffer::from_fn(w, h, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
        });
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Jpeg).unwrap();
        out.into_inner()
    }

    fn make_synthetic_png(w: u32, h: u32) -> Vec<u8> {
        let img: RgbImage = ImageBuffer::from_fn(w, h, |x, y| {
            Rgb([((x * 3) % 256) as u8, (y % 256) as u8, 128])
        });
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn make_synthetic_webp(w: u32, h: u32) -> Vec<u8> {
        let img: RgbImage = ImageBuffer::from_fn(w, h, |x, y| {
            Rgb([(x % 256) as u8, ((y * 5) % 256) as u8, 200])
        });
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::WebP).unwrap();
        out.into_inner()
    }

    #[test]
    fn validates_baseline_jpeg_png_and_still_webp() {
        let dir = TempDir::new().unwrap();
        for (ext, mime, bytes) in [
            ("jpg", "image/jpeg", make_synthetic_jpeg(64, 48)),
            ("png", "image/png", make_synthetic_png(32, 24)),
            ("webp", "image/webp", make_synthetic_webp(40, 30)),
        ] {
            let p = dir.path().join(format!("sample.{ext}"));
            fs::write(&p, &bytes).unwrap();
            let sha: [u8; 32] = Sha256::digest(&bytes).into();
            let res = validate_staged_image(&p, mime, bytes.len() as i64, &sha).unwrap();
            assert_eq!(res.mime_type, mime);
            assert!(res.width > 0 && res.height > 0);
            assert_eq!(res.size_bytes, bytes.len() as i64);
        }
    }

    #[test]
    fn rejects_appended_motion_photo_animated_corrupt_mime_mismatch_and_svg() {
        let dir = TempDir::new().unwrap();

        // 1. JPEG with appended MP4 / trailing payload after EOI (motion-photo style)
        let mut motion_jpg = make_synthetic_jpeg(32, 32);
        motion_jpg.extend_from_slice(b"\x00\x00\x00\x18ftypmp42FAKEVIDEO");
        let p = dir.path().join("motion.jpg");
        fs::write(&p, &motion_jpg).unwrap();
        let sha: [u8; 32] = Sha256::digest(&motion_jpg).into();
        let err = validate_staged_image(&p, "image/jpeg", motion_jpg.len() as i64, &sha).unwrap_err();
        assert!(matches!(err, ApiError::UnsupportedFormat(_)));

        // 2. Truncated JPEG
        let jpg = make_synthetic_jpeg(32, 32);
        let trunc = &jpg[..jpg.len() / 2];
        let p_trunc = dir.path().join("trunc.jpg");
        fs::write(&p_trunc, trunc).unwrap();
        let sha_t: [u8; 32] = Sha256::digest(trunc).into();
        let err = validate_staged_image(&p_trunc, "image/jpeg", trunc.len() as i64, &sha_t).unwrap_err();
        assert!(matches!(err, ApiError::InvalidImage(_)));

        // 3. MIME lie (PNG bytes claimed as image/jpeg)
        let png = make_synthetic_png(16, 16);
        let p_lie = dir.path().join("lie.jpg");
        fs::write(&p_lie, &png).unwrap();
        let sha_p: [u8; 32] = Sha256::digest(&png).into();
        let err = validate_staged_image(&p_lie, "image/jpeg", png.len() as i64, &sha_p).unwrap_err();
        assert!(matches!(err, ApiError::UnsupportedFormat(_) | ApiError::InvalidImage(_)));

        // 4. SVG active content disguised as image/jpeg
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
        let p_svg = dir.path().join("evil.svg");
        fs::write(&p_svg, svg).unwrap();
        let sha_s: [u8; 32] = Sha256::digest(svg).into();
        let err = validate_staged_image(&p_svg, "image/jpeg", svg.len() as i64, &sha_s).unwrap_err();
        assert!(matches!(err, ApiError::UnsupportedFormat(_)));

        // 5. Animated WebP (RIFF WEBP with ANIM chunk) rejected
        let mut anim_webp = Vec::new();
        anim_webp.extend_from_slice(b"RIFF");
        let payload = b"WEBPANIM\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00";
        anim_webp.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        anim_webp.extend_from_slice(payload);
        let p_anim = dir.path().join("anim.webp");
        fs::write(&p_anim, &anim_webp).unwrap();
        let sha_a: [u8; 32] = Sha256::digest(&anim_webp).into();
        let err = validate_staged_image(&p_anim, "image/webp", anim_webp.len() as i64, &sha_a).unwrap_err();
        assert!(matches!(err, ApiError::UnsupportedFormat(_)));

        // 6. WebP with VP8X animation flag bit (0x02) + valid VP8 frame must be rejected as unsupported
        let real_webp = make_synthetic_webp(16, 16);
        let vp8_chunk = &real_webp[12..];
        let mut vp8x_body = Vec::new();
        vp8x_body.extend_from_slice(b"WEBP");
        vp8x_body.extend_from_slice(b"VP8X");
        vp8x_body.extend_from_slice(&10u32.to_le_bytes());
        vp8x_body.extend_from_slice(&[0x02u8, 0, 0, 0, 15, 0, 0, 15, 0, 0]); // anim bit set
        vp8x_body.extend_from_slice(vp8_chunk);
        let mut crafted_vp8x = Vec::new();
        crafted_vp8x.extend_from_slice(b"RIFF");
        crafted_vp8x.extend_from_slice(&(vp8x_body.len() as u32).to_le_bytes());
        crafted_vp8x.extend_from_slice(&vp8x_body);
        let p_vp8x = dir.path().join("vp8x_anim.webp");
        fs::write(&p_vp8x, &crafted_vp8x).unwrap();
        let sha_v: [u8; 32] = Sha256::digest(&crafted_vp8x).into();
        let err = validate_staged_image(&p_vp8x, "image/webp", crafted_vp8x.len() as i64, &sha_v).unwrap_err();
        assert!(matches!(err, ApiError::UnsupportedFormat(_)));

        // 7. PNG with duplicate IHDR chunk rejected
        let png_orig = make_synthetic_png(16, 16);
        let ihdr_chunk = &png_orig[8..33]; // 4 len + 4 type + 13 data + 4 crc = 25
        let mut dup_png = Vec::new();
        dup_png.extend_from_slice(&png_orig[..33]);
        dup_png.extend_from_slice(ihdr_chunk);
        dup_png.extend_from_slice(&png_orig[33..]);
        let p_duppng = dir.path().join("dup_ihdr.png");
        fs::write(&p_duppng, &dup_png).unwrap();
        let sha_d: [u8; 32] = Sha256::digest(&dup_png).into();
        let err = validate_staged_image(&p_duppng, "image/png", dup_png.len() as i64, &sha_d).unwrap_err();
        assert!(matches!(err, ApiError::InvalidImage(_)));
    }

    #[test]
    fn admission_enforces_quota_reserve_margin_and_evicts_previews() {
        let dir = TempDir::new().unwrap();
        let previews_dir = dir.path().join("previews");
        fs::create_dir_all(&previews_dir).unwrap();
        let old_preview = previews_dir.join("old.jpg");
        fs::write(&old_preview, vec![1u8; 500_000]).unwrap();

        let mgr = AdmissionManager::new(500_000);
        let settings = SettingsDto {
            quota_bytes: 18_000_000_000,
            reserve_bytes: 4_000_000_000,
            max_file_bytes: 67_108_864,
            accepting: true,
            version: 1,
        };

        // Quota exceeded -> QuotaExceeded
        let err = mgr
            .reserve_for_upload(2_000, &settings, 17_999_999_000, 10_000_000_000, &previews_dir)
            .err()
            .unwrap();
        assert!(matches!(err, ApiError::QuotaExceeded));

        // Reserve + 16 MiB margin check: first evicts disposable old_preview (500_000 bytes) to succeed,
        // then without remaining previews a 600_000-byte upload fails with DiskLow.
        {
            let _recovered = mgr
                .reserve_for_upload(
                    100_000,
                    &settings,
                    0,
                    settings.reserve_bytes as u64 + DB_FS_SAFETY_MARGIN_BYTES as u64 + 10_000,
                    &previews_dir,
                )
                .unwrap();
            assert!(!old_preview.exists());
            assert_eq!(mgr.snapshot(), (100_000, 100_000, 0, 0));
        }

        let err = mgr
            .reserve_for_upload(
                600_000,
                &settings,
                0,
                settings.reserve_bytes as u64 + DB_FS_SAFETY_MARGIN_BYTES as u64 + 10_000,
                &previews_dir,
            )
            .err()
            .unwrap();
        assert!(matches!(err, ApiError::DiskLow));

        // Successful reservation tracks unwritten -> staged -> release on Drop
        {
            let mut guard = mgr
                .reserve_for_upload(10_000, &settings, 0, 10_000_000_000, &previews_dir)
                .unwrap();
            assert_eq!(mgr.snapshot(), (10_000, 10_000, 0, 0));
            guard.record_staged_bytes(4_000);
            assert_eq!(mgr.snapshot(), (10_000, 6_000, 4_000, 0));
        }
        assert_eq!(mgr.snapshot(), (0, 0, 0, 0));
    }

    #[test]
    fn staging_publish_no_replace_and_corrupt_detection_and_preview() {
        let dir = TempDir::new().unwrap();
        let staging_dir = dir.path().join("staging");
        let objects_dir = dir.path().join("objects");
        let previews_dir = dir.path().join("previews");
        fs::create_dir_all(&staging_dir).unwrap();
        fs::create_dir_all(&objects_dir).unwrap();
        fs::create_dir_all(&previews_dir).unwrap();

        let bytes = make_synthetic_jpeg(800, 600);
        let sha: [u8; 32] = Sha256::digest(&bytes).into();
        let sha_hex = crate::models::encode_sha256_lowercase_hex(&sha);

        let (staged_path, mut f) = create_staging_file(&staging_dir).unwrap();
        std::io::Write::write_all(&mut f, &bytes).unwrap();
        drop(f);

        let (canon_path, key, created) =
            publish_or_verify_existing(&staged_path, &objects_dir, &sha_hex, bytes.len() as i64, &sha)
                .unwrap();
        assert!(created);
        assert_eq!(key, derive_storage_key(&sha_hex));
        assert!(!staged_path.exists());
        assert_eq!(fs::read(&canon_path).unwrap(), bytes);

        // Second upload with same digest verifies existing and reports created = false
        let (staged2, mut f2) = create_staging_file(&staging_dir).unwrap();
        std::io::Write::write_all(&mut f2, &bytes).unwrap();
        drop(f2);
        let (_, _, created2) =
            publish_or_verify_existing(&staged2, &objects_dir, &sha_hex, bytes.len() as i64, &sha)
                .unwrap();
        assert!(!created2);

        // Preview generation shrinks 800x600 -> <= 384px JPEG within 256 KiB
        let prev_path = previews_dir.join("thumb.jpg");
        let prev_len = generate_preview_jpeg(&canon_path, &prev_path, "image/jpeg").unwrap();
        assert!(prev_len > 0 && prev_len <= MAX_PREVIEW_BYTES as u64);
        let decoded = image::open(&prev_path).unwrap();
        assert!(decoded.width().max(decoded.height()) <= MAX_PREVIEW_EDGE_PX);

        // Corrupt existing canonical file -> IntegrityHold
        fs::write(&canon_path, b"corrupted").unwrap();
        let (staged3, mut f3) = create_staging_file(&staging_dir).unwrap();
        std::io::Write::write_all(&mut f3, &bytes).unwrap();
        drop(f3);
        let err = publish_or_verify_existing(
            &staged3,
            &objects_dir,
            &sha_hex,
            bytes.len() as i64,
            &sha,
        )
        .unwrap_err();
        assert!(matches!(err, ApiError::IntegrityHold));
    }
}
