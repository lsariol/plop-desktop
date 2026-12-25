//! A stand-in for Plop's server, written from the protocol. It keeps everything in memory, checks
//! what the protocol says a server checks, and can be told to misbehave. For tests only.

mod api;
mod error;
mod state;
mod tags;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::body::Bytes as Body;
use axum::http::HeaderValue;
use jiff::fmt::rfc2822::DateTimePrinter;
use jiff::{SignedDuration, Timestamp};
use plop_protocol::{Bytes, Id, Identity, KeyStatement, Signature, Statement, StatementKind};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use state::{Device, Signal, State, Stored, Tell};
pub use state::{DeviceState, NewTransfer, Policy};
pub use tags::Tag;

/// The invite code that makes a new account.
pub const INVITE: &str = "invite";

/// What becomes of a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Refuse(u16, &'static str),
    /// Refuses, with `Retry-After` in seconds.
    RefuseFor(u16, &'static str, u64),
    /// Does it, then loses the connection before the answer.
    LoseAnswer,
    /// Loses the connection in the middle of the answer, without doing anything.
    Cut,
    Delay(Duration),
    /// Does it at once, and answers after this time.
    AnswerLate(Duration),
}

type Judge = Box<dyn FnMut(&str) -> Verdict + Send>;
type AlterChunk = Box<dyn FnMut(u64, Vec<u8>) -> Vec<u8> + Send>;
type AlterAnswer = Box<dyn FnMut(&mut Value) + Send>;
type JudgeSignal = Box<dyn FnMut(&mut Value) -> bool + Send>;

/// The running server. It stops when dropped.
pub struct FakeServer {
    pub url: String,
    fake: Arc<Fake>,
    task: JoinHandle<()>,
}

pub(crate) struct Fake {
    state: Mutex<State>,
    log: Mutex<Vec<String>>,
    judge: Mutex<Option<Judge>>,
    alter_chunk: Mutex<Option<AlterChunk>>,
    alter_devices: Mutex<Option<AlterAnswer>>,
    alter_steps: Mutex<Option<AlterAnswer>>,
    signals: Mutex<Vec<Value>>,
    judge_signal: Mutex<Option<JudgeSignal>>,
    silent: AtomicBool,
    uploads: AtomicUsize,
    number: AtomicU64,
    heartbeat: Duration,
    clock: Mutex<Option<i64>>,
    /// How long a chunk's upload may take.
    chunk_time: Mutex<Duration>,
    /// How many bytes a second uploads bring, all together, and when the next ones may come.
    line: Mutex<Option<(u64, Instant)>>,
}

impl FakeServer {
    pub async fn start() -> Self {
        Self::start_on(0).await
    }

