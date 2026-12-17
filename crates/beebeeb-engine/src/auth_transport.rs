//! Sends one core `auth_flow` request over reqwest and hands the answer back. The base URL, the session token and the
//! confirm token stay here, in Rust.
use beebeeb_core::auth_flow::{HttpRequest, HttpResponse, Method, RequestAuth};

/// A network failure (no answer at all): the UI's offline message.
pub const OFFLINE: &str = "offline";

/// The server was reached through a gateway that answered the API behind it is down (502, 503, 504), or a sign-in
/// stalled behind one: this computer is online and Beebeeb is not reachable. The screens say "Beebeeb can't be reached",
/// which is not "you're offline" ([`OFFLINE`], a request that got no answer at all).
pub const UNREACHABLE: &str = "unreachable";

/// [`client_for`] the process's API base ([`crate::runner::api_base_url`]): the client [`send`] goes with.
pub fn client() -> Result<reqwest::Client, String> {
    client_for(&crate::runner::api_base_url())
}

/// The client for the auth requests to `api_base`, with its proxy rule (`api_client::api_base_client_builder`: a
/// plain-http base on this computer never goes through a proxy).
pub fn client_for(api_base: &str) -> Result<reqwest::Client, String> {
    crate::api_client::api_base_client_builder(api_base)
        // A stuck request ends after 30 s with the offline message (DW-A18).
        .timeout(std::time::Duration::from_secs(30))
        .default_headers(crate::api_client::provenance_headers())
        .build()
        .map_err(|_| OFFLINE.to_string())
}

/// Send `req`; `session` is put on a [`RequestAuth::Session`] request. A body that is not JSON reads as `Null`; the
/// body is never logged or passed on.
pub async fn send(client: &reqwest::Client, session: Option<&str>, req: HttpRequest) -> Result<HttpResponse, String> {
    send_to(&crate::runner::api_base_url(), client, session, req).await
}

/// [`send`] to a given API base (no trailing slash): for a caller that holds its base instead of reading the
/// process's.
pub async fn send_to(
    api_base: &str,
    client: &reqwest::Client,
    session: Option<&str>,
    req: HttpRequest,
) -> Result<HttpResponse, String> {
    send_to_within(api_base, client, session, req, None).await
}

/// [`send_to`] with its own timeout for this one request instead of the client's 30 s (a call that legitimately takes
/// longer, like the bulk delete from Trash).
pub async fn send_to_within(
    api_base: &str,
    client: &reqwest::Client,
    session: Option<&str>,
    req: HttpRequest,
    timeout: Option<std::time::Duration>,
) -> Result<HttpResponse, String> {
    let url = format!("{api_base}{}", req.path);
    let mut builder = match req.method {
        Method::Get => client.get(&url),
        Method::Post => client.post(&url),
        Method::Delete => client.delete(&url),
        Method::Put => client.put(&url),
        Method::Patch => client.patch(&url),
    };
    if req.auth == RequestAuth::Session {
        let token = session.ok_or_else(|| "locked".to_string())?;
        builder = builder.bearer_auth(token);
    }
    // Core v0.2.8: the confirm token is not a field outside core; the transport reads only the header value, set on
    // the one request that spends it.
    if let Some(confirm) = req.confirm_token_header() {
        builder = builder.header("X-Confirm-Token", confirm);
    }
    if let Some(body) = req.body.as_ref() {
        builder = builder.json(body);
    }
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    let resp = builder.send().await.map_err(|_| OFFLINE.to_string())?;
    let status = resp.status().as_u16();
    let retry_after_secs = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let text = zeroize::Zeroizing::new(resp.text().await.unwrap_or_default());
    Ok(HttpResponse::from_text(status, &text, retry_after_secs))
}
