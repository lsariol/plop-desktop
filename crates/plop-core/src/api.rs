//! The server's HTTP API.

use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use plop_protocol::limits::MAX_SEALED_CHUNK;
use plop_protocol::{
    Bytes, Codec, Fixed, Hash, Id, KeyStatement, Nonce, Outcome, Signature, Statement,
};
use reqwest::header::{AUTHORIZATION, DATE, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::chunks::Range;
use crate::error::{Error, Result};
use crate::progress::Flow;
use crate::tags::rules::Change;
use crate::upload::Upload;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// For requests other than chunks.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a transfer may go without a byte before it's tried again.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// A server that fails an upload after this long is behind something that gave up on it.
const LONG_UPLOAD: Duration = Duration::from_secs(60);
/// The largest answer that isn't a chunk.
const MAX_ANSWER: usize = 32 << 20;

/// The protocol's error codes. Plop acts on these, never on messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Code {
    SignedOut,
    NotTrusted,
    DeviceRevoked,
    NotFound,
    Conflict,
    WrongState,
    DestinationOffline,
    DestinationRevoked,
    StaleKey,
    MissingChunks,
    TooLarge,
    ClientTooOld,
    RateLimited,
    QuotaFull,
    BufferFull,
    Internal,
    Unavailable,
    /// Any code Plop has no special use for.
    Other(String),
}

const CODES: [(&str, Code); 17] = [
    ("signed_out", Code::SignedOut),
    ("not_trusted", Code::NotTrusted),
    ("device_revoked", Code::DeviceRevoked),
    ("not_found", Code::NotFound),
    ("conflict", Code::Conflict),
    ("wrong_state", Code::WrongState),
    ("destination_offline", Code::DestinationOffline),
    ("destination_revoked", Code::DestinationRevoked),
    ("stale_key", Code::StaleKey),
    ("missing_chunks", Code::MissingChunks),
    ("too_large", Code::TooLarge),
    ("client_too_old", Code::ClientTooOld),
    ("rate_limited", Code::RateLimited),
    ("quota_full", Code::QuotaFull),
    ("buffer_full", Code::BufferFull),
    ("internal", Code::Internal),
    ("unavailable", Code::Unavailable),
];

impl Code {
    fn from_text(text: &str) -> Self {
        let known = CODES.iter().find(|(name, _)| *name == text);
        known.map_or_else(|| Self::Other(text.to_owned()), |(_, code)| code.clone())
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Other(text) => text,
            code => CODES
                .iter()
                .find(|(_, known)| known == code)
                .map_or("unknown", |(name, _)| name),
        }
    }
}

/// What a device can do.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Capabilities {
    pub protocol: u32,
    pub codecs: Vec<String>,
    pub direct: bool,
    pub receive: bool,
    pub max_file_bytes: Option<u64>,
}

impl Capabilities {
    /// `direct` says whether the person wants direct connections.
    pub fn of_this_app(direct: bool) -> Self {
        Self {
            protocol: 1,
            codecs: ["stored", "gzip", "zstd"].map(str::to_owned).to_vec(),
            direct,
            receive: true,
            max_file_bytes: None,
        }
    }

