//! The event connection, and the work its hints lead to. Events only say that something changed;
//! what is true comes from the API.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use plop_protocol::Id;
use serde::Deserialize;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};

use crate::account::{self, Session};
use crate::api::{Code, ServerState};
use crate::direct::Envelope;
use crate::engine::{Backoff, Core, lock};
use crate::error::{Error, Result};
use crate::store::now;
use crate::view::{Connection, Event, SignedOut};
use crate::{devices, pairing, tags, transfers};

/// Far more than any event needs.
const MAX_MESSAGE: usize = 256 << 10;

/// What the server said has changed, until the API has been asked about it.
#[derive(Default)]
pub(crate) struct Work {
    pending: Mutex<Pending>,
    wake: Notify,
    /// The server can be reached again, so there's no use in waiting before the next try.
    connected: Notify,
    /// The same two for the tags, which nothing else waits for.
    tags: Notify,
    tags_connected: Notify,
}

#[derive(Default)]
struct Pending {
    devices: bool,
    pairing: bool,
    account: bool,
    all_transfers: bool,
    transfers: Vec<(Id, ServerState)>,
}

impl Work {
    fn add(&self, change: impl FnOnce(&mut Pending)) {
        change(&mut lock(&self.pending));
        self.wake.notify_one();
    }

    /// Asks about everything, as after every new connection.
    pub fn everything(&self) {
        self.add(|p| {
            (p.devices, p.pairing, p.account, p.all_transfers) = (true, true, true, true);
        });
        self.connected.notify_one();
        self.tags_connected.notify_one();
    }

    pub fn devices(&self) {
        self.add(|p| p.devices = true);
    }

    pub fn transfer(&self, id: Id, state: ServerState) {
        self.add(|p| p.transfers.push((id, state)));
    }

    pub fn account(&self) {
        self.add(|p| p.account = true);
    }

    pub fn tags(&self) {
        self.tags.notify_one();
    }

    pub fn pairing(&self) {
        self.add(|p| (p.devices, p.pairing) = (true, true));
    }
}

/// Does the pending work, for as long as the session lasts. What fails is tried until it works:
/// it may be the only word of a transfer.
pub(crate) async fn work(core: Arc<Core>, session: Arc<Session>) {
    let mut backoff = Backoff::new(&core.options.timing);
    loop {
        session.work.wake.notified().await;
        while let Err(error) = work_once(&core, &session).await {
            if session.ended_by(&core, &error) {
                return;
            }
            tracing::warn!(err = %error.for_log(), "couldn't catch up with the server");
            core.heed(&error);
            tokio::select! {
                () = tokio::time::sleep(backoff.next()) => {}
                () = session.work.connected.notified() => {}
            }
        }
        backoff.reset();
    }
}

/// Lines up the tags with the server whenever either has news, for as long as the session lasts.
/// It's on its own, so that no trouble with them holds up a transfer.
pub(crate) async fn keep_tags(core: Arc<Core>, session: Arc<Session>) {
    let mut backoff = Backoff::new(&core.options.timing);
    loop {
        session.work.tags.notified().await;
        // Asking about the account says whether the server keeps any, and then leads here again.
        if !session.has_tags() {
            continue;
        }
        while let Err(error) = tags::sync(&core, &session).await {
            if session.ended_by(&core, &error) {
                return;
            }
            tracing::warn!(err = %error.for_log(), "couldn't line up the tags");
            core.heed(&error);
            // What the server asked for counts even when it was reached anew.
            tokio::time::sleep(retry_after(&error).unwrap_or_default()).await;
            tokio::select! {
                () = tokio::time::sleep(backoff.next()) => {}
                () = session.work.tags_connected.notified() => {}
            }
        }
        backoff.reset();
    }
}

