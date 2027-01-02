//! `GET /api/v1/folder-digests`: one page of a folder's children with their digests (folder digest v1).
//!
//! Owns: reading the endpoint's answers into [`DigestsAnswer`], the one place that tells "this server has no
//! digests" (any other 404, a 405) from "this folder is gone" (404 `folder_not_found`) and "not yet" (503
//! `digests_not_ready` with `Retry-After`). Must not: walk a tree (see `crate::folder_digest`) or log an id.
//! Retries: the client's usual policy (`headers`: the shared 429 pause, bounded transport/502/504 retries); a 503
//! `digests_not_ready` is an answer, not a retry, so its `Retry-After` reaches the caller. A 429 that is a policy
//! refusal (`is_policy_refusal`: a ban, or a wait above 60 s) comes back at once as the 429 error, never resent.

use super::*;
use beebeeb_types::folder_digest::FolderDigestPage;

/// What the server answered to one digests request.
#[derive(Debug)]
pub enum DigestsAnswer {
    /// 200: one page.
    Page(FolderDigestPage),
    /// 404 `folder_not_found`: an unknown id, a file, a trashed folder or one the caller may not read.
    FolderGone,
    /// 503 `digests_not_ready`: the account's digests are not computed yet; ask again after this many seconds.
    NotReady { retry_after_secs: u64 },
    /// Any other 404, or a 405: a server without digests. The caller lists the old way.
    Unsupported,
}

/// The wait a `digests_not_ready` answer without a usable `Retry-After` gets.
pub const NOT_READY_DEFAULT_RETRY_SECS: u64 = 30;

/// The longest the body of a 429 is waited for before the pause starts from the header alone (as in `client.rs`).
const RATE_BODY_WAIT: Duration = Duration::from_secs(2);

/// The `error` code of a JSON error body, if it has one.
fn error_code(body: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()?
        .get("error")?
        .as_str()
        .map(str::to_string)
}

impl ApiClient {
    /// A non-2xx answer as the client's usual error (`HTTP <status>: <snippet>`).
    async fn status_error(resp: reqwest::Response) -> anyhow::Error {
        match Self::check_status(resp).await {
            Err(e) => e.into(),
            Ok(resp) => anyhow::anyhow!("HTTP {}", resp.status()),
        }
    }

    pub(super) fn folder_digests_url(&self, folder_id: Option<&str>, cursor: Option<&str>, limit: u32) -> String {
        let mut query = Vec::new();
        if let Some(folder_id) = folder_id {
            query.push(format!("folder_id={}", encode(folder_id)));
        }
        if let Some(cursor) = cursor {
            query.push(format!("cursor={}", encode(cursor)));
        }
        query.push(format!("limit={limit}"));
        self.url(&format!("/api/v1/folder-digests?{}", query.join("&")))
    }

