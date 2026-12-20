use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::RwLock;
use std::time::Duration;

use ipnet::IpNet;
use serde::Deserialize;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::models::validate_peer_id;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const MAX_WHOIS_RESPONSE_BYTES: usize = 64 * 1024;
const WHOIS_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub stable_id: String,
    pub addresses: Vec<IpAddr>,
}

#[derive(Debug, Error)]
pub enum PeerLookupError {
    #[error("tailnet peer identity daemon unavailable")]
    DaemonUnavailable,
    #[error("unknown tailnet peer")]
    UnknownPeer,
    #[error("forwarded or unbound peer address")]
    ForwardedOrUnboundPeer,
    #[error("invalid tailscaled whois response")]
    InvalidResponse,
}

pub trait PeerIdentityResolver: Send + Sync {
    fn resolve_peer(&self, peer_addr: SocketAddr) -> BoxFuture<'_, Result<PeerInfo, PeerLookupError>>;
}

#[derive(Debug, Deserialize)]
struct WhoIsResponseJson {
    #[serde(rename = "Node")]
    node: Option<WhoIsNodeJson>,
}

#[derive(Debug, Deserialize)]
struct WhoIsNodeJson {
    #[serde(rename = "StableID")]
    stable_id: Option<String>,
    #[serde(rename = "Addresses")]
    addresses: Option<Vec<String>>,
}

pub fn parse_whois_response(
    json_bytes: &[u8],
    expected_peer: SocketAddr,
) -> Result<PeerInfo, PeerLookupError> {
    let parsed: WhoIsResponseJson =
        serde_json::from_slice(json_bytes).map_err(|_| PeerLookupError::InvalidResponse)?;
    let node = parsed.node.ok_or(PeerLookupError::UnknownPeer)?;
    let stable_id = node.stable_id.ok_or(PeerLookupError::UnknownPeer)?;
    validate_peer_id(&stable_id).map_err(|_| PeerLookupError::InvalidResponse)?;

    let raw_addrs = node.addresses.ok_or(PeerLookupError::ForwardedOrUnboundPeer)?;
    if raw_addrs.is_empty() {
        return Err(PeerLookupError::ForwardedOrUnboundPeer);
    }

    let mut addresses = Vec::with_capacity(raw_addrs.len());
    for raw in &raw_addrs {
        let ip = if let Ok(net) = raw.parse::<IpNet>() {
            net.addr()
        } else if let Ok(ip) = raw.parse::<IpAddr>() {
            ip
        } else {
            return Err(PeerLookupError::InvalidResponse);
        };
        addresses.push(ip);
    }

    if !addresses.contains(&expected_peer.ip()) {
        return Err(PeerLookupError::ForwardedOrUnboundPeer);
    }

    Ok(PeerInfo {
        stable_id,
        addresses,
    })
}

pub async fn resolve_over_http_stream<S>(
    mut stream: S,
    peer_addr: SocketAddr,
) -> Result<PeerInfo, PeerLookupError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let encoded_addr = encode_socket_addr_query(peer_addr);
    let request = format!(
        "GET /localapi/v0/whois?addr={encoded_addr} HTTP/1.1\r\nHost: local-tailscaled.sock\r\nConnection: close\r\n\r\n"
    );

    tokio::time::timeout(WHOIS_TIMEOUT, async {
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|_| PeerLookupError::DaemonUnavailable)?;
        stream
            .flush()
            .await
            .map_err(|_| PeerLookupError::DaemonUnavailable)?;

        let mut buf = Vec::with_capacity(2048);
        let mut tmp = [0u8; 2048];
        loop {
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|_| PeerLookupError::DaemonUnavailable)?;
            if n == 0 {
                break;
            }
            if buf.len() + n > MAX_WHOIS_RESPONSE_BYTES {
                return Err(PeerLookupError::InvalidResponse);
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        parse_http_whois_response(&buf, peer_addr)
    })
    .await
    .map_err(|_| PeerLookupError::DaemonUnavailable)?
}