/// Does each kind of work, whether or not another one fails, and puts back what failed. Returns
/// the first error.
async fn work_once(core: &Arc<Core>, session: &Arc<Session>) -> Result<()> {
    let pending = &session.work.pending;
    let mut result = Ok(());
    let (devices, pairing) = {
        let mut pending = lock(pending);
        (
            std::mem::take(&mut pending.devices),
            std::mem::take(&mut pending.pairing),
        )
    };
    if devices || pairing {
        // Everything else relies on knowing whom to trust.
        devices::refresh(core, session).await.inspect_err(|_| {
            let mut pending = lock(pending);
            pending.devices = true;
            pending.pairing |= pairing;
        })?;
    }
    if pairing {
        result = pairing::refresh(core, session)
            .await
            .inspect_err(|_| lock(pending).pairing = true);
    }
    if devices || pairing {
        devices::announce_waiting(core, session);
    }
    if !session.is_trusted() {
        return result;
    }
    if std::mem::take(&mut lock(pending).all_transfers) {
        let caught_up = transfers::catch_up(core, session)
            .await
            .inspect_err(|_| lock(pending).all_transfers = true);
        result = result.and(caught_up);
    }
    let mut changed = std::mem::take(&mut lock(pending).transfers).into_iter();
    while let Some((id, state)) = changed.next() {
        if let Err(error) = transfers::changed(core, session, id, state).await {
            let left = std::iter::once((id, state)).chain(changed);
            lock(pending).transfers.splice(..0, left);
            result = result.and(Err(error));
            break;
        }
    }
    if std::mem::take(&mut lock(pending).account) {
        let checked = account::refresh(core, session)
            .await
            .inspect_err(|_| lock(pending).account = true);
        result = result.and(checked);
    }
    result
}

/// Why a connection ended.
enum End {
    Lost(String),
    /// The server is restarting.
    Closing,
    Revoked,
    SignedOut,
    TooOld,
    Replaced,
}

/// Keeps one event connection open, for as long as the session lasts.
pub(crate) async fn stay_connected(core: Arc<Core>, session: Arc<Session>) {
    let mut backoff = Backoff::new(&core.options.timing);
    loop {
        core.emit(Event::Connection(Connection::Connecting));
        let stopped = match connect(&core, &session, &mut backoff).await {
            End::Lost(why) => {
                let wait = backoff.next();
                core.emit(Event::Connection(Connection::Retrying {
                    why,
                    next_try: now() + wait.as_secs().cast_signed(),
                }));
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = session.reconnect.notified() => backoff.reset(),
                }
                continue;
            }
            End::Closing => {
                backoff.reset();
                let wait = backoff.next();
                core.emit(Event::Connection(Connection::Retrying {
                    why: "The server is restarting.".into(),
                    next_try: now() + wait.as_secs().cast_signed(),
                }));
                tokio::time::sleep(wait).await;
                continue;
            }
            End::Revoked => return account::end_later(&core, &session, SignedOut::Removed),
            End::SignedOut => return account::end_later(&core, &session, SignedOut::Expired),
            End::TooOld => Connection::TooOld,
            End::Replaced => Connection::Replaced,
        };
        core.emit(Event::Connection(stopped));
        session.reconnect.notified().await;
        backoff.reset();
    }
}

async fn connect(core: &Core, session: &Session, backoff: &mut Backoff) -> End {
    let mut socket = match open(session).await {
        Ok(socket) => socket,
        Err(error) => return end_of(&error),
    };
    let mut signals = session.direct.connected();
    let mut silent_at = Instant::now() + core.options.timing.silence;
    loop {
        let heard = tokio::select! {
            heard = socket.next() => heard,
            Some(signal) = signals.recv() => match socket.send(Message::text(signal)).await {
                Ok(()) => continue,
                Err(error) => return End::Lost(lost(&error)),
            },
            () = sleep_until(silent_at) => {
                return End::Lost("The connection went silent.".into());
            }
        };
        silent_at = Instant::now() + core.options.timing.silence;
        let message = match heard {
            None => return End::Lost("The server closed the connection.".into()),
            Some(Err(error)) => return End::Lost(lost(&error)),
            Some(Ok(message)) => message,
        };
        match message {
            Message::Text(text) => {
                // Unknown or malformed events are ignored: they're only hints.
                let Ok(event) = serde_json::from_str::<ServerEvent>(&text) else {
                    continue;
                };
                if matches!(event, ServerEvent::Closing) {
                    return End::Closing;
                }
                if matches!(event, ServerEvent::Hello) {
                    backoff.reset();
                    core.emit(Event::Connection(Connection::Online));
                }
                heed(core, session, event);
            }
            Message::Close(frame) => {
                return match frame.map(|f| u16::from(f.code)) {
                    Some(4001) => End::Revoked,
                    Some(4002) => End::SignedOut,
                    Some(4003) => End::TooOld,
                    Some(4004) => End::Replaced,
                    _ => End::Lost("The server closed the connection.".into()),
                };
            }
            _ => {}
        }
    }
}