    /// `GET /api/v1/folder-digests?folder_id=&cursor=&limit=`. `folder_id` None = the account's root; `limit` 0 =
    /// the digest only (0..=1000). Transport failures, a 429 or 5xx the retries did not clear, a policy refusal (a
    /// 429 `DesktopApiError::HttpStatus` whose wait [`ApiClient::rate_limited_wait`] reads) and any other non-2xx
    /// are an `Err`.
    pub async fn folder_digests(
        &self,
        folder_id: Option<&str>,
        cursor: Option<&str>,
        limit: u32,
    ) -> anyhow::Result<DigestsAnswer> {
        let url = self.folder_digests_url(folder_id, cursor, limit);
        let mut attempt: u32 = 0;
        let mut transport_attempt: u32 = 0;
        let mut held: Option<reqwest::Response> = None;
        loop {
            self.rate_pause.wait().await;
            let request = self
                .client
                .get(&url)
                .header("Authorization", format!("Bearer {}", self.token))
                .build()?;
            let resp = match self.client.execute(request).await {
                Ok(resp) => resp,
                Err(e) => {
                    if let Some(old) = held.take() {
                        return Err(Self::status_error(old).await);
                    }
                    if let Some(wait) = transport_retry_decision(
                        transport_attempt,
                        e.is_connect(),
                        e.is_timeout() || e.is_request(),
                        true,
                    ) {
                        tokio::time::sleep(wait).await;
                        transport_attempt += 1;
                        continue;
                    }
                    self.link.note_reqwest_error(&e, now_unix_secs() as i64);
                    return Err(DesktopApiError::from(e).into());
                }
            };
            self.link.note_status(resp.status(), now_unix_secs() as i64);
            let status = resp.status().as_u16();
            if status != 429 {
                self.rate_pause.answered();
            }
            match status {
                200..=299 => return Ok(DigestsAnswer::Page(resp.json::<FolderDigestPage>().await?)),
                405 => return Ok(DigestsAnswer::Unsupported),
                404 => {
                    let body = resp.text().await.unwrap_or_default();
                    return Ok(match error_code(&body).as_deref() {
                        Some("folder_not_found") => DigestsAnswer::FolderGone,
                        _ => DigestsAnswer::Unsupported,
                    });
                }
                502..=504 => {
                    let retry_after = header_secs(resp.headers(), reqwest::header::RETRY_AFTER.as_str());
                    if status == 503 {
                        let body = resp.text().await.unwrap_or_default();
                        if error_code(&body).as_deref() == Some("digests_not_ready") {
                            return Ok(DigestsAnswer::NotReady {
                                retry_after_secs: retry_after.unwrap_or(NOT_READY_DEFAULT_RETRY_SECS),
                            });
                        }
                        let snippet: String = body.chars().take(300).collect();
                        if let Some(wait) = transport_retry_decision(transport_attempt, false, true, true) {
                            tokio::time::sleep(wait).await;
                            transport_attempt += 1;
                            continue;
                        }
                        return Err(DesktopApiError::HttpStatus {
                            status: reqwest::StatusCode::SERVICE_UNAVAILABLE,
                            snippet,
                            retry_after_secs: retry_after,
                        }
                        .into());
                    }
                    if let Some(wait) = transport_retry_decision(transport_attempt, false, true, true) {
                        tokio::time::sleep(wait).await;
                        transport_attempt += 1;
                        held = Some(resp);
                        continue;
                    }
                    return Err(Self::status_error(resp).await);
                }
                429 => {
                    // The wait is the larger of the `Retry-After` header and the body's `retry_after`, as in
                    // `client.rs`. The body is a few bytes of JSON; one that does not arrive must not hold the pause.
                    let header = header_secs(resp.headers(), reqwest::header::RETRY_AFTER.as_str());
                    let body = tokio::time::timeout(RATE_BODY_WAIT, resp.text())
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or_default();
                    let in_body = super::client::body_retry_after(&body);
                    let hint = header.max(in_body);
                    let status = reqwest::StatusCode::TOO_MANY_REQUESTS;
                    if is_policy_refusal(hint, &body) {
                        // A ban, or a wait above 60 s: no pause, no sleep, not sent again. The wait travels in the
                        // snippet (`ApiClient::rate_limited_wait` reads it), also when only the header carried it.
                        let snippet = match hint {
                            Some(secs) if in_body != hint => {
                                let error = if is_banned(&body) { "banned" } else { "rate_limited" };
                                serde_json::json!({ "error": error, "retry_after": secs }).to_string()
                            }
                            _ => body.chars().take(300).collect(),
                        };
                        return Err(DesktopApiError::HttpStatus { status, snippet, retry_after_secs: hint }.into());
                    }
                    // Everyone waits (the loop's next turn included); the GET is sent again a bounded number of times.
                    self.rate_pause.refused(hint);
                    if attempt >= MAX_429_RETRIES {
                        let snippet: String = body.chars().take(300).collect();
                        return Err(DesktopApiError::HttpStatus { status, snippet, retry_after_secs: hint }.into());
                    }
                    attempt += 1;
                }
                _ => {
                    return Err(Self::status_error(resp).await);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Serve each raw response in turn, one per connection, then stop. Returns the base URL and a count of requests.
    fn scripted_server(script: Vec<String>) -> (String, std::sync::Arc<AtomicUsize>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        std::thread::spawn(move || {
            for raw in script {
                let Ok((mut stream, _)) = listener.accept() else { return };
                counter.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(raw.as_bytes());
            }
        });
        (url, hits)
    }

    fn raw(status: &str, retry_after_header: Option<u64>, body: &str) -> String {
        let header = retry_after_header.map_or(String::new(), |secs| format!("retry-after: {secs}\r\n"));
        format!(
            "HTTP/1.1 {status}\r\n{header}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn too_many(retry_after_header: Option<u64>, body: &str) -> String {
        raw("429 Too Many Requests", retry_after_header, body)
    }

    fn folder_gone() -> String {
        raw("404 Not Found", None, r#"{"error":"folder_not_found"}"#)
    }

    fn run_async<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    /// A client of its own account (the token), so no other test shares its pause.
    fn client(base: String, token: &str) -> ApiClient {
        ApiClient::new(base, token.into(), [0u8; 32])
    }

    #[test]
    fn digest_429_with_retry_after_400_returns_at_once() {
        for (i, (refusal, wait)) in [
            (
                too_many(None, r#"{"error":"rate_limited","retry_after":400}"#),
                Some(400),
            ),
            (too_many(Some(400), "{}"), Some(400)),
            (
                too_many(Some(3), r#"{"error":"rate_limited","retry_after":400}"#),
                Some(400),
            ),
            (too_many(Some(5), r#"{"error":"banned"}"#), Some(5)),
            (too_many(None, r#"{"error":"banned"}"#), None),
        ]
        .into_iter()
        .enumerate()
        {
            // An ordinary 429 would be sent again; the second answer is there to be counted.
            let (base, hits) = scripted_server(vec![refusal.clone(), folder_gone()]);
            let client = client(base, &format!("digest-policy-{i}"));
            let started = std::time::Instant::now();
            let err = run_async(client.folder_digests(Some("f1"), None, 0)).unwrap_err();
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "{refusal}: {:?}",
                started.elapsed()
            );
            let api = err.downcast_ref::<DesktopApiError>().expect("the client's own error");
            assert!(
                matches!(api, DesktopApiError::HttpStatus { status, .. } if status.as_u16() == 429),
                "{api}"
            );
            assert_eq!(ApiClient::rate_limited_wait(api), wait, "{api}");
            assert_eq!(hits.load(Ordering::SeqCst), 1, "never sent again: {refusal}");
            // Nobody sleeps through it: no pause runs, and the streak did not move.
            let state = client.rate_pause.state.lock().unwrap();
            assert!(state.until.is_none(), "{refusal}");
            assert_eq!(state.streak, 0, "{refusal}");
        }
    }

    #[test]
    fn digest_429_with_retry_after_3_waits_on_the_shared_pause_and_is_resent_once() {
        // The wait is in the body only: the header alone would give the 2 s floor.
        let refusal = too_many(None, r#"{"error":"rate_limited","retry_after":3}"#);
        let (base, hits) = scripted_server(vec![refusal, folder_gone(), folder_gone()]);
        let account = "digest-pause";
        let client = client(base.clone(), account);
        // Another client of the same account: it holds the same pause.
        let other = ApiClient::new(base, account.into(), [0u8; 32]);
        let started = std::time::Instant::now();
        let (answer, paused_until) = run_async(async {
            let call = client.folder_digests(Some("f1"), None, 0);
            let peek = async {
                tokio::time::sleep(Duration::from_millis(1000)).await;
                let state = other.rate_pause.state.lock().unwrap();
                (state.until, state.streak)
            };
            tokio::join!(call, peek)
        });
        let waited = started.elapsed();
        assert!(matches!(answer.unwrap(), DigestsAnswer::FolderGone));
        assert_eq!(hits.load(Ordering::SeqCst), 2, "one refusal, one resend");
        // 3 s from the body plus at most 25 % jitter, not the 2 s floor.
        assert!(waited >= Duration::from_millis(2950), "{waited:?}");
        assert!(waited < Duration::from_secs(6), "{waited:?}");
        // The pause was the account's shared one, and the answer ended the streak.
        let (until, streak) = paused_until;
        assert!(until.is_some(), "the shared pause ran");
        assert_eq!(streak, 1);
        assert_eq!(client.rate_pause.state.lock().unwrap().streak, 0);
    }
}
