//! Optional independent submission routes. Receipts still come from the reader.
use base64::Engine;
use serde::Deserialize;
use solana_transaction::Signature;

/// A bounded reusable HTTP connection pool. URLs are never rendered in errors.
#[derive(Clone)]
pub(super) struct Endpoint {
    client: reqwest::Client,
    url: reqwest::Url,
    /// A block-engine access key, sent as `x-jito-auth`. Never rendered.
    auth: Option<reqwest::header::HeaderValue>,
}

impl Endpoint {
    pub fn new(url: &str) -> Result<Self, String> {
        let url = reqwest::Url::parse(url).map_err(|_| "invalid submission endpoint")?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return Err("submission endpoint requires HTTP(S) host".into());
        }
        if url.fragment().is_some() {
            return Err("submission endpoint cannot contain a fragment".into());
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(super::delivery::REQUEST_WITHIN)
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .build()
            .map_err(|_| "cannot build submission client")?;
        Ok(Self {
            client,
            url,
            auth: None,
        })
    }

    /// A block engine's bundle endpoint: HTTPS only. A signed, tipped
    /// transaction travels to it, and nowhere else; `auth`, a whitelisted
    /// access key (a UUID), goes with each bundle as `x-jito-auth`.
    pub fn bundle(url: &str, auth: Option<&str>) -> Result<Self, String> {
        let parsed = reqwest::Url::parse(url).map_err(|_| "invalid bundle endpoint")?;
        if parsed.scheme() != "https" {
            return Err("a bundle endpoint must be https".into());
        }
        let auth = auth
            .map(|key| {
                let is_uuid = key.len() == UUID_CHARS
                    && key.chars().enumerate().all(|(index, c)| match index {
                        8 | 13 | 18 | 23 => c == '-',
                        _ => c.is_ascii_hexdigit(),
                    });
                if !is_uuid {
                    return Err("a block-engine access key is a UUID");
                }
                let mut value = reqwest::header::HeaderValue::from_str(key)
                    .map_err(|_| "a block-engine access key is a UUID")?;
                value.set_sensitive(true);
                Ok(value)
            })
            .transpose()?;
        Ok(Self {
            auth,
            ..Self::new(url)?
        })
    }

    async fn warm(&self) -> Result<(), String> {
        // A JSON-RPC method error still warms HTTP/TLS. This probe establishes
        // connectivity only, never route eligibility or transaction acceptance.
        let mut response = self
            .client
            .post(self.url.clone())
            .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"getHealth","params":[]}))
            .send()
            .await
            .map_err(|_| "submission warm request failed")?;
        let mut remaining = 4096_usize;
        for _ in 0..4096 {
            let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| "submission warm response failed")?
            else {
                return Ok(());
            };
            remaining = remaining
                .checked_sub(chunk.len())
                .ok_or("submission warm response exceeds limit")?;
        }
        Err("submission warm chunk limit exceeded".into())
    }

    pub async fn send(&self, wire: &[u8], expected: Signature) -> Result<(), String> {
        assert!(!wire.is_empty() && wire.len() <= WIRE_BYTES_MAX);
        let body = serde_json::json!({
            "jsonrpc":"2.0", "id":1, "method":"sendTransaction",
            "params":[base64::engine::general_purpose::STANDARD.encode(wire), {
                "encoding":"base64", "skipPreflight":true, "maxRetries":0
            }]
        });
        acknowledgment(&self.call(&body).await?, expected)
    }

    /// One transaction as a bundle (`sendBundle`, the Jito-compatible form a
    /// Harmonic block engine takes too): the builder drops it if it reverts.
    /// The acknowledgment is the bundle's id, not the transaction's signature.
    pub async fn send_bundle(&self, wire: &[u8]) -> Result<String, String> {
        assert!(!wire.is_empty() && wire.len() <= WIRE_BYTES_MAX);
        let body = serde_json::json!({
            "jsonrpc":"2.0", "id":1, "method":"sendBundle",
            "params":[[base64::engine::general_purpose::STANDARD.encode(wire)], {"encoding":"base64"}]
        });
        bundle_acknowledgment(&self.call(&body).await?)
    }

    /// POST `body` and read a bounded reply: an acknowledgment is tiny, so
    /// provider pages and large errors are refused.
    async fn call(&self, body: &serde_json::Value) -> Result<Vec<u8>, String> {
        let mut request = self.client.post(self.url.clone()).json(body);
        if let Some(auth) = &self.auth {
            request = request.header("x-jito-auth", auth.clone());
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| "submission HTTP request failed")?;
        let status = response.status();
        let bytes = read_bounded(&mut response).await?;
        if !status.is_success() {
            // The refusal's reason, from a closed set: the provider's own
            // words are never echoed into logs or journals.
            return Err(format!(
                "submission HTTP status {}: {}",
                status.as_u16(),
                Refusal::of(&bytes).describe()
            ));
        }
        Ok(bytes)
    }
}