fn encode_socket_addr_query(addr: SocketAddr) -> String {
    let raw = match addr {
        SocketAddr::V4(v4) => format!("{}:{}", v4.ip(), v4.port()),
        SocketAddr::V6(v6) => format!("[{}]:{}", v6.ip(), v6.port()),
    };
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        match ch {
            ':' => out.push_str("%3A"),
            '[' => out.push_str("%5B"),
            ']' => out.push_str("%5D"),
            _ => out.push(ch),
        }
    }
    out
}

fn parse_http_whois_response(
    raw: &[u8],
    expected_peer: SocketAddr,
) -> Result<PeerInfo, PeerLookupError> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or(PeerLookupError::InvalidResponse)?;
    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| PeerLookupError::InvalidResponse)?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or(PeerLookupError::InvalidResponse)?;
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or(PeerLookupError::InvalidResponse)?;

    if status_code == 404 {
        return Err(PeerLookupError::UnknownPeer);
    }
    if status_code != 200 {
        return Err(PeerLookupError::DaemonUnavailable);
    }

    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().ok();
            }
        }
    }

    let body_raw = &raw[header_end + 4..];
    let body = if is_chunked {
        decode_chunked_body(body_raw)?
    } else if let Some(len) = content_length {
        if body_raw.len() < len {
            return Err(PeerLookupError::InvalidResponse);
        }
        body_raw[..len].to_vec()
    } else {
        body_raw.to_vec()
    };

    parse_whois_response(&body, expected_peer)
}

fn decode_chunked_body(raw: &[u8]) -> Result<Vec<u8>, PeerLookupError> {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        let rest = &raw[pos..];
        let line_end = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or(PeerLookupError::InvalidResponse)?;
        let size_str = std::str::from_utf8(&rest[..line_end])
            .map_err(|_| PeerLookupError::InvalidResponse)?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size =
            usize::from_str_radix(size_str, 16).map_err(|_| PeerLookupError::InvalidResponse)?;
        pos += line_end + 2;
        if size == 0 {
            break;
        }
        if pos + size + 2 > raw.len() {
            return Err(PeerLookupError::InvalidResponse);
        }
        out.extend_from_slice(&raw[pos..pos + size]);
        if &raw[pos + size..pos + size + 2] != b"\r\n" {
            return Err(PeerLookupError::InvalidResponse);
        }
        pos += size + 2;
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct TailscaleLocalApiResolver {
    pub socket_path: PathBuf,
}

impl TailscaleLocalApiResolver {
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }
}

#[cfg(unix)]
impl PeerIdentityResolver for TailscaleLocalApiResolver {
    fn resolve_peer(&self, peer_addr: SocketAddr) -> BoxFuture<'_, Result<PeerInfo, PeerLookupError>> {
        Box::pin(async move {
            let stream = tokio::time::timeout(
                WHOIS_TIMEOUT,
                tokio::net::UnixStream::connect(&self.socket_path),
            )
            .await
            .map_err(|_| PeerLookupError::DaemonUnavailable)?
            .map_err(|_| PeerLookupError::DaemonUnavailable)?;

            resolve_over_http_stream(stream, peer_addr).await
        })
    }
}

#[cfg(not(unix))]
impl PeerIdentityResolver for TailscaleLocalApiResolver {
    fn resolve_peer(&self, _peer_addr: SocketAddr) -> BoxFuture<'_, Result<PeerInfo, PeerLookupError>> {
        Box::pin(async { Err(PeerLookupError::DaemonUnavailable) })
    }
}

#[derive(Debug, Default)]
pub struct StubPeerResolver {
    peers: RwLock<HashMap<IpAddr, Result<PeerInfo, &'static str>>>,
}

impl StubPeerResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_peer(&self, ip: IpAddr, stable_id: impl Into<String>) {
        let id = stable_id.into();
        let mut guard = self.peers.write().expect("stub resolver poisoned");
        guard.insert(
            ip,
            Ok(PeerInfo {
                stable_id: id,
                addresses: vec![ip],
            }),
        );
    }

    pub fn insert_forwarded_peer(&self, socket_ip: IpAddr, stable_id: impl Into<String>, real_tailnet_ip: IpAddr) {
        let info = PeerInfo {
            stable_id: stable_id.into(),
            addresses: vec![real_tailnet_ip],
        };
        let mut guard = self.peers.write().expect("stub resolver poisoned");
        // Verify through the same logic as parse_whois_response: socket_ip must match info.addresses
        if info.addresses.contains(&socket_ip) {
            guard.insert(socket_ip, Ok(info));
        } else {
            guard.insert(socket_ip, Err("forwarded"));
        }
    }

    pub fn set_unavailable(&self, ip: IpAddr) {
        let mut guard = self.peers.write().expect("stub resolver poisoned");
        guard.insert(ip, Err("unavailable"));
    }

    pub fn remove_peer(&self, ip: IpAddr) {
        let mut guard = self.peers.write().expect("stub resolver poisoned");
        guard.remove(&ip);
    }
}

