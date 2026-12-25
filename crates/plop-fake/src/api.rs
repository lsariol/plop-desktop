//! The HTTP API and the event connection.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::body::{Body, BodyDataStream, Bytes as Part};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path, Query, Request, State as Shared};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use jiff::{SignedDuration, Timestamp};
use plop_protocol::{
    Bytes, Fixed, Hash, Id, KeyStatement, Outcome, Signature, Statement, device_id, encode_b64,
    sha256, verify_registration,
};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;

use crate::error::{Refusal, refuse};
use crate::state::{
    Account, Device, DeviceState, NewTransfer, Pairing, Session, State, Stored, Tell,
};
use crate::{Fake, INVITE, Verdict};

type Answer = Result<Json<Value>, Refusal>;

pub(crate) fn router(fake: Arc<Fake>) -> Router {
    let api = Router::new()
        .route("/server", get(server))
        .route("/auth/register", post(register))
        .route("/auth/login", post(login))
        .route("/auth/reset", post(reset))
        .route("/auth/join", post(join))
        .route("/auth/challenge", post(challenge))
        .route("/auth/logout", post(log_out))
        .route("/auth/password", put(change_password))
        .route("/account", get(account).patch(change_account))
        .route("/devices", get(devices).post(register_device))
        .route("/devices/self", delete(delete_self))
        .route("/devices/{id}", patch(change_device))
        .route("/devices/self/keys", put(put_keys))
        .route("/devices/self/capabilities", put(put_capabilities))
        .route("/devices/statements", post(post_statements))
        .route("/pairings", post(create_pairing))
        .route("/pairings/{id}", delete(cancel_pairing))
        .route(
            "/pairings/requests/{device}/messages",
            get(steps).post(post_step),
        )
        .route("/tags", get(tags).post(change_tags))
        .route("/transfers", get(transfers).post(create_transfer))
        .route("/transfers/{id}", get(transfer).patch(set_route))
        .route("/transfers/{id}/chunks", get(chunks))
        .route("/transfers/{id}/chunks/{n}", get(get_chunk).put(put_chunk))
        .route("/transfers/{id}/received", post(received))
        .route("/transfers/{id}/complete", post(complete))
        .route("/transfers/{id}/cancel", post(cancel))
        .route("/transfers/{id}/receipt", post(receipt))
        .route("/events", get(events))
        .layer(DefaultBodyLimit::max(MOST_CHUNK))
        .layer(middleware::from_fn_with_state(fake.clone(), interfere))
        .with_state(fake);
    Router::new().nest("/api/v1", api)
}

/// The most bytes a sealed chunk has.
const MOST_CHUNK: usize = (16 << 20) + (64 << 10);

/// Uploads of all devices at once. The real server allows this many to each.
const MOST_UPLOADS: usize = 16;

struct Upload {
    fake: Arc<Fake>,
    others: usize,
}

impl Upload {
    fn start(fake: &Arc<Fake>) -> Self {
        Self {
            others: fake.uploads.fetch_add(1, Ordering::SeqCst),
            fake: fake.clone(),
        }
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        self.fake.uploads.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Notes each request, and does to it what a test asked for.
async fn interfere(Shared(fake): Shared<Arc<Fake>>, request: Request, next: Next) -> Response {
    let path = request.uri().to_string();
    let line = format!("{} {}", request.method(), path.trim_start_matches('/'));
    let verdict = fake.judge(&line);
    let _upload = if line.starts_with("PUT transfers/") {
        let upload = Upload::start(&fake);
        if upload.others >= MOST_UPLOADS {
            return refused(request, Refusal::new(429, "rate_limited").after(1)).await;
        }
        Some(upload)
    } else {
        None
    };
    let date = fake.date();
    let mut response = match verdict {
        Verdict::Pass => next.run(request).await,
        Verdict::Refuse(status, code) => refused(request, Refusal::new(status, code)).await,
        Verdict::RefuseFor(status, code, seconds) => {
            refused(request, Refusal::new(status, code).after(seconds)).await
        }
        Verdict::LoseAnswer => {
            next.run(request).await;
            broken(b"")
        }
        Verdict::Cut => broken(b"half of a chunk"),
        Verdict::Delay(time) => {
            tokio::time::sleep(time).await;
            next.run(request).await
        }
        Verdict::AnswerLate(time) => {
            let answer = next.run(request).await;
            tokio::time::sleep(time).await;
            answer
        }
    };
    response.headers_mut().insert("date", date);
    response
}

/// Refuses a request as Go's server does: what's left of a short one is read first. A long one is
/// answered at once, and not listened to for a moment. Then its rest is read all the same, since
/// closing the connection too early would lose the answer.
async fn refused(request: Request, refusal: Refusal) -> Response {
    const SHORT: u64 = 256 << 10;
    let length = request.headers().get("content-length");
    let length = length.and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    let mut rest = request.into_body().into_data_stream();
    if length.unwrap_or(0) <= SHORT {
        while rest.next().await.is_some_and(|part| part.is_ok()) {}
        return refusal.into_response();
    }
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        while rest.next().await.is_some_and(|part| part.is_ok()) {}
    });
    ([("connection", "close")], refusal).into_response()
}

