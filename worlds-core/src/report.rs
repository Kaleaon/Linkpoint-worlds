use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use iroh::{SecretKey, Signature};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use url::Url;

use crate::safety::{format_ed25519_key, parse_ed25519_key};

/// Whether an abuse report targets a listed world or an individual peer key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportTargetType {
    World,
    Peer,
}

impl ReportTargetType {
    pub fn wire_name(self) -> &'static str {
        match self {
            ReportTargetType::World => "world",
            ReportTargetType::Peer => "peer",
        }
    }
}

/// Structured abuse report categories matching `world-format`'s `ReportCategory`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportCategory {
    Harassment,
    MisratedContent,
    MaliciousAsset,
    Spam,
    Other,
}

impl ReportCategory {
    pub fn wire_name(self) -> &'static str {
        match self {
            ReportCategory::Harassment => "harassment",
            ReportCategory::MisratedContent => "misrated_content",
            ReportCategory::MaliciousAsset => "malicious_asset",
            ReportCategory::Spam => "spam",
            ReportCategory::Other => "other",
        }
    }
}

/// Ed25519-signed abuse report payload matching `SignedAbuseReport` in `world-format`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedAbuseReport {
    pub version: u32,
    pub reporter_key: String,
    pub target_type: ReportTargetType,
    pub target_id: String,
    pub category: ReportCategory,
    pub notes: String,
    pub timestamp_ms: u64,
    pub signature: String,
}

impl SignedAbuseReport {
    /// Canonical domain-separated signing message (identical to `world-format`'s Kotlin implementation).
    pub fn canonical_signing_message(&self) -> String {
        format!(
            "linkpoint-abuse-report-v{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.version,
            self.reporter_key,
            self.target_type.wire_name(),
            self.target_id,
            self.category.wire_name(),
            self.timestamp_ms,
            self.notes
        )
    }

    /// Construct and sign an abuse report with the reporter's Ed25519 `SecretKey`.
    pub fn sign(
        reporter_secret: &SecretKey,
        target_type: ReportTargetType,
        target_id: impl Into<String>,
        category: ReportCategory,
        notes: impl Into<String>,
        timestamp_ms: u64,
    ) -> Result<Self> {
        let target_id = target_id.into();
        if target_id.trim().is_empty() {
            bail!("abuse report target_id must not be blank");
        }
        if timestamp_ms == 0 {
            bail!("abuse report timestamp_ms must be positive");
        }
        let reporter_key = format_ed25519_key(reporter_secret.public());
        let mut report = Self {
            version: 1,
            reporter_key,
            target_type,
            target_id,
            category,
            notes: notes.into(),
            timestamp_ms,
            signature: String::new(),
        };
        let msg = report.canonical_signing_message();
        let sig = reporter_secret.sign(msg.as_bytes());
        report.signature = URL_SAFE_NO_PAD.encode(sig.to_bytes());
        Ok(report)
    }

    /// Verify the Ed25519 signature and structural validity of this report.
    pub fn verify(&self) -> Result<()> {
        if self.version != 1 {
            bail!("unsupported abuse report version {}", self.version);
        }
        if self.target_id.trim().is_empty() {
            bail!("abuse report target_id is blank");
        }
        if self.timestamp_ms == 0 {
            bail!("abuse report timestamp_ms must be positive");
        }
        let pubkey = parse_ed25519_key(&self.reporter_key)?;
        let sig_bytes = URL_SAFE_NO_PAD
            .decode(&self.signature)
            .context("invalid base64url signature")?;
        let sig_arr: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| anyhow!("Ed25519 signature must be 64 bytes"))?;
        let sig = Signature::from_bytes(&sig_arr);
        let msg = self.canonical_signing_message();
        pubkey
            .verify(msg.as_bytes(), &sig)
            .map_err(|e| anyhow!("Ed25519 signature verification failed: {e}"))?;
        Ok(())
    }

    pub fn to_json_string(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    pub fn from_json_str(raw: &str) -> Result<Self> {
        Ok(serde_json::from_str(raw)?)
    }
}

fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    trimmed
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