/// Read a reply up to [`BODY_BYTES_MAX`]; larger is refused.
async fn read_bounded(response: &mut reqwest::Response) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|size| size > BODY_BYTES_MAX as u64)
    {
        return Err("submission response exceeds limit".into());
    }
    let mut bytes = Vec::with_capacity(256);
    for _ in 0..CHUNKS_MAX {
        let chunk = response
            .chunk()
            .await
            .map_err(|_| "submission response failed")?;
        let Some(chunk) = chunk else {
            return Ok(bytes);
        };
        if chunk.len() > BODY_BYTES_MAX.saturating_sub(bytes.len()) {
            return Err("submission response exceeds limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Err("submission response chunk limit exceeded".into())
}

/// Why a provider refused a submission, read from its JSON-RPC error
/// message. A closed set, so an operator can tell a stale blockhash from a
/// rate limit without the provider's text reaching the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// The transaction's blockhash had expired, or was about to, by the
    /// provider's own view of the chain.
    ExpiredBlockhash,
    /// The transaction already landed, or the bundle was already sent.
    AlreadyProcessed,
    /// The bundle pays no tip the provider accepts.
    Tip,
    /// The provider throttled this sender.
    RateLimited,
    /// The provider couldn't read the transaction.
    Malformed,
    /// A message none of the above matches, or no JSON-RPC error at all.
    Unclassified,
}

impl Refusal {
    fn of(bytes: &[u8]) -> Self {
        let Ok(reply) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            return Self::Unclassified;
        };
        let Some(message) = reply
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(serde_json::Value::as_str)
        else {
            return Self::Unclassified;
        };
        let message = message.to_ascii_lowercase();
        if message.contains("blockhash") {
            Self::ExpiredBlockhash
        } else if message.contains("already processed")
            || message.contains("already been processed")
        {
            Self::AlreadyProcessed
        } else if message.contains("tip") {
            Self::Tip
        } else if message.contains("rate limit") || message.contains("congested") {
            Self::RateLimited
        } else if message.contains("deserialize") || message.contains("decode") {
            Self::Malformed
        } else {
            Self::Unclassified
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Self::ExpiredBlockhash => "expired blockhash",
            Self::AlreadyProcessed => "already processed",
            Self::Tip => "tip refused",
            Self::RateLimited => "rate limited",
            Self::Malformed => "malformed transaction",
            Self::Unclassified => "unclassified refusal",
        }
    }
}

/// A UUID's text form: 32 hex digits and 4 hyphens.
const UUID_CHARS: usize = 36;
/// A transaction's wire size limit: v1's (SIMD-0385). The builder and the
/// risk transport hold legacy and v0 to their 1,232 bytes.
const WIRE_BYTES_MAX: usize = mtx_kit::chain::MAX_TRANSACTION_SIZE;
/// A signature or bundle-id acknowledgment is tiny; anything larger is a
/// provider page or an error body, never read.
const BODY_BYTES_MAX: usize = 4096;
const CHUNKS_MAX: usize = 4096;
/// A bundle id is a hash or a UUID: well under this.
const BUNDLE_ID_BYTES_MAX: usize = 128;

/// Two configured endpoints at most (an independent RPC, Jito); a bundle
/// endpoint is never probed. No strategy-owned maintenance.
pub(super) fn keep_warm(endpoints: Vec<Endpoint>, cancel: tokio_util::sync::CancellationToken) {
    assert!(endpoints.len() <= 2);
    if endpoints.is_empty() {
        return;
    }
    tokio::spawn(async move {
        // Thirty seconds keeps idle TLS pools useful without per-slot probing.
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! { biased;
                () = cancel.cancelled() => return,
                _ = interval.tick() => {}
            }
            for endpoint in &endpoints {
                let result = tokio::select! { biased;
                    () = cancel.cancelled() => return,
                    result = endpoint.warm() => result,
                };
                if let Err(error) = result {
                    tracing::debug!(%error, "submission connection warmup unavailable");
                }
            }
        }
    });
}