/// An answer whose connection ends before its body does.
fn broken(start: &'static [u8]) -> Response {
    let parts = [
        Ok(Part::from_static(start)),
        Err(std::io::Error::other("cut")),
    ];
    let body = Body::from_stream(futures_util::stream::iter(parts));
    Response::builder()
        .header("content-length", 1 << 20)
        .body(body)
        .expect("a valid answer")
}

/// Whoever is asking, with any sign-in at all.
struct Caller {
    token: String,
    session: Session,
}

/// A device that's registered and not revoked.
struct Registered {
    account: Id,
    device: Id,
    is_trusted: bool,
}

struct Trusted {
    account: Id,
    device: Id,
}

impl FromRequestParts<Arc<Fake>> for Caller {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, fake: &Arc<Fake>) -> Result<Self, Refusal> {
        let header = |name| parts.headers.get(name).and_then(|v| v.to_str().ok());
        if header("plop-client").is_none_or(|c| !c.contains('/')) {
            return refuse(400, "invalid_request");
        }
        let token = header("authorization").and_then(|v| v.strip_prefix("Bearer "));
        let token = token.unwrap_or_default().to_owned();
        match fake.state().sessions.get(&token) {
            Some(session) => Ok(Self {
                session: session.clone(),
                token,
            }),
            None => refuse(401, "signed_out"),
        }
    }
}

impl FromRequestParts<Arc<Fake>> for Registered {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, fake: &Arc<Fake>) -> Result<Self, Refusal> {
        let Session {
            account, device, ..
        } = Caller::from_request_parts(parts, fake).await?.session;
        let Some(device) = device else {
            return refuse(403, "not_trusted");
        };
        let mut state = fake.state();
        let known = &state.account(&account).devices[&device];
        if known.state == DeviceState::Revoked {
            return Err(Refusal::revoked(known.keep_received));
        }
        let state = known.state;
        Ok(Self {
            account,
            device,
            is_trusted: state == DeviceState::Trusted,
        })
    }
}

impl FromRequestParts<Arc<Fake>> for Trusted {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, fake: &Arc<Fake>) -> Result<Self, Refusal> {
        let Registered {
            account,
            device,
            is_trusted,
        } = Registered::from_request_parts(parts, fake).await?;
        if is_trusted {
            Ok(Self { account, device })
        } else {
            refuse(403, "not_trusted")
        }
    }
}

// Sign-in

#[derive(Deserialize)]
struct Credentials {
    #[serde(default)]
    invite: String,
    username: String,
    #[serde(default)]
    code: String,
    password: String,
}

fn start_session(fake: &Fake, account: Id) -> Answer {
    let token = encode_b64(&plop_protocol::random::<32>());
    let mut state = fake.state();
    let username = state.account(&account).username.clone();
    state.sessions.insert(
        token.clone(),
        Session {
            account,
            device: None,
            claimed_by: None,
            challenge: None,
        },
    );
    Ok(Json(json!({ "username": username, "token": token })))
}

async fn register(Shared(fake): Shared<Arc<Fake>>, Json(new): Json<Credentials>) -> Answer {
    if new.invite != INVITE {
        return refuse(400, "invalid_code");
    }
    if fake.account_named(&new.username).is_some() {
        return refuse(409, "conflict");
    }
    let id = Id::random();
    let account = Account {
        username: new.username,
        password: Some(new.password),
        reset_code: None,
        password_changed: None,
        devices: Default::default(),
        statements: vec![],
        default_destination: None,
        tags: Default::default(),
    };
    fake.state().accounts.insert(id, account);
    start_session(&fake, id)
}

async fn login(Shared(fake): Shared<Arc<Fake>>, Json(who): Json<Credentials>) -> Answer {
    let Some(id) = fake.account_named(&who.username) else {
        return refuse(403, "forbidden");
    };
    if fake.state().account(&id).password.as_ref() != Some(&who.password) {
        return refuse(403, "forbidden");
    }
    start_session(&fake, id)
}

