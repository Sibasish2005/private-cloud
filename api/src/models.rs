use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use uuid::Uuid;

pub const MAX_FILE_BYTES_CAP: i64 = 67_108_864;
pub const MIN_MVP_RESERVE_BYTES: i64 = 4_000_000_000;
pub const MAX_PAGE_LIMIT: i64 = 100;
pub const DEFAULT_PAGE_LIMIT: i64 = 40;
pub const MAX_CURSOR_BYTES: usize = 1024;
pub const MAX_JSON_BODY_BYTES: usize = 8192;

pub fn format_ms_rfc3339(ms: i64) -> Result<String, &'static str> {
    let nanos = i128::from(ms) * 1_000_000;
    let dt = OffsetDateTime::from_unix_timestamp_nanos(nanos).map_err(|_| "invalid timestamp")?;
    dt.format(&Rfc3339).map_err(|_| "timestamp format failure")
}

pub fn parse_rfc3339_ms(raw: &str) -> Result<i64, &'static str> {
    let dt = OffsetDateTime::parse(raw, &Rfc3339).map_err(|_| "invalid RFC 3339 timestamp")?;
    let ms = dt.unix_timestamp_nanos() / 1_000_000;
    i64::try_from(ms).map_err(|_| "timestamp out of range")
}

pub fn now_utc_ms() -> i64 {
    let now = OffsetDateTime::now_utc();
    let ms = now.unix_timestamp_nanos() / 1_000_000;
    i64::try_from(ms).unwrap_or(i64::MAX)
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub state: &'static str,
    pub time: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateInvitationRequest {
    pub peer_id: String,
}

#[derive(Debug, Serialize)]
pub struct CreateInvitationResponse {
    pub invite: String,
    pub expires_at: String,
    pub peer_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollRequest {
    pub id: String,
    pub device_secret: String,
    pub display_name: String,
    pub android_version: String,
    pub app_version: String,
}

#[derive(Debug, Serialize)]
pub struct EnrollResponse {
    pub id: String,
    pub enrolled_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceStatusQuery {
    pub size_bytes: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct DeviceStatusResponse {
    pub id: String,
    pub completed_count: i64,
    pub last_success_at: Option<String>,
    pub accepting: bool,
    pub reason: &'static str,
    pub max_file_bytes: i64,
    pub recovery_epoch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_command: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReportedState {
    Enabled,
    Paused,
    Disabled,
    PermissionBlocked,
    CapacityHold,
}

impl ReportedState {
    pub fn as_str(self) -> &'static str {
        match self {
            ReportedState::Enabled => "enabled",
            ReportedState::Paused => "paused",
            ReportedState::Disabled => "disabled",
            ReportedState::PermissionBlocked => "permission_blocked",
            ReportedState::CapacityHold => "capacity_hold",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReportedError {
    Permission,
    OriginalUnavailable,
    UnsupportedFormat,
    TooLarge,
    Integrity,
    Network,
    Capacity,
}

impl ReportedError {
    pub fn as_str(self) -> &'static str {
        match self {
            ReportedError::Permission => "permission",
            ReportedError::OriginalUnavailable => "original_unavailable",
            ReportedError::UnsupportedFormat => "unsupported_format",
            ReportedError::TooLarge => "too_large",
            ReportedError::Integrity => "integrity",
            ReportedError::Network => "network",
            ReportedError::Capacity => "capacity",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceReportRequest {
    pub state: ReportedState,
    pub pending: i32,
    pub blocked: i32,
    pub last_error: Option<ReportedError>,
    pub android_version: String,
    pub app_version: String,
    #[serde(default)]
    pub battery_pct: Option<i32>,
    #[serde(default)]
    pub is_charging: Option<bool>,
    #[serde(default)]
    pub battery_opt_ignored: Option<bool>,
    #[serde(default)]
    pub network_type: Option<String>,
    #[serde(default)]
    pub last_error_detail: Option<String>,
    #[serde(default)]
    pub command_ack: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceCommandRequest {
    pub command: String,
}

#[derive(Debug, Serialize)]
pub struct DeviceDto {
    pub id: String,
    pub display_name: String,
    pub android_version: String,
    pub app_version: String,
    pub enrolled_at: String,
    pub last_seen_at: String,
    pub last_success_at: Option<String>,
    pub auth_status: String,
    pub revoked_at: Option<String>,
    pub completed_count: i64,
    pub reported_state: Option<String>,
    pub reported_pending: Option<i64>,
    pub reported_blocked: Option<i64>,
    pub reported_error: Option<String>,
    pub reported_at: Option<String>,
    pub battery_pct: Option<i64>,
    pub is_charging: Option<bool>,
    pub battery_opt_ignored: Option<bool>,
    pub network_type: Option<String>,
    pub last_error_detail: Option<String>,
    pub pending_command: Option<String>,
    pub pending_command_at: Option<String>,
    pub last_command_ack: Option<String>,
    pub last_command_ack_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevicesQuery {
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_count: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchDeleteImagesRequest {
    pub image_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct DeleteImagesResponse {
    pub deleted_count: usize,
    pub deleted_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchDeleteContactsRequest {
    pub contact_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct DeleteContactsResponse {
    pub deleted_count: usize,
    pub deleted_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyObject {}

#[derive(Debug, Serialize)]
pub struct OverviewResponse {
    pub device_count: i64,
    pub recent_device_count: i64,
    pub verified_image_count: i64,
    pub original_bytes: i64,
    pub effective_headroom_bytes: i64,
    pub last_success_at: Option<String>,
    pub health: &'static str,
    pub as_of: String,
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SettingsDto {
    pub quota_bytes: i64,
    pub reserve_bytes: i64,
    pub max_file_bytes: i64,
    pub accepting: bool,
    pub version: i64,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SourceMeta {
    pub filename: String,
    pub folder: Option<String>,
    pub captured_at: Option<String>,
    pub size_bytes: i64,
    pub sha256: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReceiptDto {
    pub id: String,
    pub source_key: String,
    pub image_id: String,
    pub sha256: String,
    pub size_bytes: i64,
    pub backed_up_at: String,
    pub integrity: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageDto {
    pub total_bytes: i64,
    pub available_bytes: i64,
    pub original_bytes: i64,
    pub preview_bytes: i64,
    pub temp_bytes: i64,
    pub quota_bytes: i64,
    pub reserve_bytes: i64,
    pub max_file_bytes: i64,
    pub effective_headroom_bytes: i64,
    pub owner_accepting: bool,
    pub accepting: bool,
    pub reason: &'static str,
    pub measured_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GalleryItemDto {
    pub receipt_id: String,
    pub image_id: String,
    pub device_id: String,
    pub filename: String,
    pub folder: Option<String>,
    pub captured_at: Option<String>,
    pub backed_up_at: String,
    pub mime_type: String,
    pub width: i64,
    pub height: i64,
    pub size_bytes: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GalleryQuery {
    pub device_id: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub folder: Option<String>,
    pub q: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct PendingPreviewDto {
    pub state: &'static str,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncContactItem {
    pub contact_key: String,
    pub display_name: String,
    #[serde(default)]
    pub phone_numbers: Vec<String>,
    #[serde(default)]
    pub emails: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncCallLogItem {
    pub call_key: String,
    pub phone_number: String,
    pub contact_name: Option<String>,
    pub call_type: String,
    pub called_at: String,
    pub duration_sec: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceContactsSyncRequest {
    #[serde(default)]
    pub contacts: Vec<SyncContactItem>,
    #[serde(default)]
    pub call_logs: Vec<SyncCallLogItem>,
}

#[derive(Debug, Serialize)]
pub struct DeviceContactsSyncResponse {
    pub contacts_synced: usize,
    pub call_logs_synced: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContactDto {
    pub id: String,
    pub device_id: String,
    pub device_name: String,
    pub contact_key: String,
    pub display_name: String,
    pub phone_numbers: Vec<String>,
    pub emails: Vec<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CallLogDto {
    pub id: String,
    pub device_id: String,
    pub device_name: String,
    pub call_key: String,
    pub phone_number: String,
    pub contact_name: Option<String>,
    pub call_type: String,
    pub called_at: String,
    pub duration_sec: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactsQuery {
    pub device_id: Option<String>,
    pub q: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallLogsQuery {
    pub device_id: Option<String>,
    pub call_type: Option<String>,
    pub q: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
}

pub fn validate_canonical_uuid(raw: &str) -> Result<Uuid, &'static str> {
    let parsed = Uuid::parse_str(raw).map_err(|_| "invalid UUID")?;
    if parsed.hyphenated().to_string() != raw {
        return Err("UUID must be canonical lowercase hyphenated");
    }
    Ok(parsed)
}

pub fn validate_bounded_text(
    raw: &str,
    min_chars: usize,
    max_chars: usize,
    field: &'static str,
) -> Result<(), &'static str> {
    let char_count = raw.chars().count();
    if char_count < min_chars || char_count > max_chars {
        return Err(field);
    }
    if raw.trim().is_empty() {
        return Err(field);
    }
    if raw.chars().any(|c| c.is_control()) {
        return Err(field);
    }
    Ok(())
}

pub fn validate_peer_id(raw: &str) -> Result<(), &'static str> {
    let len = raw.len();
    if len == 0 || len > 128 {
        return Err("peer_id must be 1..=128 characters");
    }
    if !raw.is_ascii()
        || raw
            .bytes()
            .any(|b| b <= 0x20 || b >= 0x7f)
    {
        return Err("peer_id must be printable ASCII without whitespace");
    }
    Ok(())
}

pub fn validate_filename(raw: &str) -> Result<(), &'static str> {
    if raw.is_empty() || raw.len() > 255 {
        return Err("filename must be 1..=255 UTF-8 bytes");
    }
    if raw == "." || raw == ".." {
        return Err("filename cannot be dot traversal");
    }
    if raw.contains('/') || raw.contains('\\') || raw.chars().any(|c| c.is_control()) {
        return Err("filename contains disallowed path or control characters");
    }
    if raw.trim().is_empty() {
        return Err("filename cannot be whitespace");
    }
    Ok(())
}

pub fn validate_folder(raw: &str) -> Result<(), &'static str> {
    if raw.is_empty() || raw.len() > 512 {
        return Err("folder must be 1..=512 UTF-8 bytes");
    }
    if raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains('\\')
        || raw.contains("//")
        || raw.chars().any(|c| c.is_control())
    {
        return Err("folder must be a normalized relative path");
    }
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err("folder contains invalid path segment");
        }
    }
    Ok(())
}

pub fn parse_sha256_lowercase_hex(raw: &str) -> Result<[u8; 32], &'static str> {
    if raw.len() != 64 {
        return Err("sha256 must be 64 lowercase hex characters");
    }
    let bytes = raw.as_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = decode_lower_hex_nibble(bytes[i * 2])?;
        let lo = decode_lower_hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

pub fn encode_sha256_lowercase_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_lower_hex_nibble(b: u8) -> Result<u8, &'static str> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        _ => Err("sha256 must be lowercase hex"),
    }
}

pub fn escape_sql_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_canonical_lowercase_uuid_only() {
        let valid = "550e8400-e29b-41d4-a716-446655440000";
        assert!(validate_canonical_uuid(valid).is_ok());
        assert!(validate_canonical_uuid(&valid.to_uppercase()).is_err());
        assert!(validate_canonical_uuid("550e8400e29b41d4a716446655440000").is_err());
        assert!(validate_canonical_uuid("not-a-uuid").is_err());
    }

    #[test]
    fn validates_bounded_text_and_peer_id() {
        assert!(validate_bounded_text("Pixel 9 Pro", 1, 80, "bad").is_ok());
        assert!(validate_bounded_text("", 1, 80, "bad").is_err());
        assert!(validate_bounded_text("   ", 1, 80, "bad").is_err());
        assert!(validate_bounded_text("bad\nline", 1, 80, "bad").is_err());
        assert!(validate_bounded_text(&"x".repeat(81), 1, 80, "bad").is_err());

        assert!(validate_peer_id("node-123").is_ok());
        assert!(validate_peer_id("").is_err());
        assert!(validate_peer_id("bad peer").is_err());
        assert!(validate_peer_id("non-ascii-é").is_err());
        assert!(validate_peer_id(&"n".repeat(129)).is_err());
    }

    #[test]
    fn formats_ms_as_rfc3339_utc() {
        assert_eq!(format_ms_rfc3339(0).unwrap(), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_ms_rfc3339(1_700_000_000_123).unwrap(),
            "2023-11-14T22:13:20.123Z"
        );
        assert_eq!(
            parse_rfc3339_ms("2023-11-14T22:13:20.123Z").unwrap(),
            1_700_000_000_123
        );
        assert!(parse_rfc3339_ms("not-a-time").is_err());
    }

    #[test]
    fn validates_filename_folder_sha256_and_like_escape() {
        assert!(validate_filename("IMG_2026.jpg").is_ok());
        assert!(validate_filename("../evil.jpg").is_err());
        assert!(validate_filename("a/b.jpg").is_err());
        assert!(validate_filename("a\\b.jpg").is_err());
        assert!(validate_filename(".").is_err());
        assert!(validate_filename("..").is_err());
        assert!(validate_filename("bad\x00.jpg").is_err());
        assert!(validate_filename(&"a".repeat(256)).is_err());

        assert!(validate_folder("DCIM/Camera").is_ok());
        assert!(validate_folder("/DCIM").is_err());
        assert!(validate_folder("DCIM/").is_err());
        assert!(validate_folder("DCIM//Camera").is_err());
        assert!(validate_folder("DCIM/../Secret").is_err());
        assert!(validate_folder("DCIM\\Camera").is_err());

        let hex = "0123456789abcdef".repeat(4);
        let parsed = parse_sha256_lowercase_hex(&hex).unwrap();
        assert_eq!(encode_sha256_lowercase_hex(&parsed), hex);
        assert!(parse_sha256_lowercase_hex(&hex.to_uppercase()).is_err());
        assert!(parse_sha256_lowercase_hex("abc").is_err());

        assert_eq!(escape_sql_like("100%_a\\b"), "100\\%\\_a\\\\b");
    }
}