#[derive(Deserialize)]
struct Reply {
    jsonrpc: String,
    id: u64,
    result: Option<String>,
    error: Option<serde_json::Value>,
}

fn acknowledgment(bytes: &[u8], expected: Signature) -> Result<(), String> {
    let reply: Reply =
        serde_json::from_slice(bytes).map_err(|_| "invalid submission acknowledgment")?;
    if reply.jsonrpc != "2.0" || reply.id != 1 || reply.error.is_some() {
        return Err("submission RPC rejected or mismatched acknowledgment".into());
    }
    if reply.result.as_deref() != Some(expected.to_string().as_str()) {
        return Err("submission returned a different signature".into());
    }
    Ok(())
}

fn bundle_acknowledgment(bytes: &[u8]) -> Result<String, String> {
    let reply: Reply =
        serde_json::from_slice(bytes).map_err(|_| "invalid bundle acknowledgment")?;
    if reply.jsonrpc != "2.0" || reply.id != 1 || reply.error.is_some() {
        return Err("bundle endpoint rejected or mismatched acknowledgment".into());
    }
    match reply.result.as_deref() {
        Some(id) if !id.is_empty() && id.len() <= BUNDLE_ID_BYTES_MAX && id.is_ascii() => {
            Ok(id.to_string())
        }
        _ => Err("bundle endpoint returned no bundle id".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn peer(
        reply: String,
        expected_wire: Vec<u8>,
    ) -> (Endpoint, tokio::task::JoinHandle<()>) {
        peer_for("sendTransaction", reply, expected_wire).await
    }

    /// A one-request HTTP peer that checks the JSON-RPC `method` and the
    /// transaction bytes it carries, then answers `reply` verbatim.
    async fn peer_for(
        method: &'static str,
        reply: String,
        expected_wire: Vec<u8>,
    ) -> (Endpoint, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint =
            Endpoint::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut header = Vec::new();
            for _ in 0..8192 {
                header.push(socket.read_u8().await.unwrap());
                if header.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            assert!(header.ends_with(b"\r\n\r\n"));
            let header = String::from_utf8(header).unwrap().to_lowercase();
            let size: usize = header
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            assert!(size < 8192);
            let mut bytes = vec![0; size];
            socket.read_exact(&mut bytes).await.unwrap();
            let request: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request["method"], method);
            let encoded = match method {
                "sendBundle" => {
                    assert_eq!(
                        request["params"][0].as_array().unwrap().len(),
                        1,
                        "one transaction"
                    );
                    assert_eq!(request["params"][1]["encoding"], "base64");
                    request["params"][0][0].as_str().unwrap()
                }
                _ => {
                    assert_eq!(request["params"][1]["maxRetries"], 0);
                    request["params"][0].as_str().unwrap()
                }
            };
            let wire = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap();
            assert_eq!(wire, expected_wire);
            socket.write_all(reply.as_bytes()).await.unwrap();
        });
        (endpoint, task)
    }

    #[tokio::test]
    async fn http_preserves_bytes_and_refuses_redirects_and_large_responses() {
        let signature = Signature::from([7; 64]);
        let body =
            serde_json::json!({"jsonrpc":"2.0","id":1,"result":signature.to_string()}).to_string();
        for (response, accepted) in [
            (format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body), true),
            ("HTTP/1.1 302 Found\r\nLocation: http://example.invalid/secret\r\nContent-Length: 0\r\n\r\n".into(), false),
            ("HTTP/1.1 200 OK\r\nContent-Length: 4097\r\nConnection: close\r\n\r\n".into(), false),
        ] {
            let (endpoint, task) = peer(response, vec![1,2,3]).await;
            assert_eq!(endpoint.send(&[1,2,3], signature).await.is_ok(), accepted);
            task.await.unwrap();
        }
    }

    #[test]
    fn acknowledgments_require_exact_identity_without_echoing_provider_errors() {
        let signature = Signature::from([7; 64]);
        let good = serde_json::json!({"jsonrpc":"2.0","id":1,"result":signature.to_string()});
        assert!(acknowledgment(&serde_json::to_vec(&good).unwrap(), signature).is_ok());
        for bad in [
            serde_json::json!({"jsonrpc":"2.0","id":2,"result":signature.to_string()}),
            serde_json::json!({"jsonrpc":"2.0","id":1,"result":"wrong"}),
            serde_json::json!({"jsonrpc":"2.0","id":1,"error":{"message":"secret"}}),
        ] {
            let error = acknowledgment(&serde_json::to_vec(&bad).unwrap(), signature).unwrap_err();
            assert!(!error.contains("secret"));
        }
        assert!(Endpoint::new("file:///secret").is_err());
        assert!(Endpoint::new("https://example.invalid/#secret").is_err());
        // A tipped transaction only travels encrypted.
        assert!(Endpoint::bundle("http://fra.be.harmonic.example/api/v1/bundles", None).is_err());
        assert!(Endpoint::bundle("https://fra.be.harmonic.example/api/v1/bundles", None).is_ok());
        let url = "https://frankfurt.block-engine.example/api/v1/bundles";
        assert!(Endpoint::bundle(url, Some("123e4567-e89b-12d3-a456-426614174000")).is_ok());
        for bad in [
            "",
            "not-a-key",
            "123e4567e89b12d3a456426614174000xxxx",
            "123e4567-e89b-12d3-a456-42661417400g",
        ] {
            assert!(Endpoint::bundle(url, Some(bad)).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_bundle_carries_one_transaction_and_needs_a_bundle_id() {
        let ok = |result: serde_json::Value| {
            let body = serde_json::json!({"jsonrpc":"2.0","id":1,"result":result}).to_string();
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
        };
        for (response, accepted) in [
            (
                ok(serde_json::json!("b3f1c2d4e5f60718293a4b5c6d7e8f90")),
                true,
            ),
            (ok(serde_json::json!("")), false),
            (ok(serde_json::json!("x".repeat(129))), false),
            (ok(serde_json::Value::Null), false),
        ] {
            let (endpoint, task) = peer_for("sendBundle", response, vec![4, 5, 6]).await;
            assert_eq!(endpoint.send_bundle(&[4, 5, 6]).await.is_ok(), accepted);
            task.await.unwrap();
        }
        let refused = serde_json::json!({"jsonrpc":"2.0","id":1,"error":{"message":"secret"}});
        let error = bundle_acknowledgment(&serde_json::to_vec(&refused).unwrap()).unwrap_err();
        assert!(!error.contains("secret"), "provider text is never echoed");
    }

    #[test]
    fn a_refusal_is_named_from_a_closed_set_never_echoed() {
        let refusal = |message: &str| {
            Refusal::of(
                &serde_json::to_vec(
                    &serde_json::json!({"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":message}}),
                )
                .unwrap(),
            )
        };
        assert_eq!(
            refusal("bundle contains an expired blockhash"),
            Refusal::ExpiredBlockhash
        );
        assert_eq!(
            refusal("Network congested. Endpoint is globally rate limited."),
            Refusal::RateLimited
        );
        assert_eq!(
            refusal("Failed to deserialize packet of size 3: failed to deserialize transaction"),
            Refusal::Malformed
        );
        assert_eq!(refusal("secret"), Refusal::Unclassified);
        assert_eq!(Refusal::of(b"<html>secret</html>"), Refusal::Unclassified);
        assert_eq!(Refusal::of(b"{}"), Refusal::Unclassified);
    }

    #[tokio::test]
    async fn a_refused_bundle_says_why() {
        let body = serde_json::json!({"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"bundle contains an expired blockhash"}}).to_string();
        let response = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (endpoint, task) = peer_for("sendBundle", response, vec![4, 5, 6]).await;
        let error = endpoint.send_bundle(&[4, 5, 6]).await.unwrap_err();
        assert_eq!(error, "submission HTTP status 400: expired blockhash");
        task.await.unwrap();
    }

    #[tokio::test]
    async fn a_block_engine_key_goes_with_each_bundle_and_nowhere_else() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const KEY: &str = "123e4567-e89b-12d3-a456-426614174000";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut endpoint =
            Endpoint::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        // `bundle` refuses plain HTTP; set the key as it would.
        endpoint.auth = Endpoint::bundle("https://engine.example/api/v1/bundles", Some(KEY))
            .unwrap()
            .auth;
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = vec![0; 8192];
            let read = socket.read(&mut bytes).await.unwrap();
            let request = String::from_utf8_lossy(&bytes[..read]).to_lowercase();
            assert!(
                request.contains(&format!("x-jito-auth: {KEY}")),
                "{request}"
            );
            let body = r#"{"jsonrpc":"2.0","id":1,"result":"b3f1c2d4"}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        });
        endpoint.send_bundle(&[4, 5, 6]).await.unwrap();
        task.await.unwrap();
        assert!(
            !format!("{:?}", endpoint.auth).contains(KEY),
            "the key is never rendered"
        );
    }
}