async fn reset(Shared(fake): Shared<Arc<Fake>>, Json(who): Json<Credentials>) -> Answer {
    let Some(id) = fake.account_named(&who.username) else {
        return refuse(400, "invalid_code");
    };
    {
        let mut state = fake.state();
        let account = state.account(&id);
        if account.reset_code.as_ref() != Some(&who.code) {
            return refuse(400, "invalid_code");
        }
        account.reset_code = None;
        account.password = Some(who.password);
        account.password_changed = Some((Timestamp::now(), None));
    }
    start_session(&fake, id)
}

#[derive(Deserialize)]
struct Join {
    pairing_id: Option<Id>,
    join_token: Option<Fixed<32>>,
    code: Option<String>,
}

async fn join(Shared(fake): Shared<Arc<Fake>>, Json(join): Json<Join>) -> Answer {
    let account = {
        let mut state = fake.state();
        let found = state.pairings.iter_mut().find(|(id, pairing)| {
            let by_token = join.pairing_id == Some(**id)
                && join
                    .join_token
                    .is_some_and(|t| sha256(&t.0) == pairing.join_token_hash);
            by_token || join.code.as_ref() == Some(&pairing.code)
        });
        match found {
            Some((_, pairing)) if !pairing.used => pairing.account,
            Some(_) => return refuse(409, "conflict"),
            _ => return refuse(400, "invalid_code"),
        }
    };
    start_session(&fake, account)
}

async fn challenge(Shared(fake): Shared<Arc<Fake>>, caller: Caller) -> Answer {
    let challenge: Hash = Fixed(plop_protocol::random());
    let mut state = fake.state();
    let session = state.sessions.get_mut(&caller.token).expect("just found");
    session.challenge = Some(challenge);
    Ok(Json(json!({
        "challenge": challenge,
        "account_id": caller.session.account,
    })))
}

