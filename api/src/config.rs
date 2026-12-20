use std::fs::{self, OpenOptions};
use std::io::BufReader;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rustls::ServerConfig;
use thiserror::Error;
use uuid::Uuid;

use crate::models::validate_peer_id;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("configuration invalid: {0}")]
    Invalid(&'static str),
    #[error("configuration I/O failure on {0}")]
    Io(&'static str),
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub bind_addrs: Vec<SocketAddr>,
    pub service_hostname: String,
    pub owner_node_id: String,
    pub allowed_origins: Vec<String>,
    pub recovery_epoch: Uuid,
    pub data_root: PathBuf,
    pub db_path: PathBuf,
    pub objects_dir: PathBuf,
    pub staging_dir: PathBuf,
    pub previews_dir: PathBuf,
    pub tls_cert_path: PathBuf,
    pub tls_key_path: PathBuf,
    pub tailscaled_socket_path: PathBuf,
    pub allow_loopback_bind: bool,
    pub allow_public_devices: bool,
    pub allow_open_enroll: bool,
    pub web_dist_dir: Option<PathBuf>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFileConfig {
    bind_addrs: Vec<String>,
    service_hostname: String,
    owner_node_id: String,
    allowed_origins: Vec<String>,
    recovery_epoch: String,
    data_root: PathBuf,
    db_path: Option<PathBuf>,
    objects_dir: Option<PathBuf>,
    staging_dir: Option<PathBuf>,
    previews_dir: Option<PathBuf>,
    tls_cert_path: PathBuf,
    tls_key_path: PathBuf,
    tailscaled_socket_path: Option<PathBuf>,
    #[serde(default)]
    allow_loopback_bind: bool,
    #[serde(default)]
    allow_public_devices: bool,
    #[serde(default)]
    allow_open_enroll: bool,
    #[serde(default)]
    web_dist_dir: Option<PathBuf>,
}

impl AppConfig {
    pub fn from_json_file(path: &Path) -> Result<Self, ConfigError> {
        let bytes = fs::read(path).map_err(|_| ConfigError::Io("config file"))?;
        let raw: RawFileConfig =
            serde_json::from_slice(&bytes).map_err(|_| ConfigError::Invalid("malformed JSON config"))?;
        Self::from_raw(raw)
    }

    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    pub fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(path) = lookup("PRIVATE_PHOTOS_CONFIG") {
            return Self::from_json_file(Path::new(&path));
        }

        let bind_raw = lookup("PRIVATE_PHOTOS_BIND_ADDRS")
            .ok_or(ConfigError::Invalid("missing PRIVATE_PHOTOS_BIND_ADDRS"))?;
        let bind_addrs: Vec<String> = bind_raw
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let service_hostname = lookup("PRIVATE_PHOTOS_HOSTNAME")
            .ok_or(ConfigError::Invalid("missing PRIVATE_PHOTOS_HOSTNAME"))?;
        let owner_node_id = lookup("PRIVATE_PHOTOS_OWNER_NODE_ID")
            .ok_or(ConfigError::Invalid("missing PRIVATE_PHOTOS_OWNER_NODE_ID"))?;
        let origins_raw = lookup("PRIVATE_PHOTOS_ALLOWED_ORIGINS")
            .ok_or(ConfigError::Invalid("missing PRIVATE_PHOTOS_ALLOWED_ORIGINS"))?;
        let allowed_origins: Vec<String> = origins_raw
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let recovery_epoch = lookup("PRIVATE_PHOTOS_RECOVERY_EPOCH")
            .ok_or(ConfigError::Invalid("missing PRIVATE_PHOTOS_RECOVERY_EPOCH"))?;
        let data_root = PathBuf::from(
            lookup("PRIVATE_PHOTOS_DATA_ROOT")
                .ok_or(ConfigError::Invalid("missing PRIVATE_PHOTOS_DATA_ROOT"))?,
        );
        let tls_cert_path = PathBuf::from(
            lookup("PRIVATE_PHOTOS_TLS_CERT")
                .ok_or(ConfigError::Invalid("missing PRIVATE_PHOTOS_TLS_CERT"))?,
        );
        let tls_key_path = PathBuf::from(
            lookup("PRIVATE_PHOTOS_TLS_KEY")
                .ok_or(ConfigError::Invalid("missing PRIVATE_PHOTOS_TLS_KEY"))?,
        );
        let tailscaled_socket_path = lookup("PRIVATE_PHOTOS_TAILSCALED_SOCKET").map(PathBuf::from);
        let allow_loopback_bind = lookup("PRIVATE_PHOTOS_ALLOW_LOOPBACK_TEST_BIND")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let allow_public_devices = lookup("PRIVATE_PHOTOS_ALLOW_PUBLIC_DEVICES")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let allow_open_enroll = lookup("PRIVATE_PHOTOS_ALLOW_OPEN_ENROLL")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let web_dist_dir = lookup("PRIVATE_PHOTOS_WEB_DIST_DIR")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);

        Self::from_raw(RawFileConfig {
            bind_addrs,
            service_hostname,
            owner_node_id,
            allowed_origins,
            recovery_epoch,
            data_root,
            db_path: None,
            objects_dir: None,
            staging_dir: None,
            previews_dir: None,
            tls_cert_path,
            tls_key_path,
            tailscaled_socket_path,
            allow_loopback_bind,
            allow_public_devices,
            allow_open_enroll,
            web_dist_dir,
        })
    }

    fn from_raw(raw: RawFileConfig) -> Result<Self, ConfigError> {
        let mut bind_addrs = Vec::with_capacity(raw.bind_addrs.len());
        for s in &raw.bind_addrs {
            let parsed: SocketAddr = s
                .parse()
                .map_err(|_| ConfigError::Invalid("invalid bind SocketAddr"))?;
            bind_addrs.push(parsed);
        }

        let recovery_epoch = Uuid::parse_str(raw.recovery_epoch.trim())
            .map_err(|_| ConfigError::Invalid("invalid recovery_epoch UUID"))?;

        let db_dir = raw.data_root.join("db");
        let cfg = Self {
            bind_addrs,
            service_hostname: raw.service_hostname.trim().to_ascii_lowercase(),
            owner_node_id: raw.owner_node_id,
            allowed_origins: raw.allowed_origins,
            recovery_epoch,
            db_path: raw.db_path.unwrap_or_else(|| db_dir.join("private_photos.sqlite")),
            objects_dir: raw.objects_dir.unwrap_or_else(|| raw.data_root.join("objects")),
            staging_dir: raw.staging_dir.unwrap_or_else(|| raw.data_root.join("staging")),
            previews_dir: raw
                .previews_dir
                .unwrap_or_else(|| raw.data_root.join("previews")),
            data_root: raw.data_root,
            tls_cert_path: raw.tls_cert_path,
            tls_key_path: raw.tls_key_path,
            tailscaled_socket_path: raw
                .tailscaled_socket_path
                .unwrap_or_else(|| PathBuf::from("/run/tailscale/tailscaled.sock")),
            allow_loopback_bind: raw.allow_loopback_bind,
            allow_public_devices: raw.allow_public_devices,
            allow_open_enroll: raw.allow_open_enroll,
            web_dist_dir: raw.web_dist_dir,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.bind_addrs.is_empty() {
            return Err(ConfigError::Invalid("bind_addrs must not be empty"));
        }
        for addr in &self.bind_addrs {
            validate_bind_addr(*addr, self.allow_loopback_bind)?;
        }

        validate_hostname(&self.service_hostname)?;
        validate_peer_id(&self.owner_node_id)
            .map_err(|_| ConfigError::Invalid("invalid owner_node_id"))?;

        if self.allowed_origins.is_empty() {
            return Err(ConfigError::Invalid("allowed_origins must not be empty"));
        }
        for origin in &self.allowed_origins {
            validate_origin(origin)?;
        }

        self.prepare_and_validate_paths()?;
        let _ = self.load_tls_config()?;
        Ok(())
    }

    pub fn load_tls_config(&self) -> Result<Arc<ServerConfig>, ConfigError> {
        ensure_regular_non_symlink(&self.tls_cert_path, "TLS certificate")?;
        ensure_regular_non_symlink(&self.tls_key_path, "TLS private key")?;
        check_unix_private_key_mode(&self.tls_key_path)?;

        let cert_file =
            OpenOptions::new()
                .read(true)
                .open(&self.tls_cert_path)
                .map_err(|_| ConfigError::Io("TLS certificate"))?;
        let mut cert_reader = BufReader::new(cert_file);
        let certs: Vec<rustls_pki_types::CertificateDer<'static>> =
            rustls_pemfile::certs(&mut cert_reader)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| ConfigError::Invalid("invalid PEM certificates"))?;
        if certs.is_empty() {
            return Err(ConfigError::Invalid("no certificates found in TLS cert PEM"));
        }

        let key_file = OpenOptions::new()
            .read(true)
            .open(&self.tls_key_path)
            .map_err(|_| ConfigError::Io("TLS private key"))?;
        let mut key_reader = BufReader::new(key_file);
        let key = rustls_pemfile::private_key(&mut key_reader)
            .map_err(|_| ConfigError::Invalid("invalid PEM private key"))?
            .ok_or(ConfigError::Invalid("no private key found in TLS key PEM"))?;

        // ring is selected intentionally over aws-lc-rs for portable MinGW/Linux builds without CMake/NASM.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut server_config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| ConfigError::Invalid("failed to configure TLS versions"))?
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .map_err(|_| ConfigError::Invalid("TLS cert and private key mismatch"))?;

        server_config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(Arc::new(server_config))
    }

    pub fn host_matches(&self, host_header: &str) -> bool {
        let trimmed = host_header.trim();
        if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('@') {
            return false;
        }
        let host_only = strip_host_port(trimmed);
        host_only.eq_ignore_ascii_case(&self.service_hostname)
    }

    pub fn is_allowed_origin(&self, origin: &str) -> bool {
        self.allowed_origins.iter().any(|allowed| allowed == origin)
    }

    pub fn is_allowed_origin_for_host(&self, origin: &str, host_hdr: Option<&str>) -> bool {
        if self.is_allowed_origin(origin) {
            return true;
        }
        if self.web_dist_dir.is_some() {
            if let Some(host) = host_hdr.map(str::trim).filter(|h| self.host_matches(h)) {
                if let Some(origin_rest) = origin.strip_prefix("https://") {
                    return origin_rest.eq_ignore_ascii_case(host);
                }
            }
        }
        false
    }

    fn prepare_and_validate_paths(&self) -> Result<(), ConfigError> {
        ensure_no_parent_traversal(&self.data_root)?;
        ensure_no_parent_traversal(&self.db_path)?;
        ensure_no_parent_traversal(&self.objects_dir)?;
        ensure_no_parent_traversal(&self.staging_dir)?;
        ensure_no_parent_traversal(&self.previews_dir)?;

        ensure_private_dir(&self.data_root)?;
        let db_parent = self
            .db_path
            .parent()
            .ok_or(ConfigError::Invalid("db_path must have a parent directory"))?;
        ensure_private_dir(db_parent)?;
        ensure_private_dir(&self.objects_dir)?;
        ensure_private_dir(&self.staging_dir)?;
        ensure_private_dir(&self.previews_dir)?;

        let canon_root = fs::canonicalize(&self.data_root).map_err(|_| ConfigError::Io("data_root"))?;
        let originals = fs::canonicalize(&self.objects_dir).map_err(|_| ConfigError::Io("objects"))?;
        for child in [db_parent, &self.objects_dir, &self.staging_dir, &self.previews_dir] {
            let canon_child = fs::canonicalize(child).map_err(|_| ConfigError::Io("storage subdir"))?;
            if !canon_child.starts_with(&canon_root) {
                return Err(ConfigError::Invalid(
                    "storage and database directories must stay inside data_root",
                ));
            }
            if (child == self.staging_dir || child == self.previews_dir)
                && (canon_child.starts_with(&originals) || originals.starts_with(&canon_child))
            {
                return Err(ConfigError::Invalid(
                    "staging and preview cleanup must be separate from originals",
                ));
            }
        }

        if let Some(ref web_dir) = self.web_dist_dir {
            ensure_no_parent_traversal(web_dir)?;
            let meta = fs::symlink_metadata(web_dir)
                .map_err(|_| ConfigError::Invalid("web_dist_dir must exist and be readable"))?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(ConfigError::Invalid("web_dist_dir must be a non-symlink directory"));
            }
            let canon_web = fs::canonicalize(web_dir).map_err(|_| ConfigError::Io("web_dist_dir"))?;
            if canon_web.starts_with(&canon_root) || canon_root.starts_with(&canon_web) {
                return Err(ConfigError::Invalid(
                    "web_dist_dir must be separated from media and database roots",
                ));
            }
            ensure_regular_non_symlink(&web_dir.join("index.html"), "web_dist_dir index.html")?;
        }

        ensure_same_filesystem(&[&self.data_root, db_parent, &self.objects_dir, &self.staging_dir, &self.previews_dir])?;
        Ok(())
    }
}