    /// The best compression both sides have. Everyone opens gzip.
    pub fn codec(&self) -> Codec {
        if self.codecs.iter().any(|c| c == "zstd") {
            Codec::Zstd
        } else {
            Codec::Gzip
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DeviceState {
    Pending,
    Trusted,
    Revoked,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct DeviceRecord {
    pub id: Id,
    pub kind: String,
    #[serde(default)]
    pub platform: String,
    pub name: String,
    pub state: DeviceState,
    #[serde(flatten)]
    pub keys: KeyStatement,
    #[serde(default, deserialize_with = "or_default")]
    pub capabilities: Capabilities,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub last_seen_at: Option<jiff::Timestamp>,
    #[serde(default)]
    pub default_destination: Option<Id>,
    #[serde(default)]
    pub push: bool,
}

/// Capabilities are only hints: ones this version can't read count as none.
fn or_default<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(
    deserializer: D,
) -> Result<T, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// A list whose unreadable items are dropped, so one of them can't hide the others.
fn readable<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    let items = Vec::<Value>::deserialize(deserializer)?;
    let read = |item| serde_json::from_value(item).ok();
    Ok(items.into_iter().filter_map(read).collect())
}

#[derive(Debug, Deserialize)]
pub(crate) struct Devices {
    #[serde(deserialize_with = "readable")]
    pub devices: Vec<DeviceRecord>,
    #[serde(default, deserialize_with = "readable")]
    pub statements: Vec<Statement>,
}

#[derive(Serialize)]
pub(crate) struct NewDevice<'a> {
    pub kind: &'a str,
    pub platform: &'a str,
    pub name: &'a str,
    #[serde(flatten)]
    pub keys: KeyStatement,
    pub challenge: Bytes,
    pub proof: Signature,
    pub capabilities: Capabilities,
}

/// A sign-in that can do nothing but register a device.
#[derive(Deserialize)]
pub(crate) struct NewSession {
    pub username: String,
    pub token: String,
}

#[derive(Deserialize)]
pub(crate) struct Registered {
    pub device: DeviceRecord,
    pub token: String,
}

#[derive(Deserialize)]
pub(crate) struct Challenge {
    pub challenge: Bytes,
    pub account_id: Id,
}

#[derive(Deserialize)]
pub(crate) struct ServerRecord {
    /// The names of the optional things it can do.
    #[serde(default)]
    features: Vec<String>,
    /// Servers that tell a device its own address.
    #[serde(default, deserialize_with = "or_default")]
    pub stun: Vec<String>,
}

impl ServerRecord {
    pub fn can(&self, feature: &str) -> bool {
        self.features.iter().any(|f| f == feature)
    }
}

/// What the server says about the account. Only what Plop uses is read.
#[derive(Debug, Deserialize)]
pub(crate) struct AccountRecord {
    #[serde(default)]
    pub password_changed_at: Option<jiff::Timestamp>,
    /// None when the operator's reset code did it.
    #[serde(default)]
    pub password_changed_by: Option<Id>,
    #[serde(default, deserialize_with = "or_default")]
    pub policy: Policy,
    /// None when the server left it out, because it's older than default destinations.
    #[serde(default, deserialize_with = "even_null")]
    pub default_destination: Option<Option<Id>>,
}

/// What the server keeps for the account.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Policy {
    pub policy: String,
    pub max_transfer_bytes: Option<u64>,
    /// The most that may wait on the server at once.
    pub pending_bytes: Option<u64>,
    /// None is until it's delivered.
    pub hold_seconds: Option<u64>,
}

impl Policy {
    /// Nothing is kept for a device that's offline.
    pub fn is_relay(&self) -> bool {
        self.policy == "relay"
    }

