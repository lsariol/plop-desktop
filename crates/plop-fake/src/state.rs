//! What the server knows, and the protocol's rules about changing it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes as Body;
use jiff::{SignedDuration, Timestamp};
use plop_protocol::{
    Bytes, Hash, Id, KeyStatement, Outcome, Route, Signature, Statement, StatementKind, sha256,
    verify_receipt, verify_transfer,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use crate::api::ranges;
use crate::error::{Refusal, refuse};
use crate::tags::Tags;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceState {
    Pending,
    Trusted,
    Revoked,
}

pub(crate) struct Device {
    pub state: DeviceState,
    pub kind: String,
    pub platform: String,
    pub name: String,
    pub keys: KeyStatement,
    pub capabilities: Value,
    pub last_seen_at: Option<Timestamp>,
    pub default_destination: Option<Id>,
    /// Whether it can be woken while it's offline.
    pub push: bool,
    /// Whether it's told to keep what it received, once it's removed.
    pub keep_received: bool,
}

pub(crate) struct Account {
    pub username: String,
    pub password: Option<String>,
    pub reset_code: Option<String>,
    pub password_changed: Option<(Timestamp, Option<Id>)>,
    pub devices: BTreeMap<Id, Device>,
    pub statements: Vec<Statement>,
    pub default_destination: Option<Id>,
    pub tags: Tags,
}

#[derive(Clone)]
pub(crate) struct Session {
    pub account: Id,
    pub device: Option<Id>,
    /// The one device that may come of a sign-in.
    pub claimed_by: Option<Id>,
    pub challenge: Option<Hash>,
}

pub(crate) struct Pairing {
    pub account: Id,
    pub maker: Id,
    pub join_token_hash: Hash,
    pub code: String,
    pub used: bool,
}

/// A sealed chunk, in memory or in a file that goes with it.
pub(crate) enum Stored {
    Here(Body),
    InFile { path: PathBuf, size: u64 },
}

impl Stored {
    /// Keeps a chunk in a folder if there's one, under a name nothing else has.
    pub fn keep(sealed: Body, folder: Option<&Path>) -> std::io::Result<Self> {
        let Some(folder) = folder else {
            return Ok(Self::Here(sealed));
        };
        let path = folder.join(format!("{:032x}", u128::from_be_bytes(Id::random().0)));
        std::fs::write(&path, &sealed)?;
        let size = sealed.len() as u64;
        Ok(Self::InFile { path, size })
    }

    pub fn size(&self) -> u64 {
        match self {
            Self::Here(sealed) => sealed.len() as u64,
            Self::InFile { size, .. } => *size,
        }
    }

    pub fn read(&self) -> Body {
        match self {
            Self::Here(sealed) => sealed.clone(),
            Self::InFile { path, .. } => {
                std::fs::read(path).expect("nobody else touches it").into()
            }
        }
    }
}

impl Drop for Stored {
    fn drop(&mut self) {
        if let Self::InFile { path, .. } = self {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(crate) struct Transfer {
    pub new: NewTransfer,
    pub account: Id,
    pub sender: Id,
    pub state: &'static str,
    pub reason: Option<String>,
    pub result: Option<Outcome>,
    pub receipt: Option<Signature>,
    pub trailer: Option<Bytes>,
    /// Which way its bytes went, as the sender says.
    pub route: Option<Value>,
    /// What it takes of the account's room.
    pub reserved: u64,
    pub stored: BTreeMap<u64, Arc<Stored>>,
    pub received: BTreeSet<u64>,
    pub created_at: Timestamp,
    pub ready_at: Option<Timestamp>,
    pub expires_at: Option<Timestamp>,
}

#[derive(Clone, PartialEq, Deserialize)]
pub struct NewTransfer {
    pub id: Id,
    pub destination_id: Id,
    pub key_no: u64,
    pub sealed_key: Bytes,
    pub sealed_manifest: Bytes,
    pub signature: Signature,
    pub chunks: u64,
    pub bytes: u64,
    #[serde(default)]
    pub direct: bool,
}

/// What two devices tell each other about a direct connection.
#[derive(Deserialize)]
pub(crate) struct Signal {
    pub to: Id,
    pub from: Option<Id>,
    pub transfer_id: Id,
    #[serde(rename = "session")]
    _session: Id,
    pub kind: String,
}

/// What an event connection is told to do.
pub(crate) enum Tell {
    Event(Value),
    Close(u16),
    /// Drops the connection without a word.
    Cut,
}

/// What every account may keep here, and for how long.
#[derive(Clone, Debug)]
pub struct Policy {
    pub name: &'static str,
    /// None until delivered.
    pub hold_seconds: Option<i64>,
    pub max_transfer_bytes: u64,
    /// The most that may wait here at once.
    pub pending_bytes: u64,
    pub pending_transfers: usize,
    /// How long an unfinished upload may stand still.
    pub open_idle: Duration,
}

impl Policy {
    pub fn queue() -> Self {
        Self {
            name: "queue",
            hold_seconds: Some(24 * 3600),
            max_transfer_bytes: 10 << 30,
            pending_bytes: 1_048_576_000,
            pending_transfers: 50,
            open_idle: Duration::from_secs(3600),
        }
    }

    pub fn vault() -> Self {
        Self {
            name: "vault",
            hold_seconds: None,
            ..Self::queue()
        }
    }

    /// Deletes chunks once they're reported, and needs the destination online.
    pub fn relay() -> Self {
        Self {
            name: "relay",
            hold_seconds: Some(600),
            open_idle: Duration::from_secs(600),
            ..Self::queue()
        }
    }

    pub(crate) fn is_relay(&self) -> bool {
        self.name == "relay"
    }

    pub(crate) fn describe(&self) -> Value {
        json!({
            "policy": self.name,
            "hold_seconds": self.hold_seconds,
            "pending_bytes": self.pending_bytes,
            "pending_transfers": self.pending_transfers,
            "max_transfer_bytes": self.max_transfer_bytes,
        })
    }
}

impl Default for Policy {
    fn default() -> Self {
        Self::queue()
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub accounts: HashMap<Id, Account>,
    pub sessions: HashMap<String, Session>,
    pub pairings: HashMap<Id, Pairing>,
    /// The messages about each device that's joining.
    pub steps: HashMap<Id, Vec<Value>>,
    /// Oldest first.
    pub transfers: Vec<Transfer>,
    pub sockets: HashMap<Id, (u64, UnboundedSender<Tell>)>,
    pub policy: Policy,
    /// Where chunks are kept, instead of in memory.
    pub folder: Option<PathBuf>,
    /// Answers as a server did before there were default destinations, waking and kept Inboxes.
    pub is_older: bool,
    pub has_no_tags: bool,
    /// Knows nothing of direct connections.
    pub has_no_direct: bool,
    /// The servers that tell a device its own address.
    pub stun: Vec<String>,
}

impl Transfer {
    pub fn is_final(&self) -> bool {
        !matches!(self.state, "open" | "ready")
    }

    pub fn missing(&self) -> Vec<u64> {
        (0..self.new.chunks)
            .filter(|c| !self.stored.contains_key(c) && !self.received.contains(c))
            .collect()
    }

    fn end(&mut self, state: &'static str, reason: Option<&str>) {
        self.state = state;
        self.reason = reason.map(str::to_owned);
        self.stored.clear();
    }

    pub fn describe(&self, viewer: &Id) -> Value {
        let sealed = *viewer == self.new.destination_id;
        json!({
            "id": self.new.id,
            "sender_id": self.sender,
            "destination_id": self.new.destination_id,
            "key_no": self.new.key_no,
            "state": self.state,
            "reason": self.reason,
            "result": self.result,
            "receipt": self.receipt,
            "chunks": self.new.chunks,
            "bytes": self.new.bytes,
            "stored": self.stored.len(),
            "received": self.received.len(),
            "direct": self.new.direct,
            "route": self.route,
            "created_at": self.created_at,
            "ready_at": self.ready_at,
            "expires_at": self.expires_at,
            "sealed_key": sealed.then_some(&self.new.sealed_key),
            "sealed_manifest": sealed.then_some(&self.new.sealed_manifest),
            "signature": sealed.then_some(&self.new.signature),
            "sealed_trailer": if sealed { self.trailer.as_ref() } else { None },
        })
    }
}

impl State {
    pub fn account(&mut self, id: &Id) -> &mut Account {
        self.accounts.get_mut(id).expect("sessions have an account")
    }

    pub fn tell(&self, device: &Id, event: Value) {
        if let Some((_, socket)) = self.sockets.get(device) {
            let _ = socket.send(Tell::Event(event));
        }
    }

    /// Whether a signal is between the two ends of an unfinished transfer.
    pub fn passes_on(&mut self, signal: &Signal, from: &Id) -> bool {
        let Ok(transfer) = self.transfer(from, &signal.transfer_id) else {
            return false;
        };
        let ends = [transfer.sender, transfer.new.destination_id];
        let kinds = ["offer", "answer", "candidate", "end"];
        !transfer.is_final()
            && signal.to != *from
            && ends.contains(&signal.to)
            && signal.from.is_none_or(|said| said == *from)
            && kinds.contains(&signal.kind.as_str())
    }

    /// Changes the tags, and tells every device if that did something.
    pub fn change_tags(&mut self, account: &Id, changes: &[Value]) -> Option<Value> {
        let tags = &mut self.account(account).tags;
        let before = tags.revision;
        let answer = tags.change(changes)?;
        let revision = tags.revision;
        if revision != before {
            self.tell_trusted(account, &json!({"type": "tags", "revision": revision}));
        }
        Some(answer)
    }

    pub fn tell_trusted(&self, account: &Id, event: &Value) {
        for (id, device) in &self.accounts[account].devices {
            if device.state == DeviceState::Trusted {
                self.tell(id, event.clone());
            }
        }
    }

    pub fn describe_device(&self, account: &Id, id: &Id) -> Value {
        let device = &self.accounts[account].devices[id];
        let mut described = json!({
            "id": id,
            "kind": device.kind,
            "platform": device.platform,
            "name": device.name,
            "state": match device.state {
                DeviceState::Pending => "pending",
                DeviceState::Trusted => "trusted",
                DeviceState::Revoked => "revoked",
            },
            "sign_pub": device.keys.sign_pub,
            "enc_pub": device.keys.enc_pub,
            "key_no": device.keys.key_no,
            "key_sig": device.keys.key_sig,
            "capabilities": device.capabilities,
            "online": self.sockets.contains_key(id),
            "last_seen_at": device.last_seen_at,
        });
        if !self.is_older {
            described["default_destination"] = json!(device.default_destination);
            described["push"] = json!(device.push);
        }
        described
    }

    /// Checks what a device or the account wants as its default.
    pub fn check_default(&mut self, account: &Id, to: Option<Id>) -> Result<(), Refusal> {
        let Some(to) = to else { return Ok(()) };
        match self.account(account).devices.get(&to).map(|d| d.state) {
            Some(DeviceState::Trusted) => Ok(()),
            Some(DeviceState::Pending) => refuse(409, "wrong_state"),
            Some(DeviceState::Revoked) => refuse(409, "destination_revoked"),
            None => refuse(404, "not_found"),
        }
    }

    /// A removed device is nobody's default any more. True if the account's changed.
    fn clear_defaults(&mut self, account: &Id, gone: &Id) -> bool {
        let known = self.account(account);
        for device in known.devices.values_mut() {
            device.default_destination = device.default_destination.filter(|to| to != gone);
        }
        let was_default = known.default_destination == Some(*gone);
        if was_default {
            known.default_destination = None;
        }
        was_default
    }

    /// Stores statements, and does what they say. The devices this removes are told to keep what
    /// they received, or not to.
    pub fn add_statements(
        &mut self,
        account: Id,
        new: Vec<Statement>,
        keep_received: bool,
    ) -> Result<(), Refusal> {
        if new.iter().any(|s| s.verify(&account).is_err()) {
            return refuse(400, "invalid_signature");
        }
        let keep_received = keep_received && !self.is_older;
        for statement in new {
            let known = self.account(&account);
            let subject = statement.subject;
            let revokes = statement.kind == StatementKind::Revocation;
            let is_first = !known
                .statements
                .iter()
                .any(|s| s.kind == StatementKind::Revocation && s.subject == subject);
            if revokes && let Some(device) = known.devices.get_mut(&subject) {
                // Whoever wants it erased wins, also later.
                device.keep_received = keep_received && (is_first || device.keep_received);
            }
            if !known.statements.contains(&statement) {
                known.statements.push(statement);
            }
            if revokes {
                self.revoke(&account, &subject);
            }
        }
        self.trust_introduced(&account);
        self.tell_trusted(&account, &json!({"type": "devices"}));
        Ok(())
    }

    /// Trusts a waiting device once it and a trusted one approved each other.
    fn trust_introduced(&mut self, account: &Id) {
        let known = self.account(account);
        let approved = |by: &Id, subject: &Id| {
            known
                .statements
                .iter()
                .any(|s| s.kind == StatementKind::Approval && s.by == *by && s.subject == *subject)
        };
        let trusted = known
            .devices
            .iter()
            .filter(|(_, d)| d.state == DeviceState::Trusted);
        let trusted: Vec<Id> = trusted.map(|(id, _)| *id).collect();
        let waiting = known
            .devices
            .iter()
            .filter(|(_, d)| d.state == DeviceState::Pending);
        let introduced: Vec<Id> = waiting
            .map(|(id, _)| *id)
            .filter(|b| trusted.iter().any(|a| approved(a, b) && approved(b, a)))
            .collect();
        for id in introduced {
            let device = known.devices.get_mut(&id).expect("just found");
            device.state = DeviceState::Trusted;
        }
    }

    /// Removes a device and its sign-ins, unless another one revoked it: then it stays known.
    pub fn forget(&mut self, account: &Id, device: &Id) {
        self.sessions.retain(|_, s| s.device != Some(*device));
        self.steps.remove(device);
        if let Some((_, socket)) = self.sockets.remove(device) {
            let _ = socket.send(Tell::Close(4002));
        }
        let known = self.account(account);
        let revokes = |s: &Statement| s.kind == StatementKind::Revocation && s.subject == *device;
        if !known
            .statements
            .iter()
            .any(|s| revokes(s) && s.by != *device)
        {
            known.devices.remove(device);
        }
    }

    pub fn revoke(&mut self, account: &Id, device: &Id) {
        let known = self.account(account);
        let Some(found) = known.devices.get_mut(device) else {
            return;
        };
        found.state = DeviceState::Revoked;
        if self.clear_defaults(account, device) {
            self.tell_trusted(account, &json!({"type": "account"}));
        }
        if let Some((_, socket)) = self.sockets.remove(device) {
            let _ = socket.send(Tell::Close(4001));
        }
        let unfinished: Vec<(Id, &str)> = self
            .transfers
            .iter()
            .filter(|t| !t.is_final())
            .filter_map(|t| {
                if t.sender == *device {
                    Some((t.new.id, "sender_revoked"))
                } else if t.new.destination_id == *device {
                    Some((t.new.id, "destination_revoked"))
                } else {
                    None
                }
            })
            .collect();
        for (id, reason) in unfinished {
            self.end_transfer(&id, "failed", Some(reason));
        }
    }

    pub fn create(&mut self, account: Id, sender: Id, new: NewTransfer) -> Result<Value, Refusal> {
        if let Some(known) = self.transfers.iter().find(|t| t.new.id == new.id) {
            if known.sender != sender || known.new != new {
                return refuse(409, "conflict");
            }
            return Ok(known.describe(&sender));
        }
        let online = self.sockets.contains_key(&new.destination_id);
        let policy = self.policy.clone();
        let devices = &self.account(&account).devices;
        let Some(destination) = devices.get(&new.destination_id) else {
            return refuse(404, "not_found");
        };
        match destination.state {
            DeviceState::Trusted => {}
            DeviceState::Pending => return refuse(409, "wrong_state"),
            DeviceState::Revoked => return refuse(409, "destination_revoked"),
        }
        if destination.keys.key_no != new.key_no {
            return refuse(409, "stale_key");
        }
        if policy.is_relay() && !online {
            return refuse(409, "destination_offline");
        }
        let route = Route {
            account,
            transfer: new.id,
            sender,
            destination: new.destination_id,
            key_no: new.key_no,
        };
        let (key, manifest) = (&new.sealed_key.0, &new.sealed_manifest.0);
        let sender_key = devices[&sender].keys.sign_pub;
        if verify_transfer(&route, &sender_key, key, manifest, &new.signature).is_err() {
            return refuse(400, "invalid_signature");
        }
        let reserved = self.reserve(&account, &new)?;
        let id = new.id;
        self.transfers.push(Transfer {
            new,
            account,
            sender,
            state: "open",
            reason: None,
            result: None,
            receipt: None,
            trailer: None,
            route: None,
            reserved,
            stored: BTreeMap::new(),
            received: BTreeSet::new(),
            created_at: Timestamp::now(),
            ready_at: None,
            expires_at: Some(Timestamp::now() + policy.open_idle),
        });
        self.changed(&id);
        Ok(self.transfers.last().expect("just added").describe(&sender))
    }

    /// The room to set aside for a new transfer, if there's enough.
    fn reserve(&self, account: &Id, new: &NewTransfer) -> Result<u64, Refusal> {
        let policy = &self.policy;
        let stays = !policy.is_relay() && !new.direct;
        if new.bytes > policy.max_transfer_bytes || (stays && new.bytes > policy.pending_bytes) {
            return refuse(413, "too_large");
        }
        let waiting = self.transfers.iter();
        let waiting: Vec<&Transfer> = waiting
            .filter(|t| t.account == *account && !t.is_final())
            .collect();
        let used: u64 = waiting.iter().map(|t| t.reserved).sum();
        if waiting.len() >= policy.pending_transfers {
            return match policy.is_relay() {
                true => Err(Refusal::new(429, "buffer_full").after(2)),
                false => refuse(429, "quota_full"),
            };
        }
        if stays && used + new.bytes > policy.pending_bytes {
            return refuse(429, "quota_full");
        }
        Ok(if stays { new.bytes } else { 0 })
    }

    /// Sets the room aside for a direct transfer whose first chunk comes here after all.
    pub fn reserve_late(&mut self, id: &Id) -> Result<(), Refusal> {
        let late = |t: &&Transfer| t.new.id == *id && t.new.direct && t.reserved == 0;
        let Some(found) = self.transfers.iter().find(late) else {
            return Ok(());
        };
        let bytes = found.new.bytes;
        let others = self.transfers.iter();
        let others = others.filter(|t| t.account == found.account && !t.is_final());
        let used: u64 = others.map(|t| t.reserved).sum();
        if bytes > self.policy.pending_bytes {
            return refuse(413, "too_large");
        }
        if used + bytes > self.policy.pending_bytes {
            return refuse(429, "quota_full");
        }
        let mut all = self.transfers.iter_mut();
        let found = all.find(|t| t.new.id == *id).expect("it was just there");
        found.reserved = bytes;
        Ok(())
    }

    /// Ends what waited too long, as the server's cleanup does.
    pub fn expire_overdue(&mut self) {
        let now = Timestamp::now();
        let overdue = |t: &&Transfer| !t.is_final() && t.expires_at.is_some_and(|at| at <= now);
        let overdue = self.transfers.iter().filter(overdue).map(|t| t.new.id);
        for id in overdue.collect::<Vec<_>>() {
            self.end_transfer(&id, "expired", None);
        }
    }

    /// An unfinished upload that moves gets its time again.
    pub fn renew(&mut self, id: &Id) {
        let until = Timestamp::now() + self.policy.open_idle;
        let found = self.transfers.iter_mut().find(|t| t.new.id == *id);
        if let Some(transfer) = found.filter(|t| t.state == "open") {
            transfer.expires_at = Some(until);
        }
    }

    /// Finds a transfer for one of its ends.
    pub fn transfer(&mut self, viewer: &Id, id: &Id) -> Result<&mut Transfer, Refusal> {
        let found = self
            .transfers
            .iter_mut()
            .find(|t| t.new.id == *id && (t.sender == *viewer || t.new.destination_id == *viewer));
        found.ok_or(Refusal::new(404, "not_found"))
    }

    pub fn complete(&mut self, sender: &Id, id: &Id, trailer: Bytes) -> Result<Value, Refusal> {
        let hold = self.policy.hold_seconds.map(SignedDuration::from_secs);
        let transfer = self.transfer(sender, id)?;
        if transfer.state == "open" {
            let missing = transfer.missing();
            if !missing.is_empty() {
                return Err(Refusal::missing_chunks(&ranges(missing.iter())));
            }
            transfer.trailer = Some(trailer);
            transfer.state = "ready";
            transfer.ready_at = Some(Timestamp::now());
            transfer.reserved = transfer.stored.values().map(|c| c.size()).sum();
            transfer.expires_at = hold.map(|hold| Timestamp::now() + hold);
        } else if !matches!(transfer.state, "ready" | "delivered") {
            return refuse(409, "wrong_state");
        }
        let answer = transfer.describe(sender);
        self.changed(id);
        Ok(answer)
    }

    pub fn finish(
        &mut self,
        destination: &Id,
        id: &Id,
        outcome: Outcome,
        reason: Option<&str>,
        receipt: Signature,
    ) -> Result<Value, Refusal> {
        let key = {
            let account = self.transfer(destination, id)?.account;
            self.account(&account).devices[destination].keys.sign_pub
        };
        let transfer = self.transfer(destination, id)?;
        let route = Route {
            account: transfer.account,
            transfer: *id,
            sender: transfer.sender,
            destination: *destination,
            key_no: transfer.new.key_no,
        };
        let manifest = sha256(&transfer.new.sealed_manifest.0);
        if verify_receipt(&route, &key, &manifest, outcome, &receipt).is_err() {
            return refuse(400, "invalid_signature");
        }
        let is_repeated = transfer.result == Some(outcome);
        if outcome == Outcome::Delivered && transfer.state == "open" {
            return refuse(409, "wrong_state");
        }
        let is_late = outcome == Outcome::Delivered && transfer.state != "delivered";
        if transfer.is_final() && !is_repeated && !is_late {
            return refuse(409, "wrong_state");
        }
        if !is_repeated {
            transfer.result = Some(outcome);
            transfer.receipt = Some(receipt);
            let state = match outcome {
                Outcome::Delivered => "delivered",
                Outcome::Declined => "canceled",
                Outcome::Failed => "failed",
            };
            transfer.end(state, reason);
            self.changed(id);
        }
        Ok(self.transfer(destination, id)?.describe(destination))
    }

    pub fn end_transfer(&mut self, id: &Id, state: &'static str, reason: Option<&str>) {
        if let Some(transfer) = self.transfers.iter_mut().find(|t| t.new.id == *id) {
            transfer.end(state, reason);
            self.changed(id);
        }
    }

    /// Tells both ends that a transfer changed.
    pub fn changed(&self, id: &Id) {
        let Some(transfer) = self.transfers.iter().find(|t| t.new.id == *id) else {
            return;
        };
        let event = json!({
            "type": "transfer",
            "id": id,
            "state": transfer.state,
            "reason": transfer.reason,
            "stored": transfer.stored.len(),
            "received": transfer.received.len(),
        });
        self.tell(&transfer.sender, event.clone());
        self.tell(&transfer.new.destination_id, event);
    }
}