type Socket = WebSocketStream<reqwest::Upgraded>;

/// Opens the WebSocket through the API's own HTTP client, so it uses the same proxy, sign-in
/// and certificates.
async fn open(session: &Session) -> Result<Socket> {
    let key = generate_key();
    let response = session.api.open_events(&key).await?;
    let accepted = response.headers().get("sec-websocket-accept");
    if accepted.is_none_or(|a| a.as_bytes() != derive_accept_key(key.as_bytes()).as_bytes()) {
        return Err(Error::BadAnswer("no WebSocket for events".into()));
    }
    let stream = response
        .upgrade()
        .await
        .map_err(|e| Error::Network(e.without_url().to_string()))?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    Ok(WebSocketStream::from_raw_socket(stream, Role::Client, Some(config)).await)
}

fn end_of(error: &Error) -> End {
    match error.code() {
        Some(Code::DeviceRevoked) => End::Revoked,
        Some(Code::SignedOut) => End::SignedOut,
        Some(Code::ClientTooOld) => End::TooOld,
        _ => End::Lost(error.to_string()),
    }
}

fn lost(error: &SocketError) -> String {
    Error::Network(error.to_string()).to_string()
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ServerEvent {
    Hello,
    Transfer {
        id: Id,
        state: ServerState,
    },
    Devices,
    Presence {
        device_id: Id,
        online: bool,
    },
    Pairing,
    PairingRequest,
    Account,
    Tags {
        revision: i64,
    },
    Signal(Envelope),
    Closing,
    #[serde(other)]
    Other,
}

fn heed(core: &Core, session: &Session, event: ServerEvent) {
    match event {
        ServerEvent::Hello => {
            session.work.everything();
            core.connected.notify_one();
        }
        ServerEvent::Transfer { id, state } => {
            // A running transfer hears at once; the rest is looked up.
            if !session.transfers.hint(&id, Some(state)) {
                session.work.transfer(id, state);
            }
        }
        ServerEvent::Devices => session.work.devices(),
        ServerEvent::Presence { device_id, online } => {
            session.set_online(core, device_id, online);
        }
        ServerEvent::Pairing | ServerEvent::PairingRequest => session.work.pairing(),
        ServerEvent::Account => session.work.account(),
        ServerEvent::Signal(envelope) => {
            if envelope.to == session.me && session.trusts(&envelope.from) {
                session.direct.hear(envelope);
            }
        }
        ServerEvent::Tags { revision } => {
            // This device's own changes come back as events too.
            if tags::is_news(core, revision) {
                session.work.tags();
            }
        }
        ServerEvent::Closing | ServerEvent::Other => {}
    }
}

/// Waits before asking again, honoring what the server said.
pub(crate) fn retry_after(error: &Error) -> Option<Duration> {
    match error {
        Error::Api { retry_after, .. } => *retry_after,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_read_and_unknown_ones_ignored() {
        let read = |json| serde_json::from_str::<ServerEvent>(json).unwrap();
        let hello = r#"{"type":"hello","server_version":"0.4.0","heartbeat_seconds":30}"#;
        assert!(matches!(read(hello), ServerEvent::Hello));
        assert!(matches!(read(r#"{"type":"ping"}"#), ServerEvent::Other));
        let id = "AAAAAAAAAAAAAAAAAAAAAA";
        let end = format!(
            r#"{{"type":"signal","to":"{id}","from":"{id}","transfer_id":"{id}","session":"{id}","kind":"end"}}"#
        );
        assert!(matches!(read(&end), ServerEvent::Signal(_)));
        let transfer =
            r#"{"type":"transfer","id":"AAAAAAAAAAAAAAAAAAAAAA","state":"open","stored":1}"#;
        assert!(matches!(
            read(transfer),
            ServerEvent::Transfer {
                state: ServerState::Open,
                ..
            }
        ));
    }
}
