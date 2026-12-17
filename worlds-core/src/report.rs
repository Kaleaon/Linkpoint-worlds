use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use iroh::{SecretKey, Signature};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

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

/// Deliver a signed abuse report JSON payload via HTTP POST to a configured
/// curated directory or world host endpoint (e.g. `/v1/reports`).
pub async fn deliver_report_http(
    endpoint_addr: SocketAddr,
    path: &str,
    report: &SignedAbuseReport,
    timeout: Duration,
) -> Result<u16> {
    report.verify()?;
    let body = report.to_json_string()?;
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {endpoint_addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );

    let mut stream = tokio::time::timeout(timeout, TcpStream::connect(endpoint_addr))
        .await
        .map_err(|_| anyhow!("timed out connecting to report endpoint {endpoint_addr}"))??;

    tokio::time::timeout(timeout, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| anyhow!("timed out writing report request"))??;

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