impl PeerIdentityResolver for StubPeerResolver {
    fn resolve_peer(&self, peer_addr: SocketAddr) -> BoxFuture<'_, Result<PeerInfo, PeerLookupError>> {
        Box::pin(async move {
            let guard = self.peers.read().expect("stub resolver poisoned");
            match guard.get(&peer_addr.ip()) {
                Some(Ok(info)) => {
                    if info.addresses.contains(&peer_addr.ip()) {
                        Ok(info.clone())
                    } else {
                        Err(PeerLookupError::ForwardedOrUnboundPeer)
                    }
                }
                Some(Err("forwarded")) => Err(PeerLookupError::ForwardedOrUnboundPeer),
                Some(Err(_)) => Err(PeerLookupError::DaemonUnavailable),
                None => Err(PeerLookupError::UnknownPeer),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn parse_whois_rejects_missing_node_empty_addresses_and_bad_ip() {
        let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 5)), 1234);

        assert!(matches!(
            parse_whois_response(br#"{"Node":null}"#, peer),
            Err(PeerLookupError::UnknownPeer)
        ));
        assert!(matches!(
            parse_whois_response(br#"{"Node":{"StableID":"n1","Addresses":[]}}"#, peer),
            Err(PeerLookupError::ForwardedOrUnboundPeer)
        ));
        assert!(matches!(
            parse_whois_response(br#"{"Node":{"StableID":"bad space","Addresses":["100.64.0.5"]}}"#, peer),
            Err(PeerLookupError::InvalidResponse)
        ));
        assert!(matches!(
            parse_whois_response(br#"{"Node":{"StableID":"n1","Addresses":["not-an-ip"]}}"#, peer),
            Err(PeerLookupError::InvalidResponse)
        ));
    }

    #[tokio::test]
    async fn resolve_over_http_stream_handles_content_length_404_and_500() {
        let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 5)), 1234);

        // Content-Length 200 OK
        let (client_io, mut server_io) = tokio::io::duplex(2048);
        let body = br#"{"Node":{"StableID":"nValid123","Addresses":["100.64.0.5"]}}"#;
        tokio::spawn(async move {
            let mut req = [0u8; 256];
            let _ = tokio::io::AsyncReadExt::read(&mut server_io, &mut req).await;
            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            server_io.write_all(hdr.as_bytes()).await.unwrap();
            server_io.write_all(body).await.unwrap();
            server_io.shutdown().await.unwrap();
        });
        let info = resolve_over_http_stream(client_io, peer).await.unwrap();
        assert_eq!(info.stable_id, "nValid123");

        // 404 -> UnknownPeer
        let (client_io, mut server_io) = tokio::io::duplex(512);
        tokio::spawn(async move {
            let mut req = [0u8; 256];
            let _ = tokio::io::AsyncReadExt::read(&mut server_io, &mut req).await;
            server_io
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            server_io.shutdown().await.unwrap();
        });
        assert!(matches!(
            resolve_over_http_stream(client_io, peer).await,
            Err(PeerLookupError::UnknownPeer)
        ));

        // 500 -> DaemonUnavailable
        let (client_io, mut server_io) = tokio::io::duplex(512);
        tokio::spawn(async move {
            let mut req = [0u8; 256];
            let _ = tokio::io::AsyncReadExt::read(&mut server_io, &mut req).await;
            server_io
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            server_io.shutdown().await.unwrap();
        });
        assert!(matches!(
            resolve_over_http_stream(client_io, peer).await,
            Err(PeerLookupError::DaemonUnavailable)
        ));
    }
}
