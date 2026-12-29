//! One small picture of a photo on its way to the server, and when it goes out a second time.
//!
//! Owns: which answers pass by themselves ([`goes_again`]) and the one wait before the second send. Must not: send a
//! third time, wait while a lock is held, or log an id.

use std::time::Duration;

use super::error_http_status;
use crate::api_client::{ApiClient, DesktopApiError};

/// How long after a refusal that passes a picture goes out again.
#[cfg(not(test))]
const AGAIN_AFTER: Duration = Duration::from_secs(3);
#[cfg(test)]
const AGAIN_AFTER: Duration = Duration::from_millis(10);

/// Send one sealed picture of a file (`variant`: "medium" or "large"). A server that could not take it at that moment,
/// or no answer, gets it once more a little later, when `still` says so; the second answer counts. The picture is the
/// same bytes in the same place, so a send that arrived twice changes nothing.
pub(crate) async fn send_picture(
    api: &ApiClient,
    file_id: &str,
    variant: &str,
    sealed: &[u8],
    still: impl Fn() -> bool,
) -> anyhow::Result<()> {
    let Err(error) = api.upload_thumbnail(file_id, variant, sealed).await else {
        return Ok(());
    };
    if !goes_again(&error) {
        return Err(error);
    }
    tokio::time::sleep(AGAIN_AFTER).await;
    // After a 429 the client's own pause comes first: the question is asked right before the send.
    api.pause_is_over().await;
    if !still() {
        return Err(error);
    }
    api.upload_thumbnail(file_id, variant, sealed).await
}

/// Whether the failure passes by itself: no answer, a 429 with a short wait, a server error. Never a policy refusal
/// (a ban, a wait of more than a minute) and never a full storage (507). Read from the chain, never from the text.
fn goes_again(error: &anyhow::Error) -> bool {
    let refused_for_now = error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<DesktopApiError>())
        .any(ApiClient::is_refused_for_now);
    if refused_for_now {
        return false;
    }
    match error_http_status(error) {
        None | Some(429) => true,
        Some(507) => false,
        Some(status) => (500..=599).contains(&status),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answered(status: u16, body: &str) -> anyhow::Error {
        DesktopApiError::HttpStatus {
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            snippet: body.to_string(),
            retry_after_secs: None,
        }
        .into()
    }

    #[test]
    fn what_goes_again() {
        for (status, body) in [(500, "{}"), (503, "{}"), (429, r#"{"retry_after":2}"#)] {
            assert!(goes_again(&answered(status, body)), "{status}");
        }
        for status in [400, 401, 404, 413, 507] {
            assert!(!goes_again(&answered(status, "{}")), "{status}");
        }
        assert!(!goes_again(&answered(429, r#"{"error":"banned"}"#)), "a ban");
        assert!(goes_again(&anyhow::anyhow!("no answer")), "no status at all");
    }
}