fn validate_bind_addr(addr: SocketAddr, allow_loopback: bool) -> Result<(), ConfigError> {
    if addr.port() == 0 && !allow_loopback {
        return Err(ConfigError::Invalid("bind port 0 is disallowed in production"));
    }
    let ip = addr.ip();
    if ip.is_unspecified() || ip.is_multicast() {
        return Err(ConfigError::Invalid(
            "wildcard or multicast bind addresses are disallowed",
        ));
    }
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() {
                if !allow_loopback {
                    return Err(ConfigError::Invalid("loopback bind requires test mode"));
                }
                return Ok(());
            }
            if v4.is_broadcast() || v4.is_link_local() || v4.is_documentation() {
                return Err(ConfigError::Invalid("unsafe IPv4 bind address"));
            }
            if is_tailnet_cgnat_v4(v4) || v4.is_private() {
                Ok(())
            } else {
                Err(ConfigError::Invalid(
                    "public IPv4 bind address is disallowed; bind a private tailnet address",
                ))
            }
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                if !allow_loopback {
                    return Err(ConfigError::Invalid("loopback bind requires test mode"));
                }
                return Ok(());
            }
            if is_unique_local_v6(v6) {
                Ok(())
            } else {
                Err(ConfigError::Invalid(
                    "public or link-local IPv6 bind address is disallowed; bind a tailnet ULA address",
                ))
            }
        }
    }
}