async fn log_out(Shared(fake): Shared<Arc<Fake>>, caller: Caller) -> Result<StatusCode, Refusal> {
    let mut state = fake.state();
    if let Some(device) = caller.session.device {
        let known = &state.account(&caller.session.account).devices[&device];
        if known.state == DeviceState::Revoked {
            return Err(Refusal::revoked(known.keep_received));
        }
    }
    state.sessions.remove(&caller.token);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct NewPassword {
    new: String,
}

async fn change_password(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Json(password): Json<NewPassword>,
) -> StatusCode {
    let mut state = fake.state();
    let account = state.account(&who.account);
    account.password = Some(password.new);
    account.password_changed = Some((Timestamp::now(), Some(who.device)));
    state.tell_trusted(&who.account, &json!({"type": "account"}));
    StatusCode::NO_CONTENT
}

async fn server(Shared(fake): Shared<Arc<Fake>>) -> Json<Value> {
    let state = fake.state();
    let mut features = vec![];
    if !state.has_no_direct {
        features.push("direct");
    }
    if !state.is_older {
        features.extend(["push", "keep_received"]);
    }
    if !state.has_no_tags {
        features.push("tags");
    }
    Json(json!({ "protocol": 1, "features": features, "stun": state.stun }))
}

async fn account(Shared(fake): Shared<Arc<Fake>>, who: Trusted) -> Answer {
    describe_account(&mut fake.state(), &who)
}

fn describe_account(state: &mut State, who: &Trusted) -> Answer {
    let (policy, is_older) = (state.policy.describe(), state.is_older);
    let account = state.account(&who.account);
    let mut answer = json!({
        "id": who.account,
        "username": account.username,
        "policy": policy,
        "password_changed_at": account.password_changed.map(|(at, _)| at),
        "password_changed_by": account.password_changed.and_then(|(_, by)| by),
    });
    if !is_older {
        answer["default_destination"] = json!(account.default_destination);
    }
    Ok(Json(answer))
}

#[derive(Deserialize)]
struct AccountChange {
    /// None when it's left out, which is refused.
    #[serde(default, deserialize_with = "even_null")]
    default_destination: Option<Option<Id>>,
}

async fn change_account(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Json(change): Json<AccountChange>,
) -> Answer {
    let mut state = fake.state();
    if state.is_older {
        return refuse(405, "invalid_request");
    }
    let Some(to) = change.default_destination else {
        return refuse(400, "invalid_request");
    };
    state.check_default(&who.account, to)?;
    state.account(&who.account).default_destination = to;
    state.tell_trusted(&who.account, &json!({"type": "account"}));
    describe_account(&mut state, &who)
}

// Tags

#[derive(Deserialize)]
struct After {
    after: Option<i64>,
}

async fn tags(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Query(After { after }): Query<After>,
) -> Answer {
    let mut state = fake.state();
    if state.has_no_tags {
        return refuse(404, "not_found");
    }
    Ok(Json(state.account(&who.account).tags.after(after)))
}

#[derive(Deserialize)]
struct TagChanges {
    changes: Vec<Value>,
}

async fn change_tags(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Json(new): Json<TagChanges>,
) -> Answer {
    let mut state = fake.state();
    if state.has_no_tags {
        return refuse(404, "not_found");
    }
    let changed = state.change_tags(&who.account, &new.changes);
    changed
        .map(Json)
        .ok_or(Refusal::new(400, "invalid_request"))
}

// Devices

#[derive(Deserialize)]
struct NewDevice {
    kind: String,
    platform: String,
    name: String,
    #[serde(flatten)]
    keys: KeyStatement,
    challenge: Bytes,
    proof: Signature,
    capabilities: Value,
}

async fn register_device(
    Shared(fake): Shared<Arc<Fake>>,
    caller: Caller,
    Json(new): Json<NewDevice>,
) -> Answer {
    let account = caller.session.account;
    let id = device_id(&new.keys.sign_pub);
    let challenge = caller.session.challenge.map(|c| c.0.to_vec());
    let proven = verify_registration(&account, &new.challenge.0, &new.keys, &new.proof).is_ok()
        && new.keys.verify(&account, &id).is_ok()
        && challenge == Some(new.challenge.0);
    if !proven {
        return refuse(400, "invalid_signature");
    }
    if caller.session.claimed_by.is_some_and(|by| by != id) {
        return refuse(409, "conflict");
    }
    let mut state = fake.state();
    let known = state.account(&account);
    let device_state = match known.devices.get(&id) {
        Some(known) if known.state == DeviceState::Revoked => {
            return Err(Refusal::revoked(known.keep_received));
        }
        Some(known) if known.state == DeviceState::Trusted => DeviceState::Trusted,
        _ if known
            .devices
            .values()
            .all(|d| d.state == DeviceState::Pending) =>
        {
            DeviceState::Trusted
        }
        _ => DeviceState::Pending,
    };
    // One that returns keeps the name it was given here.
    let before = known.devices.get(&id);
    let name = before.map(|d| d.name.clone());
    let default_destination = before.and_then(|d| d.default_destination);
    let push = before.is_some_and(|d| d.push);
    let device = Device {
        state: device_state,
        kind: new.kind,
        platform: new.platform,
        name: name.unwrap_or(new.name),
        keys: new.keys,
        capabilities: new.capabilities,
        last_seen_at: None,
        default_destination,
        push,
        keep_received: false,
    };
    known.devices.insert(id, device);
    let token = encode_b64(&plop_protocol::random::<32>());
    let session = Session {
        account,
        device: Some(id),
        claimed_by: Some(id),
        challenge: None,
    };
    state.sessions.insert(token.clone(), session);
    if let Some(sign_in) = state.sessions.get_mut(&caller.token) {
        sign_in.claimed_by = Some(id);
    }
    if device_state == DeviceState::Pending {
        let event = json!({"type": "pairing_request", "device_id": id});
        state.tell_trusted(&account, &event);
    }
    Ok(Json(json!({
        "device": state.describe_device(&account, &id),
        "token": token,
    })))
}

async fn devices(Shared(fake): Shared<Arc<Fake>>, who: Registered) -> Answer {
    let mut state = fake.state();
    let (mut ids, statements) = {
        let account = state.account(&who.account);
        let ids: Vec<Id> = account.devices.keys().copied().collect();
        (ids, account.statements.clone())
    };
    if !who.is_trusted {
        // The fake doesn't know which device it's pairing with, so it lists all trusted ones.
        ids.retain(|id| {
            let device = &state.accounts[&who.account].devices[id];
            *id == who.device || device.state == DeviceState::Trusted
        });
    }
    let devices: Vec<Value> = ids
        .iter()
        .map(|id| state.describe_device(&who.account, id))
        .collect();
    let mut answer = json!({"devices": devices, "statements": statements});
    fake.alter_devices(&mut answer);
    Ok(Json(answer))
}

async fn delete_self(Shared(fake): Shared<Arc<Fake>>, who: Registered) -> StatusCode {
    let mut state = fake.state();
    state.revoke(&who.account, &who.device);
    state.forget(&who.account, &who.device);
    state.tell_trusted(&who.account, &json!({"type": "devices"}));
    StatusCode::NO_CONTENT
}

#[derive(Deserialize)]
struct DeviceChange {
    name: Option<String>,
    /// None when it's left out, which isn't the same as null.
    #[serde(default, deserialize_with = "even_null")]
    default_destination: Option<Option<Id>>,
}

fn even_null<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Option<Id>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

async fn change_device(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Path(device): Path<String>,
    Json(change): Json<DeviceChange>,
) -> Answer {
    let device = read_id(&device)?;
    let mut state = fake.state();
    let to = change.default_destination.filter(|_| !state.is_older);
    if let Some(to) = to {
        if to == Some(device) {
            return refuse(400, "invalid_request");
        }
        state.check_default(&who.account, to)?;
    }
    let Some(known) = state.account(&who.account).devices.get_mut(&device) else {
        return refuse(404, "not_found");
    };
    if let Some(name) = change.name {
        known.name = name;
    }
    if let Some(to) = to {
        known.default_destination = to;
    }
    state.tell_trusted(&who.account, &json!({"type": "devices"}));
    Ok(Json(state.describe_device(&who.account, &device)))
}

#[derive(Deserialize)]
struct NewKeys {
    enc_pub: Hash,
    key_no: u64,
    key_sig: Signature,
}

async fn put_keys(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Json(new): Json<NewKeys>,
) -> Result<StatusCode, Refusal> {
    let mut state = fake.state();
    let device = state.account(&who.account).devices.get_mut(&who.device);
    let device = device.expect("it's asking");
    let keys = KeyStatement {
        sign_pub: device.keys.sign_pub,
        enc_pub: new.enc_pub,
        key_no: new.key_no,
        key_sig: new.key_sig,
    };
    if keys.verify(&who.account, &who.device).is_err() {
        return refuse(400, "invalid_signature");
    }
    if keys.key_no <= device.keys.key_no && keys != device.keys {
        return refuse(409, "conflict");
    }
    device.keys = keys;
    state.tell_trusted(&who.account, &json!({"type": "devices"}));
    Ok(StatusCode::NO_CONTENT)
}

async fn put_capabilities(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Json(capabilities): Json<Value>,
) -> Answer {
    if !capabilities.is_object() {
        return refuse(400, "invalid_request");
    }
    let mut state = fake.state();
    let device = state.account(&who.account).devices.get_mut(&who.device);
    device.expect("it's asking").capabilities = capabilities;
    state.tell_trusted(&who.account, &json!({"type": "devices"}));
    Ok(Json(state.describe_device(&who.account, &who.device)))
}

#[derive(Deserialize)]
struct Statements {
    statements: Vec<Statement>,
    #[serde(default)]
    keep_received: bool,
}

async fn post_statements(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Json(new): Json<Statements>,
) -> Result<StatusCode, Refusal> {
    fake.state()
        .add_statements(who.account, new.statements, new.keep_received)?;
    Ok(StatusCode::NO_CONTENT)
}

// Pairing

#[derive(Deserialize)]
struct NewPairing {
    pairing_id: Id,
    join_token_hash: Hash,
}

async fn create_pairing(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Json(new): Json<NewPairing>,
) -> Answer {
    const LETTERS: &[u8] = b"23456789ABCDEFGHJKMNPQRSTVWXYZ";
    let code = plop_protocol::random::<8>().map(|b| LETTERS[b as usize % LETTERS.len()]);
    let code: String = code.map(char::from).iter().collect();
    let pairing = Pairing {
        account: who.account,
        maker: who.device,
        join_token_hash: new.join_token_hash,
        code: code.clone(),
        used: false,
    };
    fake.state().pairings.insert(new.pairing_id, pairing);
    let expires_at = Timestamp::now() + SignedDuration::from_mins(10);
    Ok(Json(json!({"code": code, "expires_at": expires_at})))
}

async fn cancel_pairing(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Path(id): Path<String>,
) -> Result<StatusCode, Refusal> {
    let id = read_id(&id)?;
    let mut state = fake.state();
    match state.pairings.get(&id) {
        Some(pairing) if pairing.maker == who.device => {
            state.pairings.remove(&id);
            Ok(StatusCode::NO_CONTENT)
        }
        _ => refuse(404, "not_found"),
    }
}

async fn steps(
    Shared(fake): Shared<Arc<Fake>>,
    who: Registered,
    Path(device): Path<String>,
) -> Answer {
    let device = read_id(&device)?;
    if !who.is_trusted && device != who.device {
        return refuse(404, "not_found");
    }
    let messages = fake.state().steps.get(&device).cloned();
    let mut messages = messages.unwrap_or_default();
    fake.alter_steps(&mut messages);
    Ok(Json(json!({ "messages": messages })))
}

async fn post_step(
    Shared(fake): Shared<Arc<Fake>>,
    who: Registered,
    Path(device): Path<String>,
    Json(step): Json<Value>,
) -> Result<StatusCode, Refusal> {
    let joining = read_id(&device)?;
    let mut state = fake.state();
    if !state.account(&who.account).devices.contains_key(&joining) {
        return refuse(404, "not_found");
    }
    let is_joining = who.device == joining;
    let name = step["step"].as_str().unwrap_or_default().to_owned();
    let steps = state.steps.entry(joining).or_default();
    let has = |wanted: &str| {
        let commit = steps.iter().rposition(|s| s["step"] == "commit");
        let newest = &steps[commit.unwrap_or(0)..];
        newest.iter().any(|s| s["step"] == wanted)
    };
    let allowed = match name.as_str() {
        "qr" => is_joining,
        "commit" => !is_joining && who.is_trusted,
        "nonce_b" => is_joining && has("commit") && !has("nonce_b"),
        "nonce_a" => !is_joining && has("nonce_b") && !has("nonce_a"),
        "approve" => has("nonce_a") || !is_joining && has("qr"),
        "reject" => true,
        _ => return refuse(400, "invalid_request"),
    };
    if !allowed {
        return refuse(409, "wrong_state");
    }
    steps.push(step.clone());
    if name == "qr" {
        let pairing: Option<Id> = serde_json::from_value(step["pairing_id"].clone()).ok();
        if let Some(pairing) = pairing.and_then(|id| state.pairings.get_mut(&id)) {
            pairing.used = true;
        }
    }
    if !step["approval"].is_null() {
        let approval = serde_json::from_value(step["approval"].clone());
        let approval = approval.map_err(|_| Refusal::new(400, "invalid_request"))?;
        state.add_statements(who.account, vec![approval], false)?;
    }
    let event = json!({"type": "pairing", "step": name});
    state.tell(&joining, event.clone());
    state.tell_trusted(&who.account, &event);
    let known = &state.account(&who.account).devices[&joining];
    if name == "reject" && known.state == DeviceState::Pending {
        state.forget(&who.account, &joining);
        state.tell_trusted(&who.account, &json!({"type": "devices"}));
    }
    Ok(StatusCode::NO_CONTENT)
}

// Transfers

#[derive(Deserialize)]
struct Filter {
    state: Option<String>,
    after: Option<Id>,
}

async fn transfers(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Query(filter): Query<Filter>,
) -> Answer {
    let state = fake.state();
    let wanted = |state| {
        let states = filter.state.as_deref();
        states.is_none_or(|states| states.split(',').any(|s| s == state))
    };
    let mut newest_first = state.transfers.iter().rev();
    if let Some(after) = filter.after {
        newest_first.by_ref().find(|t| t.new.id == after);
    }
    let found: Vec<Value> = newest_first
        .filter(|t| t.sender == who.device || t.new.destination_id == who.device)
        .filter(|t| wanted(t.state))
        .take(100)
        // Nobody's ID: the list leaves out the sealed parts.
        .map(|t| t.describe(&Fixed([0; 16])))
        .collect();
    Ok(Json(json!({ "transfers": found })))
}

async fn create_transfer(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Json(new): Json<NewTransfer>,
) -> Answer {
    let mut state = fake.state();
    state.create(who.account, who.device, new).map(Json)
}

async fn transfer(Shared(fake): Shared<Arc<Fake>>, who: Trusted, Path(id): Path<String>) -> Answer {
    let mut state = fake.state();
    let found = state.transfer(&who.device, &read_id(&id)?)?;
    Ok(Json(found.describe(&who.device)))
}

#[derive(Deserialize)]
struct Taken {
    route: Value,
}

async fn set_route(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Path(id): Path<String>,
    Json(taken): Json<Taken>,
) -> Answer {
    let mut state = fake.state();
    let found = state.transfer(&who.device, &read_id(&id)?)?;
    if found.sender != who.device || !taken.route.is_object() {
        return refuse(400, "invalid_request");
    }
    found.route = Some(taken.route);
    Ok(Json(found.describe(&who.device)))
}

async fn chunks(Shared(fake): Shared<Arc<Fake>>, who: Trusted, Path(id): Path<String>) -> Answer {
    let mut state = fake.state();
    let found = state.transfer(&who.device, &read_id(&id)?)?;
    Ok(Json(json!({
        "stored": ranges(found.stored.keys()),
        "received": ranges(found.received.iter()),
    })))
}

pub(crate) fn ranges<'a>(chunks: impl Iterator<Item = &'a u64>) -> Vec<[u64; 2]> {
    let mut ranges: Vec<[u64; 2]> = vec![];
    for chunk in chunks {
        match ranges.last_mut() {
            Some([_, last]) if *last + 1 == *chunk => *last = *chunk,
            _ => ranges.push([*chunk, *chunk]),
        }
    }
    ranges
}