    pub async fn start_on(port: u16) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .await
            .expect("the port is free");
        let address = listener.local_addr().expect("it's bound");
        let fake = Arc::new(Fake {
            state: Mutex::default(),
            log: Mutex::default(),
            judge: Mutex::default(),
            alter_chunk: Mutex::default(),
            alter_devices: Mutex::default(),
            alter_steps: Mutex::default(),
            signals: Mutex::default(),
            judge_signal: Mutex::default(),
            silent: AtomicBool::new(false),
            uploads: AtomicUsize::new(0),
            number: AtomicU64::new(0),
            heartbeat: Duration::from_secs(30),
            clock: Mutex::new(Some(0)),
            chunk_time: Mutex::new(Duration::from_secs(300)),
            line: Mutex::default(),
        });
        let router = api::router(fake.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.expect("it serves");
        });
        Self {
            url: format!("http://{address}"),
            fake,
            task,
        }
    }

    /// Runs until the process ends.
    pub async fn wait(mut self) {
        let _ = (&mut self.task).await;
    }

    pub fn set_policy(&self, policy: Policy) {
        self.fake.state().policy = policy;
    }

    /// Keeps chunks in a folder from now on, since large transfers don't fit in memory.
    pub fn keep_chunks_in(&self, folder: PathBuf) {
        self.fake.state().folder = Some(folder);
    }

    /// Makes all uploads share a slow line, and cuts off a chunk that takes longer than it may.
    pub fn slow_down(&self, bytes_a_second: u64, chunk_time: Duration) {
        *self.fake.line.lock().unwrap() = Some((bytes_a_second, Instant::now()));
        *self.fake.chunk_time.lock().unwrap() = chunk_time;
    }

    /// Answers as a server did before there were default destinations, waking and kept Inboxes.
    pub fn be_older(&self) {
        let mut state = self.fake.state();
        (state.is_older, state.has_no_tags) = (true, true);
    }

    /// Whether it keeps the accounts' tags, as servers do since protocol revision 3.
    pub fn keep_tags(&self, on: bool) {
        self.fake.state().has_no_tags = !on;
    }

    /// Whether it passes signals on for direct connections.
    pub fn connect_devices(&self, on: bool) {
        self.fake.state().has_no_direct = !on;
    }

    pub fn list_stun(&self, servers: &[&str]) {
        self.fake.state().stun = servers.iter().map(|&s| s.to_owned()).collect();
    }

    /// Changes signals on their way, or drops those it answers false for.
    pub fn judge_signals(&self, judge: impl FnMut(&mut Value) -> bool + Send + 'static) {
        *self.fake.judge_signal.lock().unwrap() = Some(Box::new(judge));
    }

    /// Every signal that was passed on so far.
    pub fn signals(&self) -> Vec<Value> {
        self.fake.signals.lock().unwrap().clone()
    }

    /// Every tag of an account, also those that are gone, in the order of their last change.
    pub fn tags(&self, account: &Id) -> Vec<Tag> {
        self.fake.state().account(account).tags.list.clone()
    }

    /// Changes tags as another device would. Returns the results.
    pub fn change_tags(&self, account: &Id, changes: &[Value]) -> Vec<Value> {
        let answer = self.fake.state().change_tags(account, changes);
        let mut answer = answer.expect("between 1 and 100 changes");
        let results = answer["results"].take();
        results.as_array().expect("a list").clone()
    }

    pub fn allow_tags(&self, account: &Id, most: usize) {
        self.fake.state().account(account).tags.most = most;
    }

    /// Forgets the tags that are gone, as the server does after 180 days.
    pub fn forget_gone_tags(&self, account: &Id) {
        self.fake.state().account(account).tags.forget_gone();
    }

    /// Forgets what changed when, so every device is given the whole list next.
    pub fn forget_changes(&self, account: &Id) {
        self.fake.state().account(account).tags.forget_changes();
    }

    /// Loses every tag, as when an old backup is restored.
    pub fn lose_tags(&self, account: &Id) {
        self.fake.state().account(account).tags = Default::default();
    }

    /// Makes a backup of the tags. Call what it returns to go back to it.
    pub fn back_up_tags(&self, account: &Id) -> impl FnOnce() + use<> {
        let (fake, account) = (self.fake.clone(), *account);
        let backup = fake.state().account(&account).tags.clone();
        move || fake.state().account(&account).tags = backup
    }

    /// Lets a device be woken while it's offline.
    pub fn wake(&self, account: &Id, device: &Id) {
        let mut state = self.fake.state();
        let known = state.account(account).devices.get_mut(device);
        known.expect("it's a device").push = true;
        state.tell_trusted(account, &json!({"type": "devices"}));
    }

    /// Decides about each request, written like `GET transfers/<id>/chunks/3`.
    pub fn judge(&self, judge: impl FnMut(&str) -> Verdict + Send + 'static) {
        *self.fake.judge.lock().unwrap() = Some(Box::new(judge));
    }

    pub fn stop_judging(&self) {
        *self.fake.judge.lock().unwrap() = None;
    }

    /// Changes chunks on their way to the destination.
    pub fn alter_chunks(&self, alter: impl FnMut(u64, Vec<u8>) -> Vec<u8> + Send + 'static) {
        *self.fake.alter_chunk.lock().unwrap() = Some(Box::new(alter));
    }

    /// Changes the answer of `GET devices`.
    pub fn alter_devices(&self, alter: impl FnMut(&mut Value) + Send + 'static) {
        *self.fake.alter_devices.lock().unwrap() = Some(Box::new(alter));
    }

    /// Changes each step of an introduction as it's handed out.
    pub fn alter_steps(&self, alter: impl FnMut(&mut Value) + Send + 'static) {
        *self.fake.alter_steps.lock().unwrap() = Some(Box::new(alter));
    }

    /// Makes the server's clock differ from this PC's by so many seconds. Without, its answers have
    /// no date that can be read.
    pub fn set_clock(&self, ahead: Option<i64>) {
        *self.fake.clock.lock().unwrap() = ahead;
    }

    /// Every request so far.
    pub fn log(&self) -> Vec<String> {
        self.fake.log.lock().unwrap().clone()
    }

    pub fn count(&self, start: &str) -> usize {
        self.log().iter().filter(|r| r.starts_with(start)).count()
    }

    /// Stops sending anything on event connections, as when a network goes away silently.
    pub fn go_silent(&self, silent: bool) {
        self.fake.silent.store(silent, Ordering::Relaxed);
    }

    /// Drops every event connection.
    pub fn cut_events(&self) {
        for (_, socket) in self.fake.state().sockets.values() {
            let _ = socket.send(Tell::Cut);
        }
    }

    pub fn close_events(&self, code: u16) {
        for (_, socket) in self.fake.state().sockets.values() {
            let _ = socket.send(Tell::Close(code));
        }
    }

    /// Sends an event to a device.
    pub fn tell(&self, device: &Id, event: Value) {
        self.fake.state().tell(device, event);
    }

    pub fn is_online(&self, device: &Id) -> bool {
        self.fake.state().sockets.contains_key(device)
    }

    /// Ends every sign-in of the account's devices.
    pub fn sign_out_all(&self) {
        self.fake.state().sessions.clear();
    }

    /// The operator's reset: no devices, statements, sign-ins or password, and a one-time code.
    pub fn reset_account(&self, username: &str) -> String {
        let code = Id::random().to_string();
        let id = self.fake.account_named(username).expect("it exists");
        let mut state = self.fake.state();
        let account = state.account(&id);
        account.devices.clear();
        account.statements.clear();
        account.password = None;
        account.reset_code = Some(code.clone());
        state.sessions.retain(|_, s| s.account != id);
        for (_, socket) in state.sockets.values() {
            let _ = socket.send(Tell::Close(4001));
        }
        code
    }

    pub fn set_password(&self, username: &str, password: &str) {
        let id = self.fake.account_named(username).expect("it exists");
        self.fake.state().account(&id).password = Some(password.to_owned());
    }

    /// Adds a trusted device without its taking part, as if it had been introduced before.
    pub fn add_device(&self, account: &Id, name: &str, keys: KeyStatement, codecs: &[&str]) -> Id {
        let id = plop_protocol::device_id(&keys.sign_pub);
        let device = Device {
            state: DeviceState::Trusted,
            kind: "web".into(),
            platform: "ios".into(),
            name: name.into(),
            keys,
            capabilities: json!({"protocol": 1, "codecs": codecs, "receive": true}),
            last_seen_at: None,
            default_destination: None,
            push: false,
            keep_received: false,
        };
        self.fake
            .state()
            .account(account)
            .devices
            .insert(id, device);
        id
    }

    /// Gives out other keys for a device, without telling anyone.
    pub fn replace_keys(&self, account: &Id, device: &Id, keys: KeyStatement) {
        let mut state = self.fake.state();
        let known = state.account(account).devices.get_mut(device);
        known.expect("it's a device").keys = keys;
    }

    /// What a device said it can do.
    pub fn capabilities(&self, account: &Id, device: &Id) -> Value {
        let mut state = self.fake.state();
        state.account(account).devices[device].capabilities.clone()
    }

    pub fn change_capabilities(&self, account: &Id, device: &Id, change: impl FnOnce(&mut Value)) {
        let mut state = self.fake.state();
        let known = state.account(account).devices.get_mut(device);
        change(&mut known.expect("it's a device").capabilities);
        state.tell_trusted(account, &json!({"type": "devices"}));
    }

    pub fn sign_pub(&self, account: &Id, device: &Id) -> plop_protocol::PublicKey {
        self.fake.state().account(account).devices[device]
            .keys
            .sign_pub
    }

    pub fn device_state(&self, account: &Id, device: &Id) -> Option<DeviceState> {
        let mut state = self.fake.state();
        state.account(account).devices.get(device).map(|d| d.state)
    }

    pub fn add_statements(&self, account: &Id, statements: Vec<Statement>) {
        let added = self
            .fake
            .state()
            .add_statements(*account, statements, false);
        added.expect("the statements are valid");
    }

    /// Adds statements by two devices approving each other.
    pub fn introduce(&self, account: &Id, a: &Identity, b: &Identity) {
        let approve = |by: &Identity, subject: &Identity| {
            let subject = subject.device_id();
            Statement::sign(by, StatementKind::Approval, account, subject, 1)
        };
        self.add_statements(account, vec![approve(a, b), approve(b, a)]);
    }

    /// Creates a transfer as its sender would.
    pub fn create(&self, account: &Id, sender: &Id, new: NewTransfer) {
        let created = self.fake.state().create(*account, *sender, new);
        created.expect("the server takes it");
    }

    pub fn put_chunk(&self, id: &Id, chunk: u64, sealed: Vec<u8>) {
        let mut state = self.fake.state();
        let found = state.transfers.iter_mut().find(|t| t.new.id == *id);
        let found = found.expect("it was created");
        found
            .stored
            .insert(chunk, Arc::new(Stored::Here(sealed.into())));
        state.renew(id);
        state.changed(id);
    }

    pub fn complete(&self, sender: &Id, id: &Id, sealed_trailer: Vec<u8>) {
        let trailer = Bytes(sealed_trailer);
        let completed = self.fake.state().complete(sender, id, trailer);
        completed.expect("the server takes it");
    }

    /// Gives the destination something else than the sender signed.
    pub fn swap_manifest(&self, id: &Id, sealed: Bytes) {
        let mut state = self.fake.state();
        let found = state.transfers.iter_mut().find(|t| t.new.id == *id);
        found.expect("it was created").new.sealed_manifest = sealed;
    }

    /// A transfer as one of its ends sees it.
    pub fn transfer(&self, id: &Id) -> Option<Value> {
        let state = self.fake.state();
        let found = state.transfers.iter().find(|t| t.new.id == *id);
        found.map(|t| t.describe(&t.new.destination_id))
    }

    /// The sealed chunks a transfer has now.
    pub fn stored(&self, id: &Id) -> Vec<(u64, Vec<u8>)> {
        let state = self.fake.state();
        let found = state.transfers.iter().find(|t| t.new.id == *id);
        let stored = found.into_iter().flat_map(|t| &t.stored);
        stored
            .map(|(n, chunk)| (*n, chunk.read().to_vec()))
            .collect()
    }

    pub fn receipt(
        &self,
        destination: &Id,
        id: &Id,
        outcome: plop_protocol::Outcome,
        receipt: Signature,
    ) {
        let mut state = self.fake.state();
        let finished = state.finish(destination, id, outcome, None, receipt);
        finished.expect("the server takes it");
    }

    /// Says a transfer was delivered, with a receipt nobody checked.
    pub fn claim_delivery(&self, id: &Id, receipt: Signature) {
        let mut state = self.fake.state();
        let found = state.transfers.iter_mut().find(|t| t.new.id == *id);
        found.expect("it was created").receipt = Some(receipt);
        state.end_transfer(id, "delivered", None);
    }

    pub fn end_transfer(&self, id: &Id, state: &'static str, reason: Option<&str>) {
        self.fake.state().end_transfer(id, state, reason);
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.task.abort();
        for (_, socket) in self.fake.state().sockets.values() {
            let _ = socket.send(Tell::Cut);
        }
    }
}

