use std::{collections::BTreeMap, time::Duration};

use mtx_core::leader::{Client, ClientObservation};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use solana_pubkey::Pubkey;

use super::{CLIENTS_MAX, SLOTS_MAX};

/// Enough for 16K compact contacts; the body is refused before deserialization.
const RESPONSE_BYTES_MAX: usize = 8 * 1024 * 1024;
/// Covers connection and response body, independently of discovery cadence.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const LABEL_BYTES_MAX: usize = 128;
/// Allows small HTTP chunks without permitting unlimited empty-frame work.
const RESPONSE_CHUNKS_MAX: usize = 65_536;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FeeSample {
    pub slot: u64,
    pub prioritization_fee: u64,
}

pub(crate) struct Reader {
    http: reqwest::Client,
    url: reqwest::Url,
}
impl Reader {
    pub fn new(url: &str) -> Result<Self, String> {
        let url = reqwest::Url::parse(url).map_err(|_| "invalid leader discovery RPC URL")?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("leader discovery requires HTTP(S)".into());
        }
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "leader discovery HTTP initialization failed")?;
        Ok(Self { http, url })
    }

    pub async fn schedule(&self, slot: u64) -> Result<Vec<String>, String> {
        slot.checked_add(SLOTS_MAX as u64)
            .ok_or("leader schedule slot overflow")?;
        let leaders = self
            .call::<BoundedVec<String, SLOTS_MAX>>("getSlotLeaders", json!([slot, SLOTS_MAX]))
            .await?
            .0;
        if leaders.len() != SLOTS_MAX {
            return Err("incomplete leader schedule".into());
        }
        for leader in &leaders {
            validate_identity(leader)?;
        }
        Ok(leaders)
    }

    pub async fn clients(
        &self,
        observed_ms: u64,
    ) -> Result<BTreeMap<String, ClientObservation>, String> {
        let contacts = self
            .call::<BoundedVec<Contact, CLIENTS_MAX>>("getClusterNodes", json!([]))
            .await?
            .0;
        contacts_map(contacts, observed_ms)
    }

    pub async fn priority_fees(&self, accounts: &[Pubkey]) -> Result<Vec<FeeSample>, String> {
        if accounts.is_empty() || accounts.len() > 128 {
            return Err("fee observation requires 1..128 accounts".into());
        }
        self.call::<BoundedVec<FeeSample, 150>>(
            "getRecentPrioritizationFees",
            json!([accounts.iter().map(ToString::to_string).collect::<Vec<_>>()]),
        )
        .await
        .map(|samples| samples.0)
    }

    async fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, String> {
        let body =
            serde_json::to_vec(&json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params}))
                .expect("RPC request serialization");
        let mut response = self
            .http
            .post(self.url.clone())
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| "leader discovery transport failed")?;
        if !response.status().is_success() {
            return Err("leader discovery HTTP status failed".into());
        }
        if response
            .content_length()
            .is_some_and(|n| n > RESPONSE_BYTES_MAX as u64)
        {
            return Err("leader discovery response too large".into());
        }
        let mut bytes = Vec::new();
        let mut complete = false;
        for _ in 0..RESPONSE_CHUNKS_MAX {
            let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| "leader discovery body failed")?
            else {
                complete = true;
                break;
            };
            if chunk.len() > RESPONSE_BYTES_MAX.saturating_sub(bytes.len()) {
                return Err("leader discovery response too large".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        if !complete {
            return Err("leader discovery response chunk limit exceeded".into());
        }
        let envelope: Envelope<T> =
            serde_json::from_slice(&bytes).map_err(|_| "invalid leader discovery response")?;
        if envelope.id != 1 || envelope.error.is_some() {
            return Err("leader discovery RPC rejected request".into());
        }
        envelope
            .result
            .ok_or_else(|| "leader discovery result missing".into())
    }
}
#[async_trait::async_trait]
impl super::DiscoverySource for Reader {
    async fn schedule(&self, slot: u64) -> Result<Vec<String>, String> {
        Reader::schedule(self, slot).await
    }
    async fn clients(
        &self,
        observed_ms: u64,
    ) -> Result<BTreeMap<String, ClientObservation>, String> {
        Reader::clients(self, observed_ms).await
    }
}