async fn write_and_parse_http_post<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    host_header: &str,
    path_and_query: &str,
    body: &str,
    timeout: Duration,
) -> Result<u16> {
    let req = format!(
        "POST {path_and_query} HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );

    tokio::time::timeout(timeout, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| anyhow!("timed out writing report request"))??;
    tokio::time::timeout(timeout, stream.flush())
        .await
        .map_err(|_| anyhow!("timed out flushing report request"))??;

    let mut resp = Vec::new();
    tokio::time::timeout(timeout, stream.read_to_end(&mut resp))
        .await
        .map_err(|_| anyhow!("timed out reading report response"))??;

    let resp_str = String::from_utf8_lossy(&resp);
    let status_line = resp_str
        .lines()
        .next()
        .ok_or_else(|| anyhow!("empty HTTP response from report endpoint"))?;
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| anyhow!("malformed HTTP status line: '{status_line}'"))?
        .parse()
        .context("invalid HTTP status code")?;

    if !(200..300).contains(&status_code) {
        bail!("report endpoint returned HTTP {status_code}: {status_line}");
    }
    Ok(status_code)
}

/// Deliver a signed abuse report JSON payload over HTTPS with full TLS certificate and hostname
/// verification. Plaintext `http://` is permitted only for loopback hosts (`localhost`,
/// `127.0.0.1`, `::1`) and rejected for all non-loopback hosts.
pub async fn deliver_report_https(
    endpoint_url: &str,
    report: &SignedAbuseReport,
    timeout: Duration,
) -> Result<u16> {
    deliver_report_https_with_root_certs(endpoint_url, report, timeout, None).await
}

/// Deliver a signed abuse report over HTTPS using an optional custom [`RootCertStore`]
/// (useful for enterprise CAs or local TLS integration tests) in addition to WebPKI roots.
pub async fn deliver_report_https_with_root_certs(
    endpoint_url: &str,
    report: &SignedAbuseReport,
    timeout: Duration,
    custom_roots: Option<RootCertStore>,
) -> Result<u16> {
    report.verify()?;
    let url = Url::parse(endpoint_url)
        .with_context(|| format!("invalid report endpoint URL '{endpoint_url}'"))?;
    let scheme = url.scheme();
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("report endpoint URL missing host: '{endpoint_url}'"))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| anyhow!("report endpoint URL missing port: '{endpoint_url}'"))?;

    let use_tls = match scheme {
        "https" => true,
        "http" => {
            if !is_loopback_host(host) {
                bail!(
                    "refusing plaintext HTTP abuse report delivery to non-loopback host '{host}'; use https://"
                );
            }
            false
        }
        other => bail!("unsupported report endpoint scheme '{other}' (expected https)"),
    };

    let path_and_query = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    };
    let host_header = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };
    let body = report.to_json_string()?;

    let lookup_target = format!("{host}:{port}");
    let addrs: Vec<SocketAddr> =
        tokio::time::timeout(timeout, tokio::net::lookup_host(&lookup_target))
            .await
            .map_err(|_| anyhow!("timed out resolving report endpoint '{lookup_target}'"))??
            .collect();
    if addrs.is_empty() {
        bail!("failed to resolve report endpoint host '{lookup_target}'");
    }

    let tcp = tokio::time::timeout(timeout, TcpStream::connect(addrs.as_slice()))
        .await
        .map_err(|_| anyhow!("timed out connecting to report endpoint '{lookup_target}'"))??;

    if use_tls {
        let root_store = match custom_roots {
            Some(store) => store,
            None => {
                let mut store = RootCertStore::empty();
                store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                store
            }
        };
        let tls_config = ClientConfig::builder_with_provider(iroh_relay::tls::default_provider())
            .with_safe_default_protocol_versions()
            .context("failed to configure TLS protocol versions")?
            .with_root_certificates(root_store)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(tls_config));
        let clean_host = host.trim_start_matches('[').trim_end_matches(']');
        let server_name = ServerName::try_from(clean_host.to_string())
            .map_err(|_| anyhow!("invalid TLS server name '{clean_host}'"))?;
        let tls_stream = tokio::time::timeout(timeout, connector.connect(server_name, tcp))
            .await
            .map_err(|_| anyhow!("timed out completing TLS handshake with '{clean_host}'"))?
            .with_context(|| {
                format!("TLS certificate/hostname verification failed for '{clean_host}'")
            })?;
        write_and_parse_http_post(tls_stream, &host_header, &path_and_query, &body, timeout).await
    } else {
        write_and_parse_http_post(tcp, &host_header, &path_and_query, &body, timeout).await
    }
}

/// Deliver a signed abuse report JSON payload to a loopback `SocketAddr` via HTTP POST.
/// Non-loopback addresses are rejected; use [`deliver_report_https`] with an `https://` URL.
pub async fn deliver_report_http(
    endpoint_addr: SocketAddr,
    path: &str,
    report: &SignedAbuseReport,
    timeout: Duration,
) -> Result<u16> {
    let normalized_path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let url = format!("http://{endpoint_addr}{normalized_path}");
    deliver_report_https(&url, report, timeout).await
}