    /// The largest transfer that can go through the server. Unless it only passes things on, a whole one has to
    /// fit in what may wait there.
    pub fn most_bytes(&self) -> Option<u64> {
        let waiting = self.pending_bytes.filter(|_| !self.is_relay());
        self.max_transfer_bytes.into_iter().chain(waiting).min()
    }
}

fn statements_body(statements: &[Statement], keep_received: bool) -> Value {
    let mut body = json!({ "statements": statements });
    if keep_received {
        body["keep_received"] = true.into();
    }
    body
}

/// Tells null from a field that's left out.
fn even_null<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
pub(crate) struct NewPairing {
    pub code: String,
    pub expires_at: jiff::Timestamp,
}

/// One message between two devices being introduced.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub(crate) enum Step {
    Qr {
        pairing_id: Id,
        mac: Hash,
        approval: Statement,
    },
    Commit {
        from: Id,
        commit: Hash,
    },
    NonceB {
        nonce: Nonce,
    },
    NonceA {
        nonce: Nonce,
    },
    Approve {
        approval: Statement,
    },
    Reject,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ServerState {
    Open,
    Ready,
    Delivered,
    Canceled,
    Expired,
    Failed,
}

impl ServerState {
    pub fn is_final(self) -> bool {
        !matches!(self, Self::Open | Self::Ready)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct TransferRecord {
    pub id: Id,
    pub sender_id: Id,
    pub destination_id: Id,
    pub key_no: u64,
    pub state: ServerState,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub receipt: Option<Signature>,
    pub chunks: u64,
    #[serde(default)]
    pub sealed_key: Option<Bytes>,
    #[serde(default)]
    pub sealed_manifest: Option<Bytes>,
    #[serde(default)]
    pub signature: Option<Signature>,
    #[serde(default)]
    pub sealed_trailer: Option<Bytes>,
    /// When its upload was complete. None when the server doesn't say.
    #[serde(default, deserialize_with = "even_null")]
    pub ready_at: Option<Option<jiff::Timestamp>>,
    #[serde(default)]
    pub expires_at: Option<jiff::Timestamp>,
}

impl TransferRecord {
    /// It ran out of time before everything was uploaded, so nobody can have received it.
    pub fn expired_unfinished(&self) -> bool {
        self.state == ServerState::Expired && self.ready_at == Some(None)
    }
}

#[derive(Serialize)]
pub(crate) struct NewTransfer {
    pub id: Id,
    pub destination_id: Id,
    pub key_no: u64,
    pub sealed_key: Bytes,
    pub sealed_manifest: Bytes,
    pub signature: Signature,
    pub chunks: u64,
    pub bytes: u64,
    pub direct: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChunkStatus {
    pub stored: Vec<Range>,
    pub received: Vec<Range>,
}

pub(crate) enum Chunk {
    Here(Vec<u8>),
    /// Not uploaded yet, and when to ask again.
    NotYet(Duration),
}

/// A tag as the server gives it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct TagRecord {
    pub id: Id,
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    pub revision: i64,
    pub state: TagState,
    #[serde(default)]
    pub merged_into: Option<Id>,
}

/// The last two never come back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TagState {
    Live,
    Deleted,
    Merged,
}

/// What the server answers to one change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Is(TagRecord),
    /// Its error code, and the tag that's in the way.
    Refused(String, Option<TagRecord>),
}

/// What changed about the account's tags, or all of them if it's `complete`.
#[derive(Debug, Deserialize)]
pub(crate) struct Tags {
    pub revision: i64,
    pub complete: bool,
    // One that can't be read must not look like one that's gone, so it isn't left out.
    pub tags: Vec<TagRecord>,
}

#[derive(Deserialize)]
struct Answers {
    results: Vec<RawAnswer>,
}

#[derive(Deserialize)]
struct RawAnswer {
    error: Option<RawRefusal>,
    tag: Option<TagRecord>,
}

#[derive(Deserialize)]
struct RawRefusal {
    code: String,
}

/// The API with one sign-in, or with none.
pub(crate) struct Api {
    http: reqwest::Client,
    base: Url,
    token: Option<Zeroizing<String>>,
}

impl Api {
    /// `client` is what `Plop-Client` says, such as `desktop/0.1.0`.
    pub fn new(server: &str, client: &str, token: Option<Zeroizing<String>>) -> Result<Self> {
        let server = check_server(server)?;
        let mut headers = HeaderMap::new();
        let client = HeaderValue::from_str(client)
            .map_err(|_| Error::refused("The client's name isn't valid."))?;
        headers.insert("plop-client", client);
        let mut http = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(CONNECT_TIMEOUT)
            .http1_only()
            // Sign-ins and sealed content go to the server the person chose, nowhere else.
            .redirect(reqwest::redirect::Policy::none());
        http = match server.scheme() {
            "https" => http.https_only(true),
            _ => http.no_proxy(),
        };
        let base = server
            .join("api/v1/")
            .map_err(|_| Error::refused("The server's address isn't valid."))?;
        Ok(Self {
            http: http.build().map_err(network)?,
            base,
            token,
        })
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let url = self
            .base
            .join(path)
            .expect("paths are written in this file");
        let request = self.http.request(method, url);
        match &self.token {
            Some(token) => request.header(AUTHORIZATION, bearer(token)),
            None => request,
        }
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<T> {
        let bytes = self.exchange(method, path, body).await?;
        serde_json::from_slice(&bytes).map_err(|e| Error::BadAnswer(e.to_string()))
    }

    async fn exchange(
        &self,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<Vec<u8>> {
        let mut request = self.request(method, path).timeout(REQUEST_TIMEOUT);
        if let Some(body) = body {
            let json = serde_json::to_vec(body).expect("requests are always valid JSON");
            request = request
                .header("content-type", "application/json")
                .body(json);
        }
        let response = checked(request.send().await.map_err(network)?).await?;
        read_body(response, MAX_ANSWER).await
    }

    pub async fn sign_in(&self, how: &SignIn<'_>) -> Result<NewSession> {
        let (path, mut body) = how.request();
        body["transport"] = "bearer".into();
        self.call(Method::POST, path, Some(&body)).await
    }

    pub async fn challenge(&self) -> Result<Challenge> {
        self.call(Method::POST, "auth/challenge", Some(&json!({})))
            .await
    }

    pub async fn register_device(&self, device: &NewDevice<'_>) -> Result<Registered> {
        self.call(Method::POST, "devices", Some(device)).await
    }

    pub async fn log_out(&self) -> Result<()> {
        let nothing = Some(&json!({}));
        self.exchange(Method::POST, "auth/logout", nothing).await?;
        Ok(())
    }

    pub async fn change_password(&self, new: &str) -> Result<()> {
        let body = Some(&json!({ "new": new }));
        self.exchange(Method::PUT, "auth/password", body).await?;
        Ok(())
    }

    /// Whether the server is on this PC, as only one for trying things out is.
    pub fn is_on_this_pc(&self) -> bool {
        is_on_this_pc(&self.base)
    }

    pub async fn server(&self) -> Result<ServerRecord> {
        self.call(Method::GET, "server", NOTHING).await
    }

    pub async fn put_capabilities(&self, capabilities: &Capabilities) -> Result<()> {
        let path = "devices/self/capabilities";
        self.exchange(Method::PUT, path, Some(capabilities)).await?;
        Ok(())
    }

    /// The server's clock, in Unix seconds. None if it doesn't say.
    pub async fn time(&self) -> Result<Option<i64>> {
        let request = self.request(Method::GET, "server").timeout(REQUEST_TIMEOUT);
        let response = checked(request.send().await.map_err(network)?).await?;
        let date = response.headers().get(DATE).and_then(|d| d.to_str().ok());
        let date = date.and_then(|date| jiff::fmt::rfc2822::parse(date).ok());
        Ok(date.map(|date| date.timestamp().as_second()))
    }

    pub async fn account(&self) -> Result<AccountRecord> {
        self.call(Method::GET, "account", NOTHING).await
    }

    pub async fn devices(&self) -> Result<Devices> {
        self.call(Method::GET, "devices", NOTHING).await
    }

    /// What changed about the tags after a revision, or without one, every tag.
    pub async fn tags(&self, after: Option<i64>) -> Result<Tags> {
        let path = match after {
            Some(after) => format!("tags?after={after}"),
            None => "tags".into(),
        };
        self.call(Method::GET, &path, NOTHING).await
    }

    /// Hands in changes to the tags. There's one answer for each.
    pub async fn change_tags(&self, changes: &[&Change]) -> Result<Vec<Answer>> {
        let body = json!({ "changes": changes });
        let answers: Answers = self.call(Method::POST, "tags", Some(&body)).await?;
        if answers.results.len() != changes.len() {
            return Err(Error::BadAnswer("not one result for each change".into()));
        }
        let read = |answer: RawAnswer| match (answer.error, answer.tag) {
            (Some(refusal), tag) => Ok(Answer::Refused(refusal.code, tag)),
            (None, Some(tag)) => Ok(Answer::Is(tag)),
            (None, None) => Err(Error::BadAnswer("a tag's result without the tag".into())),
        };
        answers.results.into_iter().map(read).collect()
    }

    pub async fn put_keys(&self, keys: &KeyStatement) -> Result<()> {
        let body = json!({"enc_pub": keys.enc_pub, "key_no": keys.key_no, "key_sig": keys.key_sig});
        self.exchange(Method::PUT, "devices/self/keys", Some(&body))
            .await?;
        Ok(())
    }

    /// `keep_received` asks the phones and browsers this removes to keep what they received.
    pub async fn post_statements(
        &self,
        statements: &[Statement],
        keep_received: bool,
    ) -> Result<()> {
        let body = statements_body(statements, keep_received);
        self.exchange(Method::POST, "devices/statements", Some(&body))
            .await?;
        Ok(())
    }

    pub async fn rename_device(&self, device: &Id, name: &str) -> Result<()> {
        self.change_device(device, &json!({ "name": name })).await
    }

    pub async fn set_device_default(&self, device: &Id, to: Option<Id>) -> Result<()> {
        self.change_device(device, &json!({ "default_destination": to }))
            .await
    }

    async fn change_device(&self, device: &Id, change: &Value) -> Result<()> {
        let path = format!("devices/{device}");
        self.exchange(Method::PATCH, &path, Some(change)).await?;
        Ok(())
    }

    pub async fn set_account_default(&self, to: Option<Id>) -> Result<()> {
        let body = Some(&json!({ "default_destination": to }));
        self.exchange(Method::PATCH, "account", body).await?;
        Ok(())
    }

    /// Removes this device from the account. It's fine if it was gone already.
    pub async fn delete_self(&self) -> Result<()> {
        match self.exchange(Method::DELETE, "devices/self", NOTHING).await {
            Err(e) if !matches!(e.code(), Some(Code::SignedOut | Code::DeviceRevoked)) => Err(e),
            _ => Ok(()),
        }
    }

    pub async fn create_pairing(&self, pairing: &Id, join_token: &Hash) -> Result<NewPairing> {
        let body = json!({"pairing_id": pairing, "join_token_hash": join_token});
        self.call(Method::POST, "pairings", Some(&body)).await
    }

    pub async fn cancel_pairing(&self, pairing: &Id) -> Result<()> {
        let path = format!("pairings/{pairing}");
        self.exchange(Method::DELETE, &path, NOTHING).await?;
        Ok(())
    }

    /// Posts a step of introducing `device`, the one that's joining.
    pub async fn post_step(&self, device: &Id, step: &Step) -> Result<()> {
        let path = format!("pairings/requests/{device}/messages");
        self.exchange(Method::POST, &path, Some(step)).await?;
        Ok(())
    }

    /// The steps so far, oldest first. Steps this version doesn't know are left out.
    pub async fn steps(&self, device: &Id) -> Result<Vec<Step>> {
        #[derive(Deserialize)]
        struct Messages {
            #[serde(deserialize_with = "readable")]
            messages: Vec<Step>,
        }
        let path = format!("pairings/requests/{device}/messages");
        let found: Messages = self.call(Method::GET, &path, NOTHING).await?;
        Ok(found.messages)
    }

    /// Every transfer of this device that isn't final, newest first.
    pub async fn unfinished_transfers(&self) -> Result<Vec<TransferRecord>> {
        #[derive(Deserialize)]
        struct Transfers {
            #[serde(deserialize_with = "readable")]
            transfers: Vec<TransferRecord>,
        }
        const PAGE: usize = 100;
        let mut all: Vec<TransferRecord> = Vec::new();
        loop {
            let mut path = "transfers?state=open,ready".to_owned();
            if let Some(last) = all.last() {
                path = format!("{path}&after={}", last.id);
            }
            let page: Transfers = self.call(Method::GET, &path, NOTHING).await?;
            let full = page.transfers.len() >= PAGE;
            let before = all.len();
            let new = |t: &TransferRecord| !all.iter().any(|known| known.id == t.id);
            let fresh: Vec<_> = page.transfers.into_iter().filter(new).collect();
            all.extend(fresh);
            if !full || all.len() == before {
                return Ok(all);
            }
        }
    }

    pub async fn transfer(&self, id: &Id) -> Result<TransferRecord> {
        let path = format!("transfers/{id}");
        let record: TransferRecord = self.call(Method::GET, &path, NOTHING).await?;
        if record.id != *id {
            return Err(Error::BadAnswer("another transfer than asked for".into()));
        }
        Ok(record)
    }

    pub async fn create_transfer(&self, transfer: &NewTransfer) -> Result<TransferRecord> {
        self.call(Method::POST, "transfers", Some(transfer)).await
    }

    pub async fn chunks(&self, id: &Id) -> Result<ChunkStatus> {
        let path = format!("transfers/{id}/chunks");
        self.call(Method::GET, &path, NOTHING).await
    }

    pub async fn put_chunk(
        &self,
        id: &Id,
        chunk: u64,
        sealed: Vec<u8>,
        hash: &Hash,
        flow: Flow,
    ) -> Result<()> {
        // Until the answer is here, or nobody waits for it any more.
        let (body, signs, _cut) = Upload::new(sealed, flow);
        let started = Instant::now();
        let request = self
            .request(Method::PUT, &format!("transfers/{id}/chunks/{chunk}"))
            .header("content-type", "application/octet-stream")
            .header("content-digest", content_digest(hash))
            .body(reqwest::Body::wrap(body));
        let response = tokio::select! {
            response = request.send() => response.map_err(network)?,
            () = signs.stall(STALL_TIMEOUT) => return Err(stalled()),
        };
        match checked(response).await {
            Ok(_) => Ok(()),
            Err(error) => Err(failed_upload(error, started.elapsed())),
        }
    }

    /// Fetches a sealed chunk and checks that it arrived as the server has it.
    pub async fn get_chunk(&self, id: &Id, chunk: u64, flow: &Flow) -> Result<Chunk> {
        let request = self.request(Method::GET, &format!("transfers/{id}/chunks/{chunk}"));
        let response = tokio::time::timeout(STALL_TIMEOUT, request.send())
            .await
            .map_err(|_| stalled())?
            .map_err(network)?;
        let digest = response.headers().get("content-digest").cloned();
        let response = match checked(response).await {
            Err(Error::Api {
                code: Code::NotFound,
                retry_after,
                ..
            }) => {
                let wait = retry_after.unwrap_or(Duration::from_secs(2));
                return Ok(Chunk::NotYet(wait.max(Duration::from_secs(1))));
            }
            other => other?,
        };
        let sealed = read_parts(response, MAX_SEALED_CHUNK as usize, Some(flow)).await?;
        let digest = digest.as_ref().and_then(|d| d.to_str().ok());
        if let Some(expected) = digest.and_then(parse_content_digest) {
            let (hash, back) =
                tokio::task::spawn_blocking(move || (plop_protocol::sha256(&sealed), sealed))
                    .await
                    .expect("hashing doesn't panic");
            if hash != expected {
                return Err(damaged());
            }
            return Ok(Chunk::Here(back));
        }
        Ok(Chunk::Here(sealed))
    }

    pub async fn report_received(&self, id: &Id, ranges: &[Range]) -> Result<()> {
        let path = format!("transfers/{id}/received");
        self.exchange(Method::POST, &path, Some(&json!({ "ranges": ranges })))
            .await?;
        Ok(())
    }

    pub async fn complete(&self, id: &Id, sealed_trailer: Vec<u8>) -> Result<TransferRecord> {
        let body = json!({ "sealed_trailer": Bytes(sealed_trailer) });
        let path = format!("transfers/{id}/complete");
        self.call(Method::POST, &path, Some(&body)).await
    }

    pub async fn cancel(&self, id: &Id) -> Result<TransferRecord> {
        let path = format!("transfers/{id}/cancel");
        self.call(Method::POST, &path, Some(&json!({}))).await
    }

    pub async fn send_receipt(
        &self,
        id: &Id,
        outcome: Outcome,
        reason: Option<&str>,
        receipt: &Signature,
    ) -> Result<()> {
        let mut body = json!({"result": outcome, "receipt": receipt});
        if let Some(reason) = reason {
            body["reason"] = reason.into();
        }
        let path = format!("transfers/{id}/receipt");
        self.exchange(Method::POST, &path, Some(&body)).await?;
        Ok(())
    }

    /// Opens the event connection, up to where it stops being HTTP.
    pub async fn open_events(&self, key: &str) -> Result<Response> {
        let request = self
            .request(Method::GET, "events")
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", key);
        let response = tokio::time::timeout(REQUEST_TIMEOUT, request.send())
            .await
            .map_err(|_| stalled())?
            .map_err(network)?;
        if response.status() == StatusCode::SWITCHING_PROTOCOLS {
            return Ok(response);
        }
        let response = checked(response).await?;
        Err(Error::BadAnswer(format!(
            "{} for events",
            response.status()
        )))
    }
}

const NOTHING: Option<&()> = None;

/// The ways to get a sign-in.
pub(crate) enum SignIn<'a> {
    Register {
        invite: &'a str,
        username: &'a str,
        password: &'a str,
    },
    Password {
        username: &'a str,
        password: &'a str,
    },
    /// Sets a new password with the operator's one-time code.
    Reset {
        username: &'a str,
        code: &'a str,
        password: &'a str,
    },
    Link {
        pairing: Id,
        join_token: Fixed<32>,
    },
    Code(&'a str),
}

impl SignIn<'_> {
    fn request(&self) -> (&'static str, Value) {
        match self {
            Self::Register {
                invite,
                username,
                password,
            } => (
                "auth/register",
                json!({"invite": invite, "username": username, "password": password}),
            ),
            Self::Password { username, password } => (
                "auth/login",
                json!({"username": username, "password": password}),
            ),
            Self::Reset {
                username,
                code,
                password,
            } => (
                "auth/reset",
                json!({"username": username, "code": code, "password": password}),
            ),
            Self::Link {
                pairing,
                join_token,
            } => (
                "auth/join",
                json!({"pairing_id": pairing, "join_token": join_token}),
            ),
            Self::Code(code) => ("auth/join", json!({ "code": code })),
        }
    }
}

/// Reads the server's address. Only `https`, except on this PC, since the sign-in travels with
/// every request.
pub(crate) fn check_server(address: &str) -> Result<Url> {
    let invalid = || Error::refused(format!("\"{address}\" isn't a web address."));
    let mut url = Url::parse(address.trim()).map_err(|_| invalid())?;
    url.host_str().ok_or_else(invalid)?;
    match url.scheme() {
        "https" => {}
        "http" if is_on_this_pc(&url) => {}
        "http" => {
            return Err(Error::refused(
                "The address must start with https://, or anyone on the way could read your sign-in.",
            ));
        }
        _ => return Err(invalid()),
    }
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

fn is_on_this_pc(server: &Url) -> bool {
    matches!(server.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

fn bearer(token: &str) -> HeaderValue {
    let text = Zeroizing::new(format!("Bearer {token}"));
    let mut value = HeaderValue::from_str(&text).unwrap_or(HeaderValue::from_static("Bearer"));
    value.set_sensitive(true);
    value
}

fn network(error: reqwest::Error) -> Error {
    // The innermost cause says what happened; the outer ones only repeat the address.
    let error = error.without_url();
    let mut cause: &dyn std::error::Error = &error;
    while let Some(deeper) = cause.source() {
        cause = deeper;
    }
    Error::Network(cause.to_string())
}

/// The server gives a chunk five minutes, and calls the request invalid when that's over. That and
/// whatever else ends a long upload is the network's doing, and passes.
fn failed_upload(error: Error, took: Duration) -> Error {
    let Error::Api { code, .. } = &error else {
        return error;
    };
    match code {
        Code::Other(code) if code == "digest_mismatch" => damaged(),
        Code::Other(code) if code == "invalid_request" => too_slow(took),
        Code::Internal | Code::Unavailable if took >= LONG_UPLOAD => too_slow(took),
        _ => error,
    }
}

fn too_slow(took: Duration) -> Error {
    let took = took.as_secs();
    Error::Network(format!(
        "a chunk wasn't uploaded completely within {took} s"
    ))
}

fn damaged() -> Error {
    Error::Network("a chunk was damaged on the way".into())
}

fn stalled() -> Error {
    Error::Network(format!("nothing arrived for {} s", STALL_TIMEOUT.as_secs()))
}

/// Turns an error status into its code. An error that isn't the API's own JSON is `unavailable`.
async fn checked(response: Response) -> Result<Response> {
    #[derive(Deserialize)]
    struct Body {
        error: Details,
    }
    #[derive(Deserialize)]
    struct Details {
        code: String,
        #[serde(default)]
        message: String,
    }
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let retry_after = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(retry_delay);
    let body = read_body(response, 64 << 10).await.unwrap_or_default();
    let (code, message) = match serde_json::from_slice::<Body>(&body) {
        Ok(Body { error }) if !error.message.is_empty() => {
            (Code::from_text(&error.code), error.message)
        }
        Ok(Body { error }) => (Code::from_text(&error.code), error.code),
        Err(_) => (
            Code::Unavailable,
            format!("it's unavailable ({status}); Plop tries again by itself"),
        ),
    };
    Err(Error::Api {
        code,
        message,
        retry_after,
    })
}

/// `Retry-After` in seconds or as a date, never more than an hour.
fn retry_delay(value: &str) -> Option<Duration> {
    let seconds = value.trim().parse::<u64>().ok().or_else(|| {
        let at = jiff::fmt::rfc2822::parse(value.trim()).ok()?.timestamp();
        let wait = at.as_second() - jiff::Timestamp::now().as_second();
        Some(wait.max(0).cast_unsigned())
    })?;
    Some(Duration::from_secs(seconds.min(3600)))
}

async fn read_body(response: Response, limit: usize) -> Result<Vec<u8>> {
    read_parts(response, limit, None).await
}

/// Reads a body in parts, giving up if it stalls or grows past `limit`.
async fn read_parts(mut response: Response, limit: usize, flow: Option<&Flow>) -> Result<Vec<u8>> {
    let too_long = || Error::BadAnswer("an answer longer than allowed".into());
    let length = response.content_length().unwrap_or(0) as usize;
    if length > limit {
        return Err(too_long());
    }
    let mut body = Vec::with_capacity(length);
    if let Some(flow) = flow {
        flow.sealed(length);
    }
    loop {
        let part = tokio::time::timeout(STALL_TIMEOUT, response.chunk())
            .await
            .map_err(|_| stalled())?
            .map_err(network)?;
        let Some(part) = part else { return Ok(body) };
        if body.len() + part.len() > limit {
            return Err(too_long());
        }
        body.extend_from_slice(&part);
        if let Some(flow) = flow {
            flow.pass(part.len()).await;
            flow.moved(part.len());
        }
    }
}

/// A `Content-Digest` header (RFC 9530), which uses padded base64.
fn content_digest(hash: &Hash) -> String {
    format!("sha-256=:{}:", STANDARD.encode(hash.0))
}

fn parse_content_digest(header: &str) -> Option<Hash> {
    let digest = |entry: &str| {
        let value = entry.trim().strip_prefix("sha-256=:")?.strip_suffix(':')?;
        Hash::from_slice(&STANDARD.decode(value).ok()?).ok()
    };
    header.split(',').find_map(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeping_received_things_is_only_sent_when_it_is_wanted() {
        assert_eq!(statements_body(&[], false), json!({"statements": []}));
        assert_eq!(
            statements_body(&[], true),
            json!({"statements": [], "keep_received": true})
        );
    }

    /// Refuses every request before it read more than its start, as the server does. It never
    /// closes the connection, so whoever waits for that waits forever.
    async fn refusing_server() -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut start = [0; 4096];
                    let _ = socket.read(&mut start).await;
                    let body = r#"{"error":{"code":"buffer_full","message":"full"}}"#;
                    let answer = format!(
                        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 7\r\nConnection: close\r\n\
                         Content-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(answer.as_bytes()).await;
                    let _ = socket.shutdown().await;
                    std::future::pending::<()>().await;
                });
            }
        });
        format!("http://{address}")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refusal_in_the_middle_of_a_chunk_is_heard_and_ends_it() {
        use plop_protocol::{Piece, Place};

        use crate::pace::Pace;
        use crate::progress::Meter;
        use crate::queue::Class;

        let api = Api::new(&refusing_server().await, "desktop/0.0.0", None).unwrap();
        for _ in 0..20 {
            let place = Place {
                chunk: 0,
                file: 0,
                piece: 0,
                last: true,
            };
            let piece = Piece {
                place,
                offset: 0,
                size: 4 << 20,
            };
            let meter = Meter::new(vec![0], crate::store::Tally::default());
            let carried = std::sync::Arc::new(meter.begin(&piece, crate::routes::Way::Server));
            let pace = std::sync::Arc::new(Pace::new(None));
            let flow = Flow::new(&pace, Class::Large, &carried);
            let (id, sealed) = (Id::random(), vec![7; 4 << 20]);
            let hash = plop_protocol::sha256(&sealed);
            let refused = api.put_chunk(&id, 0, sealed, &hash, flow).await;
            let refused = refused.unwrap_err();
            assert!(refused.is(Code::BufferFull), "{refused}");
            // Its memory is free before anything takes its turn.
            assert_eq!(std::sync::Arc::strong_count(&carried), 1);
        }
    }

    #[test]
    fn an_upload_that_took_too_long_is_the_networks_doing() {
        let error = |code| Error::Api {
            code,
            message: "The chunk's upload was cut short.".into(),
            retry_after: None,
        };
        let is_network = |code, seconds| {
            let error = failed_upload(error(code), Duration::from_secs(seconds));
            // The server's own words are no use to anyone.
            matches!(&error, Error::Network(words) if !words.contains("cut short"))
        };
        assert!(is_network(Code::from_text("invalid_request"), 300));
        assert!(is_network(Code::from_text("digest_mismatch"), 1));
        assert!(is_network(Code::Unavailable, 100));
        assert!(!is_network(Code::Unavailable, 1));
        assert!(!is_network(Code::BufferFull, 300));
        assert!(!is_network(Code::WrongState, 300));
    }

    #[test]
    fn only_safe_addresses_are_used() {
        for (address, base) in [
            ("https://plop.example", "https://plop.example/"),
            (" https://plop.example/sub ", "https://plop.example/sub/"),
            ("https://plop.example/?a=b#c", "https://plop.example/"),
            ("http://localhost:8080", "http://localhost:8080/"),
            ("http://127.0.0.1:8080/", "http://127.0.0.1:8080/"),
            ("http://[::1]:8080", "http://[::1]:8080/"),
        ] {
            assert_eq!(check_server(address).unwrap().as_str(), base);
        }
        for address in [
            "http://plop.example",
            "http://localhost.evil.example",
            "ftp://plop.example",
            "plop.example",
            "",
        ] {
            assert!(check_server(address).is_err(), "{address}");
        }
    }

    #[test]
    fn digests_are_written_and_read() {
        let hash = plop_protocol::sha256(b"chunk");
        let header = content_digest(&hash);
        assert_eq!(parse_content_digest(&header), Some(hash));
        let several = format!("sha-512=:AAAA:, {header}");
        assert_eq!(parse_content_digest(&several), Some(hash));
        for bad in ["", "sha-256=:AAAA:", "sha-256=AAAA", "md5=:AAAA:"] {
            assert_eq!(parse_content_digest(bad), None);
        }
    }

    #[test]
    fn retry_after_is_seconds_or_a_date() {
        assert_eq!(retry_delay("7"), Some(Duration::from_secs(7)));
        assert_eq!(retry_delay("999999"), Some(Duration::from_secs(3600)));
        let past = retry_delay("Tue, 01 Dec 2020 00:00:00 GMT");
        assert_eq!(past, Some(Duration::ZERO));
        assert_eq!(retry_delay("soon"), None);
    }

    #[test]
    fn one_unreadable_statement_doesnt_hide_the_others() {
        let devices: Devices = serde_json::from_value(json!({
            "devices": [{"id": "not one"}],
            "statements": [{"kind": "from the future"}, {
                "kind": "approval",
                "by": Id::random(),
                "by_sign_pub": Hash::from_slice(&[1; 32]).unwrap(),
                "subject": Id::random(),
                "issued_at": 1,
                "sig": Signature::from_slice(&[1; 64]).unwrap(),
            }],
        }))
        .unwrap();
        assert!(devices.devices.is_empty());
        assert_eq!(devices.statements.len(), 1);
    }

    #[test]
    fn codes_are_read_and_written() {
        for (text, code) in CODES {
            assert_eq!(Code::from_text(text), code);
            assert_eq!(code.as_str(), text);
        }
        assert_eq!(Code::from_text("new_one").as_str(), "new_one");
    }
}