fn is_tailnet_cgnat_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 100 && (o[1] & 0b1100_0000) == 64
}

fn is_unique_local_v6(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

fn validate_hostname(host: &str) -> Result<(), ConfigError> {
    if host.is_empty() || host.len() > 253 {
        return Err(ConfigError::Invalid("invalid service_hostname length"));
    }
    if host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return Err(ConfigError::Invalid("invalid service_hostname format"));
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(ConfigError::Invalid("invalid hostname label"));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(ConfigError::Invalid("hostname label cannot start or end with '-'"));
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(ConfigError::Invalid("invalid character in service_hostname"));
        }
    }
    Ok(())
}

fn validate_origin(origin: &str) -> Result<(), ConfigError> {
    if origin == "*" || origin.eq_ignore_ascii_case("null") || origin.contains('*') {
        return Err(ConfigError::Invalid("wildcard or null origin is disallowed"));
    }
    let rest = origin
        .strip_prefix("https://")
        .ok_or(ConfigError::Invalid("origin must use https:// scheme"))?;
    if rest.is_empty()
        || rest.contains('/')
        || rest.contains('?')
        || rest.contains('#')
        || rest.contains('@')
        || rest.chars().any(char::is_whitespace)
    {
        return Err(ConfigError::Invalid("origin must be an exact scheme://host[:port]"));
    }
    let host_part = strip_host_port(rest);
    validate_hostname(host_part)?;
    Ok(())
}