async fn put_chunk(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Path((id, chunk)): Path<(String, u64)>,
    mut request: Request,
) -> Result<StatusCode, Response> {
    let body = std::mem::take(request.body_mut());
    let known = read_id(&id).and_then(|id| Ok((id, admit(&mut fake.state(), &who, &id, chunk)?)));
    let (id, is_there) = match known {
        Ok(known) => known,
        Err(refusal) => {
            *request.body_mut() = body;
            return Err(refused(request, refusal).await);
        }
    };
    let time = *fake.chunk_time.lock().unwrap();
    let mut rest = body.into_data_stream();
    let reading = tokio::time::timeout(time, read_chunk(&fake, &mut rest));
    let body = match reading.await.unwrap_or(Err(Refusal::cut_short())) {
        Ok(body) => body,
        Err(refusal) => {
            *request.body_mut() = Body::from_stream(rest);
            return Err(refused(request, refusal).await);
        }
    };
    if is_there {
        return Ok(StatusCode::NO_CONTENT);
    }
    let digest = request.headers().get("content-digest");
    let kept = keep_chunk(&fake, &who, id, chunk, digest, body).await;
    kept.map_err(Refusal::into_response)
}

/// Whether a chunk is there already, or why it isn't taken. The server says so before it reads it.
fn admit(state: &mut State, who: &Trusted, id: &Id, chunk: u64) -> Result<bool, Refusal> {
    let found = state.transfer(&who.device, id)?;
    if found.state != "open" {
        return refuse(409, "wrong_state");
    }
    if chunk >= found.new.chunks || who.device != found.sender {
        return refuse(400, "invalid_request");
    }
    Ok(found.received.contains(&chunk) || found.stored.contains_key(&chunk))
}