struct BoundedVec<T, const MAX: usize>(Vec<T>);
impl<'de, T: Deserialize<'de>, const MAX: usize> Deserialize<'de> for BoundedVec<T, MAX> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor<T, const MAX: usize>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const MAX: usize> serde::de::Visitor<'de> for Visitor<T, MAX> {
            type Value = BoundedVec<T, MAX>;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                write!(formatter, "at most {MAX} entries")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut input: A,
            ) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                for index in 0..=MAX {
                    let Some(value) = input.next_element()? else {
                        return Ok(BoundedVec(values));
                    };
                    if index == MAX {
                        return Err(serde::de::Error::custom(
                            "leader discovery entry limit exceeded",
                        ));
                    }
                    values.push(value);
                }
                unreachable!("the extra entry is refused before insertion")
            }
        }
        deserializer.deserialize_seq(Visitor::<T, MAX>(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    id: u64,
    result: Option<T>,
    error: Option<Value>,
}
#[derive(Deserialize)]
pub(super) struct Contact {
    pub pubkey: String,
    #[serde(rename = "clientId")]
    pub client_id: Option<String>,
    pub version: Option<String>,
    #[serde(rename = "featureSet")]
    pub feature_set: Option<u32>,
}
fn validate_identity(identity: &str) -> Result<(), String> {
    if identity.len() > 44 || identity.parse::<Pubkey>().is_err() {
        return Err("invalid leader identity".into());
    }
    Ok(())
}
pub(super) fn contacts_map(
    contacts: Vec<Contact>,
    observed_ms: u64,
) -> Result<BTreeMap<String, ClientObservation>, String> {
    if contacts.is_empty() || contacts.len() > CLIENTS_MAX {
        return Err("invalid cluster contact count".into());
    }
    let mut clients = BTreeMap::new();
    for contact in contacts {
        validate_identity(&contact.pubkey)?;
        for label in [&contact.client_id, &contact.version].into_iter().flatten() {
            if label.len() > LABEL_BYTES_MAX || label.chars().any(char::is_control) {
                return Err("invalid client metadata".into());
            }
        }
        let observation = ClientObservation {
            client: contact
                .client_id
                .as_deref()
                .map(Client::from_reported)
                .unwrap_or(Client::Unknown),
            reported_client: contact.client_id,
            version: contact.version,
            feature_set: contact.feature_set,
            observed_ms,
        };
        if clients.insert(contact.pubkey, observation).is_some() {
            return Err("duplicate cluster identity".into());
        }
    }
    assert!(!clients.is_empty() && clients.len() <= CLIENTS_MAX);
    Ok(clients)
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    async fn peer(body: String, content_length: usize) -> (Reader, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let reader = Reader::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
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
            let length: usize = header
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            assert!(length <= 8192);
            let mut request = vec![0; length];
            socket.read_exact(&mut request).await.unwrap();
            let request: Value = serde_json::from_slice(&request).unwrap();
            assert_eq!(request["jsonrpc"], "2.0");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {content_length}\r\nConnection: close\r\n\r\n{body}"
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        (reader, task)
    }

    #[test]
    fn collection_limit_is_enforced_during_deserialization() {
        assert_eq!(
            serde_json::from_str::<BoundedVec<u8, 2>>("[1,2]")
                .unwrap()
                .0
                .len(),
            2
        );
        assert!(serde_json::from_str::<BoundedVec<u8, 2>>("[1,2,3]").is_err());
    }

    #[tokio::test]
    async fn cluster_rpc_preserves_client_id_and_feature_set() {
        let body = json!({"jsonrpc":"2.0","id":1,"result":[{
            "pubkey": Pubkey::new_from_array([1;32]).to_string(),
            "clientId":"HarmonicFrankendancer", "version":"2.3.4-custom", "featureSet":42
        }]})
        .to_string();
        let (reader, peer) = peer(body.clone(), body.len()).await;
        let clients = reader.clients(77).await.unwrap();
        peer.await.unwrap();
        let observation = clients.values().next().unwrap();
        assert_eq!(observation.client, Client::HarmonicFrankendancer);
        assert_eq!(observation.feature_set, Some(42));
        assert_eq!(observation.version.as_deref(), Some("2.3.4-custom"));
        assert_eq!(observation.observed_ms, 77);
    }

    #[tokio::test]
    async fn malformed_oversized_and_rpc_error_responses_are_refused() {
        for (body, length) in [
            (String::new(), RESPONSE_BYTES_MAX + 1),
            ("not json".into(), 8),
            (
                r#"{"id":1,"error":{"message":"secret-provider-token"}}"#.into(),
                0,
            ),
            (r#"{"id":2,"result":[]}"#.into(), 0),
        ] {
            let length = if length == 0 { body.len() } else { length };
            let (reader, peer) = peer(body, length).await;
            let error = reader.clients(77).await.unwrap_err();
            assert!(!error.contains("secret-provider-token"));
            assert!(!error.contains("http"));
            peer.await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_partial_schedule_never_replaces_a_complete_one() {
        let body =
            json!({"id":1,"result":[Pubkey::new_from_array([1;32]).to_string()]}).to_string();
        let (reader, peer) = peer(body.clone(), body.len()).await;
        assert_eq!(
            reader.schedule(100).await.unwrap_err(),
            "incomplete leader schedule"
        );
        peer.await.unwrap();
    }
}
