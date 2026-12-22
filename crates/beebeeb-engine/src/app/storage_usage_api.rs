//! Storage use and quota from the server, for the engine handle.

use super::settings_api::{transport_kind, AccountCallError};
use super::{CredentialStores, Engine};

impl<C: CredentialStores> Engine<C> {
    /// Storage use and quota from the server (`/api/v1/billing/usage`).
    pub fn storage_info(&self) -> Result<(i64, i64), AccountCallError> {
        let token = self.session_token().map_err(|_| AccountCallError::NotSignedIn)?;
        self.runtime.block_on(async {
            #[derive(serde::Deserialize)]
            struct Usage {
                used_bytes: i64,
                quota_bytes: i64,
            }
            let resp = self
                .client
                .get(format!("{}/api/v1/billing/usage", self.config.api_base))
                .bearer_auth(token.as_str())
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|error| transport_kind(&error))?;
            let usage: Usage = resp.json().await.map_err(|error| transport_kind(&error))?;
            Ok((usage.used_bytes.max(0), usage.quota_bytes.max(0)))
        })
    }
}