async fn read_chunk(fake: &Fake, rest: &mut BodyDataStream) -> Result<Part, Refusal> {
    let mut chunk = Vec::new();
    while let Some(part) = rest.next().await {
        let part = part.map_err(|_| Refusal::cut_short())?;
        if chunk.len() + part.len() > MOST_CHUNK {
            return refuse(413, "too_large");
        }
        chunk.extend_from_slice(&part);
        fake.come_in(part.len()).await;
    }
    Ok(chunk.into())
}

async fn keep_chunk(
    fake: &Fake,
    who: &Trusted,
    id: Id,
    chunk: u64,
    digest: Option<&HeaderValue>,
    body: Part,
) -> Result<StatusCode, Refusal> {
    let expected = digest.and_then(|v| v.to_str().ok());
    let hashed = body.clone();
    let hash = tokio::task::spawn_blocking(move || digest_header(&hashed)).await;
    if expected != hash.ok().as_deref() {
        return refuse(422, "digest_mismatch");
    }
    let folder = fake.state().folder.clone();
    let keep = move || Stored::keep(body, folder.as_deref());
    let kept = tokio::task::spawn_blocking(keep).await;
    let kept = kept.expect("keeping a chunk doesn't panic");
    let Ok(kept) = kept else {
        return refuse(503, "unavailable");
    };
    // It may have ended meanwhile.
    let mut state = fake.state();
    let is_there = admit(&mut state, who, &id, chunk)?;
    if !is_there {
        state.reserve_late(&id)?;
        let found = state.transfer(&who.device, &id)?;
        found.stored.entry(chunk).or_insert(Arc::new(kept));
    }
    state.renew(&id);
    state.changed(&id);
    Ok(StatusCode::NO_CONTENT)
}

