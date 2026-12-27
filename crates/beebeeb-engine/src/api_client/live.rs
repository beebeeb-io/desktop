//! The live line: the stream on which the server says that something changed.
//!
//! Owns: the key that opens it, the request that opens it, and cutting its bytes into what they mean for this computer.
//! Must not: apply a change, or log anything that came over it. Tests: `api_client/tests/live.rs`.

use std::time::Duration;

/// What one event of the live line means for this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Said {
    /// The change log has something new.
    Change,
    /// Something that is not in this account's change log: what others share with it.
    Shares,
}

/// The most bytes of one line that are kept. A longer one says that something changed, and is not read further.
const LINE_CAP: usize = 64 * 1024;
/// The server says something every 30 s: a line that is silent this long is dead.
const SILENT: Duration = Duration::from_secs(75);
const TOKEN_PATH: &str = "/api/v1/sync/stream-token";
const STREAM_PATH: &str = "/api/v1/sync/stream";
/// The header that carries the key of the line.
const TOKEN_HEADER: &str = "x-stream-token";

/// Cuts the bytes of the live line into its lines. Nothing of a line is kept once it is read, and nothing is logged.
#[derive(Default)]
pub(crate) struct LiveLines {
    line: Vec<u8>,
    is_too_long: bool,
}

#[derive(serde::Deserialize)]
struct Head {
    seq_id: Option<i64>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl LiveLines {
    /// Takes what arrived; what it says, at most one of each, [`Said::Change`] first.
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Vec<Said> {
        let (mut has_change, mut has_shares) = (false, false);
        for &byte in bytes {
            if byte == b'\n' {
                if self.line.last() == Some(&b'\r') {
                    self.line.pop();
                }
                match said_by(&self.line, self.is_too_long) {
                    Some(Said::Change) => has_change = true,
                    Some(Said::Shares) => has_shares = true,
                    None => {}
                }
                self.line.clear();
                self.is_too_long = false;
            } else if self.line.len() < LINE_CAP {
                self.line.push(byte);
            } else {
                self.is_too_long = true;
            }
        }
        let mut said = Vec::new();
        if has_change {
            said.push(Said::Change);
        }
        if has_shares {
            said.push(Said::Shares);
        }
        said
    }
}

/// What one whole line says. A `data` line that is not understood counts as a change: asking once too often costs one
/// small request.
fn said_by(line: &[u8], is_too_long: bool) -> Option<Said> {
    let data = line.strip_prefix(b"data:")?;
    if is_too_long {
        return Some(Said::Change);
    }
    let data = data.strip_prefix(b" ").unwrap_or(data);
    let Ok(head) = serde_json::from_slice::<Head>(data) else {
        return Some(Said::Change);
    };
    if head.seq_id.is_some() {
        return Some(Said::Change);
    }
    match head.kind.as_deref() {
        Some(kind) if kind.starts_with("file.") => Some(Said::Change),
        Some(kind) if kind.starts_with("share.") || kind == "notification.created" => Some(Said::Shares),
        _ => None,
    }
}

impl super::ApiClient {
    /// A key for one live line. It opens the line and nothing else, for an hour.
    pub(crate) async fn stream_token(&self) -> super::ApiResult<zeroize::Zeroizing<String>> {
        #[derive(serde::Deserialize)]
        struct Minted {
            stream_token: String,
        }
        // Sent once, and how it went is not noted in the link's health either: the line is tried again by itself.
        self.rate_pause.wait().await;
        let resp = self
            .client
            .post(self.url(TOKEN_PATH))
            .header("Authorization", format!("Bearer {}", self.token))
            .send()
            .await?;
        let resp = Self::check_status(resp).await?;
        Ok(zeroize::Zeroizing::new(resp.json::<Minted>().await?.stream_token))
    }

    /// Opens the live line. A line that says nothing for [`SILENT`] is dead: the server says something every 30 s.
    ///
    /// It carries the key of the line and no `Authorization`, and how it went is not noted in the link's health: a
    /// network that lets every request through but not a long one is no line that is gone.
    pub(crate) async fn open_live_line(&self, token: &str) -> super::ApiResult<reqwest::Response> {
        let mut key =
            reqwest::header::HeaderValue::from_str(token).map_err(|_| super::DesktopApiError::BodyShape {
                path: TOKEN_PATH.into(),
                detail: "the answer is no header value".into(),
            })?;
        key.set_sensitive(true);
        // No total timeout: the line stays open for as long as it says something.
        let http = super::api_base_client_builder(&self.base_url)
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(SILENT)
            .default_headers(super::provenance_headers())
            .build()
            .expect("reqwest client");
        self.rate_pause.wait().await;
        let resp = http.get(self.url(STREAM_PATH)).header(TOKEN_HEADER, key).send().await?;
        Self::check_status(resp).await
    }
}
