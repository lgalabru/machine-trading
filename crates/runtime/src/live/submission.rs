//! Optional independent submission routes. Receipts still come from the reader.
use base64::Engine;
use serde::Deserialize;
use solana_transaction::Signature;

/// A bounded reusable HTTP connection pool. URLs are never rendered in errors.
#[derive(Clone)]
pub(super) struct Endpoint {
    client: reqwest::Client,
    url: reqwest::Url,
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
        Ok(Self { client, url })
    }

    /// A block engine's bundle endpoint: HTTPS only. A signed, tipped
    /// transaction travels to it, and nowhere else.
    pub fn bundle(url: &str) -> Result<Self, String> {
        let parsed = reqwest::Url::parse(url).map_err(|_| "invalid bundle endpoint")?;
        if parsed.scheme() != "https" {
            return Err("a bundle endpoint must be https".into());
        }
        Self::new(url)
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
        let mut response = self
            .client
            .post(self.url.clone())
            .json(body)
            .send()
            .await
            .map_err(|_| "submission HTTP request failed")?;
        if !response.status().is_success() {
            return Err(format!(
                "submission HTTP status {}",
                response.status().as_u16()
            ));
        }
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
}

/// A transaction's wire size limit (Solana's packet data size).
const WIRE_BYTES_MAX: usize = 1232;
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
        assert!(Endpoint::bundle("http://fra.be.harmonic.example/api/v1/bundles").is_err());
        assert!(Endpoint::bundle("https://fra.be.harmonic.example/api/v1/bundles").is_ok());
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
}