async fn get_chunk(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Path((id, chunk)): Path<(String, u64)>,
) -> Result<Response, Refusal> {
    let id = read_id(&id)?;
    let (stored, gone) = {
        let mut state = fake.state();
        let found = state.transfer(&who.device, &id)?;
        let gone = found.received.contains(&chunk);
        (found.stored.get(&chunk).cloned(), gone)
    };
    let Some(stored) = stored else {
        let missing = Refusal::new(404, "not_found");
        // Without a time to come back, it was reported received and is gone.
        return Err(if gone { missing } else { missing.after(1) });
    };
    let read = move || {
        let sealed = fake.alter_chunk(chunk, stored.read());
        (digest_header(&sealed), sealed)
    };
    let read = tokio::task::spawn_blocking(read).await;
    let (digest, sealed) = read.expect("reading a chunk doesn't panic");
    Ok(([("content-digest", digest)], sealed).into_response())
}

fn digest_header(body: &[u8]) -> String {
    format!("sha-256=:{}:", STANDARD.encode(sha256(body).0))
}

#[derive(Deserialize)]
struct Ranges {
    ranges: Vec<[u64; 2]>,
}

async fn received(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Path(id): Path<String>,
    Json(report): Json<Ranges>,
) -> Answer {
    let id = read_id(&id)?;
    let mut state = fake.state();
    let relay = state.policy.is_relay();
    let found = state.transfer(&who.device, &id)?;
    if found.is_final() {
        // Its receipt overtook what was reported before.
        return match found.state {
            "delivered" => Ok(Json(found.describe(&who.device))),
            _ => refuse(409, "wrong_state"),
        };
    }
    for [first, last] in report.ranges {
        for chunk in first..=last.min(found.new.chunks - 1) {
            found.received.insert(chunk);
            if relay {
                found.stored.remove(&chunk);
            }
        }
    }
    let answer = found.describe(&who.device);
    state.renew(&id);
    state.changed(&id);
    Ok(Json(answer))
}

