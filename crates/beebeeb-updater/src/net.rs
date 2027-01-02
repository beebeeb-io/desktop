//! The https client (feature `net`). It speaks https only, follows no redirect, and sends nothing about the person:
//! a fixed user agent and, when resuming, a `Range` header.
//!
//! Proxies: reqwest's defaults, as the engine's own client uses: `HTTPS_PROXY`/`ALL_PROXY`/`NO_PROXY`, and on
//! Windows the system proxy from Internet Settings. TLS is the OS stack (Schannel on Windows), so a company's own
//! root certificate is honoured; what is installed is decided by the signatures, not by TLS.

use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::header::{CONTENT_RANGE, RANGE, USER_AGENT};

use crate::machine::{Http, Response, Unreachable};

/// One step of a request, its answer's head or one read of its body, may take this long (the blocking client bounds each
/// step, never the whole download). A download that stands still, as after a sleep or on another network, is cut and
/// goes on from where it stopped.
const STEP_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

pub struct HttpsClient {
    client: Client,
}

/// The rules every client of ours is built with: https only, no redirect followed, bounded waits.
fn builder() -> reqwest::blocking::ClientBuilder {
    Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(STEP_TIMEOUT)
}

impl HttpsClient {
    pub fn new() -> Result<Self, Unreachable> {
        builder().build().map(|client| Self { client }).map_err(|_| Unreachable)
    }

    /// The released client's rules, also trusting one root certificate made inside a test (the local TLS server's
    /// issuer). Test builds only; it adds a root and switches no check off. There is no "accept invalid
    /// certificates" path anywhere: `net_tests::the_released_client_refuses_a_certificate_it_was_not_told_to_trust`.
    #[cfg(test)]
    pub(crate) fn trusting(certificate_pem: &[u8]) -> Self {
        let root = reqwest::Certificate::from_pem(certificate_pem).expect("a test certificate");
        let client = builder()
            .add_root_certificate(root)
            .no_proxy()
            .build()
            .expect("a test client");
        Self { client }
    }
}

impl Http for HttpsClient {
    fn get(&mut self, url: &str, from: u64) -> Result<Response, Unreachable> {
        let mut request = self
            .client
            .get(url)
            .header(USER_AGENT, concat!("beebeeb-updater/", env!("CARGO_PKG_VERSION")));
        if from > 0 {
            request = request.header(RANGE, format!("bytes={from}-"));
        }
        let response = request.send().map_err(|_| Unreachable)?;
        let status = response.status().as_u16();
        let (offset, total) = if status == 206 {
            // `Content-Range: bytes <first>-<last>/<total>`. A 206 without a readable one is reported at an offset
            // no request asked for, so the machine refuses it.
            response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_content_range)
                .unwrap_or((u64::MAX, None))
        } else {
            (0, response.content_length())
        };
        Ok(Response {
            status,
            offset,
            total,
            body: Box::new(response),
        })
    }
}

fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let first = range.split_once('-')?.0.parse().ok()?;
    Some((first, total.parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::parse_content_range;

    #[test]
    fn reads_the_first_byte_and_the_total_of_a_content_range() {
        assert_eq!(
            parse_content_range("bytes 4096-13134242/13134243"),
            Some((4096, Some(13134243)))
        );
        assert_eq!(parse_content_range("bytes 4096-8191/*"), Some((4096, None)));
        assert_eq!(parse_content_range("items 0-1/2"), None);
        assert_eq!(parse_content_range("bytes */100"), None);
    }
}