impl Fake {
    /// What the server says the time is.
    fn date(&self) -> HeaderValue {
        let ahead = *self.clock.lock().unwrap();
        let date = ahead.map(|ahead| {
            let at = Timestamp::now() + SignedDuration::from_secs(ahead);
            DateTimePrinter::new().timestamp_to_rfc9110_string(&at)
        });
        let date = date.map(|date| date.expect("a year with four digits"));
        let date = date.unwrap_or("no date".into());
        HeaderValue::from_str(&date).expect("a date is plain text")
    }

    fn state(&self) -> MutexGuard<'_, State> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.expire_overdue();
        state
    }

    fn account_named(&self, username: &str) -> Option<Id> {
        let state = self.state();
        let mut accounts = state.accounts.iter();
        accounts
            .find(|(_, a)| a.username == username)
            .map(|(id, _)| *id)
    }

    fn judge(&self, request: &str) -> Verdict {
        self.log.lock().unwrap().push(request.to_owned());
        let mut judge = self.judge.lock().unwrap();
        judge.as_mut().map_or(Verdict::Pass, |judge| judge(request))
    }

    /// Waits as long as so many bytes take on a slow line.
    async fn come_in(&self, bytes: usize) {
        let until = self.line.lock().unwrap().as_mut().map(|(speed, free_at)| {
            let took = Duration::from_secs_f64(bytes as f64 / *speed as f64);
            *free_at = (*free_at).max(Instant::now()) + took;
            *free_at
        });
        if let Some(until) = until {
            tokio::time::sleep_until(until).await;
        }
    }

    fn alter_chunk(&self, chunk: u64, sealed: Body) -> Body {
        match self.alter_chunk.lock().unwrap().as_mut() {
            Some(alter) => alter(chunk, sealed.to_vec()).into(),
            None => sealed,
        }
    }

    fn alter_devices(&self, answer: &mut Value) {
        if let Some(alter) = self.alter_devices.lock().unwrap().as_mut() {
            alter(answer);
        }
    }

    fn alter_steps(&self, steps: &mut [Value]) {
        if let Some(alter) = self.alter_steps.lock().unwrap().as_mut() {
            steps.iter_mut().for_each(alter);
        }
    }

    /// Passes a signal on to the other end of the transfer it's about.
    fn pass_on(&self, from: &Id, message: &str) {
        let Ok(mut signal) = serde_json::from_str::<Value>(message) else {
            return;
        };
        if signal["type"] != "signal" {
            return;
        }
        let Ok(read) = serde_json::from_value::<Signal>(signal.clone()) else {
            return;
        };
        let mut state = self.state();
        if state.has_no_direct || !state.passes_on(&read, from) {
            return;
        }
        signal["from"] = json!(from);
        let mut judge = self.judge_signal.lock().unwrap();
        if judge.as_mut().is_none_or(|judge| judge(&mut signal)) {
            self.signals.lock().unwrap().push(signal.clone());
            state.tell(&read.to, signal);
        }
    }

    fn is_silent(&self) -> bool {
        self.silent.load(Ordering::Relaxed)
    }

    fn next_number(&self) -> u64 {
        self.number.fetch_add(1, Ordering::Relaxed)
    }
}