#[derive(Deserialize)]
struct Completion {
    sealed_trailer: Bytes,
}

async fn complete(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Path(id): Path<String>,
    Json(body): Json<Completion>,
) -> Answer {
    let id = read_id(&id)?;
    let mut state = fake.state();
    state
        .complete(&who.device, &id, body.sealed_trailer)
        .map(Json)
}

async fn cancel(Shared(fake): Shared<Arc<Fake>>, who: Trusted, Path(id): Path<String>) -> Answer {
    let id = read_id(&id)?;
    let mut state = fake.state();
    if state.transfer(&who.device, &id)?.is_final() {
        let found = state.transfer(&who.device, &id)?;
        if found.state != "canceled" {
            return refuse(409, "wrong_state");
        }
    } else {
        state.end_transfer(&id, "canceled", None);
    }
    Ok(Json(
        state.transfer(&who.device, &id)?.describe(&who.device),
    ))
}

#[derive(Deserialize)]
struct ReceiptBody {
    result: Outcome,
    reason: Option<String>,
    receipt: Signature,
}

async fn receipt(
    Shared(fake): Shared<Arc<Fake>>,
    who: Trusted,
    Path(id): Path<String>,
    Json(body): Json<ReceiptBody>,
) -> Answer {
    let id = read_id(&id)?;
    let mut state = fake.state();
    let reason = body.reason.as_deref();
    state
        .finish(&who.device, &id, body.result, reason, body.receipt)
        .map(Json)
}

fn read_id(text: &str) -> Result<Id, Refusal> {
    serde_json::from_value(text.into()).map_err(|_| Refusal::new(400, "invalid_request"))
}

// Events

async fn events(
    Shared(fake): Shared<Arc<Fake>>,
    who: Registered,
    upgrade: WebSocketUpgrade,
) -> Response {
    upgrade.on_upgrade(move |socket| talk(fake, who, socket))
}

async fn talk(fake: Arc<Fake>, who: Registered, mut socket: WebSocket) {
    let (sender, mut news) = unbounded_channel();
    let number = fake.next_number();
    {
        let mut state = fake.state();
        let hello = json!({"type": "hello", "server_version": "fake", "heartbeat_seconds": 30});
        let _ = sender.send(Tell::Event(hello));
        if let Some((_, older)) = state.sockets.insert(who.device, (number, sender)) {
            let _ = older.send(Tell::Close(4004));
        }
        let account = state.account(&who.account);
        if let Some(device) = account.devices.get_mut(&who.device) {
            device.last_seen_at = Some(Timestamp::now());
        }
        let event = json!({"type": "presence", "device_id": who.device, "online": true});
        state.tell_trusted(&who.account, &event);
    }
    let mut heartbeat = tokio::time::interval(fake.heartbeat);
    heartbeat.tick().await;
    loop {
        let message = tokio::select! {
            _ = heartbeat.tick(), if !fake.is_silent() => json!({"type": "ping"}),
            told = news.recv() => match told {
                Some(Tell::Event(_)) if fake.is_silent() => continue,
                Some(Tell::Event(event)) => event,
                Some(Tell::Close(code)) => {
                    let frame = CloseFrame { code, reason: "".into() };
                    let _ = socket.send(Message::Close(Some(frame))).await;
                    break;
                }
                Some(Tell::Cut) | None => break,
            },
            heard = socket.recv() => match heard {
                Some(Ok(Message::Text(message))) => {
                    fake.pass_on(&who.device, &message);
                    continue;
                }
                Some(Ok(_)) => continue,
                _ => break,
            },
        };
        if socket
            .send(Message::text(message.to_string()))
            .await
            .is_err()
        {
            break;
        }
    }
    let mut state = fake.state();
    if state
        .sockets
        .get(&who.device)
        .is_some_and(|(n, _)| *n == number)
    {
        state.sockets.remove(&who.device);
        let event = json!({"type": "presence", "device_id": who.device, "online": false});
        state.tell_trusted(&who.account, &event);
    }
}