fn strip_host_port(authority: &str) -> &str {
    if let Some(bracketed) = authority.strip_prefix('[') {
        if let Some(end) = bracketed.find(']') {
            return &bracketed[..end];
        }
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => authority,
    }
}

fn ensure_no_parent_traversal(path: &Path) -> Result<(), ConfigError> {
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ConfigError::Invalid("path must not contain '..'"));
    }
    Ok(())
}

fn ensure_regular_non_symlink(path: &Path, label: &'static str) -> Result<(), ConfigError> {
    let meta = fs::symlink_metadata(path).map_err(|_| ConfigError::Io(label))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ConfigError::Invalid("expected regular non-symlink file"));
    }
    Ok(())
}

fn ensure_private_dir(path: &Path) -> Result<(), ConfigError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(ConfigError::Invalid("storage path must be a non-symlink directory"));
            }
            check_unix_dir_ownership_and_mode(&meta)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            create_private_dir(path)?;
        }
        Err(_) => return Err(ConfigError::Io("storage directory")),
    }
    Ok(())
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> Result<(), ConfigError> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|_| ConfigError::Io("create storage directory"))
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> Result<(), ConfigError> {
    fs::create_dir_all(path).map_err(|_| ConfigError::Io("create storage directory"))
}

#[cfg(unix)]
fn check_unix_private_key_mode(path: &Path) -> Result<(), ConfigError> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::symlink_metadata(path).map_err(|_| ConfigError::Io("TLS private key"))?;
    let mode = meta.permissions().mode() & 0o777;
    if (mode & 0o007) != 0 {
        return Err(ConfigError::Invalid(
            "TLS private key must not be world-accessible",
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_unix_private_key_mode(_path: &Path) -> Result<(), ConfigError> {
    Ok(())
}

#[cfg(unix)]
fn check_unix_dir_ownership_and_mode(meta: &fs::Metadata) -> Result<(), ConfigError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mode = meta.permissions().mode() & 0o777;
    if (mode & 0o077) != 0 {
        return Err(ConfigError::Invalid(
            "storage directory permissions must not allow group or other access (require 0700)",
        ));
    }
    // Note: without libc dependency, compare uid against /proc/self/status or process env if available,
    // or verify we can create & remove a private file under 0700.
    let _ = meta.uid();
    Ok(())
}

#[cfg(not(unix))]
fn check_unix_dir_ownership_and_mode(_meta: &fs::Metadata) -> Result<(), ConfigError> {
    Ok(())
}

#[cfg(unix)]
fn ensure_same_filesystem(paths: &[&Path]) -> Result<(), ConfigError> {
    use std::os::unix::fs::MetadataExt;
    let mut expected_dev = None;
    for path in paths {
        let meta = fs::metadata(path).map_err(|_| ConfigError::Io("filesystem check"))?;
        let dev = meta.dev();
        match expected_dev {
            None => expected_dev = Some(dev),
            Some(first) if first != dev => {
                return Err(ConfigError::Invalid(
                    "staging, objects, previews and db must be on the same filesystem",
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_same_filesystem(paths: &[&Path]) -> Result<(), ConfigError> {
    let mut expected_prefix: Option<PathBuf> = None;
    for path in paths {
        let canon = fs::canonicalize(path).map_err(|_| ConfigError::Io("filesystem check"))?;
        let prefix = canon
            .components()
            .next()
            .map(|c| PathBuf::from(c.as_os_str()))
            .ok_or(ConfigError::Invalid("invalid path prefix"))?;
        match &expected_prefix {
            None => expected_prefix = Some(prefix),
            Some(first) if first != &prefix => {
                return Err(ConfigError::Invalid(
                    "staging, objects, previews and db must be on the same filesystem",
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::TempDir;

    fn write_cert_pair(dir: &Path) -> (PathBuf, PathBuf) {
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

    #[test]
    fn loads_config_via_env_lookup_and_rejects_missing_vars() {
        let dir = TempDir::new().unwrap();
        let (cert_path, key_path) = write_cert_pair(dir.path());
        let data_root = dir.path().join("root");

        let mut env = HashMap::new();
        env.insert("PRIVATE_PHOTOS_BIND_ADDRS", "100.64.0.10:8443".to_string());
        env.insert("PRIVATE_PHOTOS_HOSTNAME", "PHOTOS.test.ts.net".to_string());
        env.insert("PRIVATE_PHOTOS_OWNER_NODE_ID", "owner-node-1".to_string());
        env.insert(
            "PRIVATE_PHOTOS_ALLOWED_ORIGINS",
            "https://dash.example.test".to_string(),
        );
        env.insert(
            "PRIVATE_PHOTOS_RECOVERY_EPOCH",
            Uuid::new_v4().hyphenated().to_string(),
        );
        env.insert(
            "PRIVATE_PHOTOS_DATA_ROOT",
            data_root.to_string_lossy().to_string(),
        );
        env.insert(
            "PRIVATE_PHOTOS_TLS_CERT",
            cert_path.to_string_lossy().to_string(),
        );
        env.insert(
            "PRIVATE_PHOTOS_TLS_KEY",
            key_path.to_string_lossy().to_string(),
        );

        let cfg = AppConfig::from_lookup(|k| env.get(k).cloned()).unwrap();
        assert_eq!(cfg.service_hostname, "photos.test.ts.net");
        assert!(cfg.host_matches("PHOTOS.TEST.TS.NET:8443"));
        assert!(cfg.host_matches("photos.test.ts.net"));
        assert!(!cfg.host_matches("user@photos.test.ts.net"));
        assert!(!cfg.host_matches("photos.test.ts.net/evil"));

        env.remove("PRIVATE_PHOTOS_OWNER_NODE_ID");
        assert!(AppConfig::from_lookup(|k| env.get(k).cloned()).is_err());
    }

    #[test]
    fn rejects_non_regular_tls_files_and_file_as_storage_dir() {
        let dir = TempDir::new().unwrap();
        let (cert_path, key_path) = write_cert_pair(dir.path());
        let data_root = dir.path().join("data");
        let base = AppConfig {
            bind_addrs: vec!["100.64.0.10:8443".parse().unwrap()],
            service_hostname: "photos.test.ts.net".to_string(),
            owner_node_id: "owner-1".to_string(),
            allowed_origins: vec!["https://dash.example.test".to_string()],
            recovery_epoch: Uuid::new_v4(),
            db_path: data_root.join("db").join("p.sqlite"),
            objects_dir: data_root.join("objects"),
            staging_dir: data_root.join("staging"),
            previews_dir: data_root.join("previews"),
            data_root: data_root.clone(),
            tls_cert_path: cert_path.clone(),
            tls_key_path: key_path.clone(),
            tailscaled_socket_path: dir.path().join("tailscaled.sock"),
            allow_loopback_bind: false,
            allow_public_devices: false,
            allow_open_enroll: false,
            web_dist_dir: None,
        };
        assert!(base.validate().is_ok());

        let mut overlap = base.clone();
        overlap.previews_dir = base.data_root.clone();
        assert!(overlap.validate().is_err());
        let mut overlap = base.clone();
        overlap.staging_dir = base.objects_dir.clone();
        assert!(overlap.validate().is_err());

        // TLS cert pointing to a directory fails
        let mut dir_cert = base.clone();
        dir_cert.tls_cert_path = dir.path().to_path_buf();
        assert!(dir_cert.validate().is_err());

        // Storage dir replaced with regular file fails
        let file_obj = base.clone();
        fs::remove_dir(&file_obj.objects_dir).unwrap();
        fs::write(&file_obj.objects_dir, b"not-a-dir").unwrap();
        assert!(file_obj.validate().is_err());
    }
}
