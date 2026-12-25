//! Signing in and out, and the session in between.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use plop_protocol::{
    Bytes, Fixed, Id, Identity, PairingLink, Statement, StatementKind, Trust, prove_registration,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::api::{
    AccountRecord, Api, Capabilities, Code, DeviceState, NewDevice, NewSession, SignIn, Step,
    check_server,
};
use crate::direct::Direct;
use crate::engine::{Core, lock};
use crate::error::{Error, Result};
use crate::events::{self, Work};
use crate::secrets::Keys;
use crate::store::{KnownDevice, now};
use crate::transfers::Transfers;
use crate::view::{
    Account, Connection, Event, LostDevice, Notice, Private, Sending, SignedIn, SignedOut,
};
use crate::{devices, library, pairing, partial};

const ACCOUNT: &str = "account";
const SIGNED_OUT: &str = "signed_out";
/// When the password last changed, as far as the person knows.
const PASSWORD_SEEN: &str = "password_seen";
/// What the server last said about sending.
pub(crate) const SENDING: &str = "sending";
/// Set while a reset code is being used. If the answer is lost, the next sign-in still knows that
/// the account started over.
const RESETTING: &str = "resetting";
/// How often a request whose answer was lost is repeated before giving up.
const TRIES: u32 = 3;

/// The account this device belongs to, kept in the database. The sign-in and keys aren't in it.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredAccount {
    server: String,
    username: String,
    account: Id,
    device_name: String,
    /// Whether the server ever called this device trusted.
    trusted: bool,
}

/// Everything that goes with being signed in.
pub(crate) struct Session {
    pub api: Api,
    pub account: Id,
    pub me: Id,
    server: String,
    username: String,
    device_name: Mutex<String>,
    keys: Mutex<Keys>,
    known: Mutex<Known>,
    trusted: Mutex<bool>,
    pub work: Work,
    /// Connects now instead of waiting.
    pub reconnect: Notify,
    pub pairing: tokio::sync::Mutex<pairing::Pairing>,
    pub transfers: Transfers,
    pub direct: Arc<Direct>,
    /// Held while asking for the device list, so an older answer never follows a newer one.
    pub refreshing: tokio::sync::Mutex<()>,
    /// The same for what the server says about the account.
    refreshing_account: tokio::sync::Mutex<()>,
    has_tags: AtomicBool,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

/// The account's devices, and what this one makes of them.
#[derive(Default)]
pub(crate) struct Known {
    pub devices: Vec<KnownDevice>,
    pub statements: Vec<Statement>,
    pub trust: Trust,
    pub online: HashSet<Id>,
    /// Waiting devices the person was told about.
    pub announced: HashSet<Id>,
}

impl Session {
    /// The server's address.
    pub fn server(&self) -> &str {
        &self.server
    }

    /// This device's keys, the current encryption key among them.
    pub fn identity(&self) -> Arc<Identity> {
        lock(&self.keys).current().clone()
    }

    pub fn keys(&self) -> Keys {
        lock(&self.keys).clone()
    }

    pub fn set_keys(&self, keys: Keys) {
        *lock(&self.keys) = keys;
    }

    pub fn known(&self) -> std::sync::MutexGuard<'_, Known> {
        lock(&self.known)
    }

    /// Whether this device trusts another. It's worked out from signed statements only.
    pub fn trusts(&self, device: &Id) -> bool {
        self.known().trust.trusted.contains(device)
    }

    pub fn device(&self, id: &Id) -> Option<KnownDevice> {
        self.known().devices.iter().find(|d| d.id == *id).cloned()
    }

    /// Whether the server lets this device do more than wait.
    pub fn is_trusted(&self) -> bool {
        *lock(&self.trusted)
    }

    /// Whether the server said it keeps the account's tags.
    pub fn has_tags(&self) -> bool {
        self.has_tags.load(Ordering::Relaxed)
    }

    pub fn set_online(&self, core: &Core, device: Id, online: bool) {
        let mut known = self.known();
        if online {
            known.online.insert(device);
            self.direct.try_again(&device);
        } else {
            known.online.remove(&device);
        }
        devices::show(core, self, &known);
        // Looked at before a list on its way can be taken in, since it may be older than this.
        let is_refreshing = self.refreshing.try_lock().is_err();
        drop(known);
        if is_refreshing {
            self.work.devices();
        }
    }

    /// Signs a statement about another device.
    pub fn state(&self, kind: StatementKind, subject: Id) -> Statement {
        let at = now().max(0).cast_unsigned();
        Statement::sign(&self.identity(), kind, &self.account, subject, at)
    }

    /// Records that the server trusts this device now.
    pub fn becomes_trusted(&self, core: &Core) -> Result<()> {
        if self.is_trusted() {
            return Ok(());
        }
        let stored = StoredAccount {
            trusted: true,
            ..self.stored()
        };
        core.store.set(ACCOUNT, &stored)?;
        core.vault.forget_link()?;
        // Last, so that a failure is tried again.
        *lock(&self.trusted) = true;
        core.emit(Event::Account(self.view()));
        Ok(())
    }

    /// Records what the account calls this device now.
    pub fn is_called(&self, core: &Core, name: String) -> Result<()> {
        if *lock(&self.device_name) == name {
            return Ok(());
        }
        let stored = StoredAccount {
            device_name: name.clone(),
            ..self.stored()
        };
        core.store.set(ACCOUNT, &stored)?;
        *lock(&self.device_name) = name;
        core.emit(Event::Account(self.view()));
        Ok(())
    }

    fn stored(&self) -> StoredAccount {
        StoredAccount {
            server: self.server.clone(),
            username: self.username.clone(),
            account: self.account,
            device_name: lock(&self.device_name).clone(),
            trusted: self.is_trusted(),
        }
    }

    fn view(&self) -> Account {
        let signed_in = SignedIn {
            server: self.server.clone(),
            username: self.username.clone(),
            account: self.account,
            device: self.me,
            device_name: lock(&self.device_name).clone(),
        };
        if self.is_trusted() {
            Account::Ready(signed_in)
        } else {
            Account::Waiting(signed_in)
        }
    }

    /// Whether an error means the session is over. If so, it's being ended.
    pub fn ended_by(self: &Arc<Self>, core: &Arc<Core>, error: &Error) -> bool {
        match error.code() {
            Some(Code::SignedOut) => end_later(core, self, SignedOut::Expired),
            Some(Code::DeviceRevoked) => end_later(core, self, SignedOut::Removed),
            // The device list says whether it's this device that isn't trusted any more.
            Some(Code::NotTrusted) => {
                self.work.devices();
                return false;
            }
            Some(Code::ClientTooOld) => {
                core.emit(Event::Connection(Connection::TooOld));
                return false;
            }
            _ => return false,
        }
        true
    }

    /// Stops every task, and returns them: one that's in the middle of something still ends that.
    pub fn stop(&self) -> Vec<JoinHandle<()>> {
        let mut tasks = std::mem::take(&mut *lock(&self.tasks));
        tasks.iter().for_each(JoinHandle::abort);
        tasks.extend(self.transfers.stop_all());
        tasks
    }
}

/// Picks up where the last run left off.
pub(crate) fn resume(core: &Arc<Core>) -> Result<()> {
    let signed_out = |why| core.emit(Event::Account(Account::SignedOut { why }));
    let (Some(stored), Some(token)) = (
        core.store.setting::<StoredAccount>(ACCOUNT)?,
        core.vault.token()?,
    ) else {
        signed_out(core.store.setting(SIGNED_OUT)?);
        return Ok(());
    };
    let Some(keys) = core.vault.keys()? else {
        // A sign-in without keys is worth nothing: this has to become a new device.
        core.vault.forget_sign_in()?;
        forget_keys(core)?;
        core.store.set(SIGNED_OUT, &SignedOut::KeysLost)?;
        signed_out(Some(SignedOut::KeysLost));
        return Ok(());
    };
    start_session(core, stored, keys, token)?;
    Ok(())
}

fn start_session(
    core: &Arc<Core>,
    stored: StoredAccount,
    keys: Keys,
    token: Zeroizing<String>,
) -> Result<Arc<Session>> {
    let session = Arc::new(Session {
        api: Api::new(&stored.server, &core.options.client, Some(token))?,
        account: stored.account,
        me: keys.current().device_id(),
        server: stored.server,
        username: stored.username,
        device_name: Mutex::new(stored.device_name),
        keys: Mutex::new(keys),
        known: Mutex::default(),
        trusted: Mutex::new(stored.trusted),
        work: Work::default(),
        reconnect: Notify::new(),
        pairing: tokio::sync::Mutex::default(),
        transfers: Transfers::default(),
        direct: Direct::new(core.options.timing.open_direct),
        refreshing: tokio::sync::Mutex::default(),
        refreshing_account: tokio::sync::Mutex::default(),
        has_tags: AtomicBool::new(false),
        tasks: Mutex::default(),
    });
    devices::recompute(core, &session)?;
    partial::sweep(core);
    core.set_session(session.clone());
    core.emit(Event::Account(session.view()));
    *lock(&session.tasks) = vec![
        tokio::spawn(events::work(core.clone(), session.clone())),
        tokio::spawn(events::keep_tags(core.clone(), session.clone())),
        tokio::spawn(events::stay_connected(core.clone(), session.clone())),
    ];
    Ok(session)
}

pub(crate) async fn register(
    core: &Arc<Core>,
    server: &str,
    invite: &Private,
    username: &str,
    password: &Private,
    device_name: &str,
) -> Result<()> {
    let how = SignIn::Register {
        invite: &invite.0,
        username,
        password: &password.0,
    };
    become_device(core, server, &how, device_name).await?;
    Ok(())
}

pub(crate) async fn sign_in(
    core: &Arc<Core>,
    server: &str,
    username: &str,
    password: &Private,
    device_name: &str,
) -> Result<()> {
    let how = SignIn::Password {
        username,
        password: &password.0,
    };
    become_device(core, server, &how, device_name).await?;
    Ok(())
}

pub(crate) async fn reset_password(
    core: &Arc<Core>,
    server: &str,
    username: &str,
    code: &Private,
    password: &Private,
    device_name: &str,
) -> Result<()> {
    let how = SignIn::Reset {
        username,
        code: code.0.trim(),
        password: &password.0,
    };
    become_device(core, server, &how, device_name).await?;
    Ok(())
}

pub(crate) async fn change_password(core: &Core, password: &Private) -> Result<()> {
    let session = core.session()?;
    if !session.is_trusted() {
        return Err(Error::refused("This device isn't part of the account yet."));
    }
    session.api.change_password(&password.0).await
}

/// Asks the server about the account: its password, what may be sent and where that goes, and
/// about what the server itself can do.
pub(crate) async fn refresh(core: &Core, session: &Session) -> Result<()> {
    let _refreshing = session.refreshing_account.lock().await;
    let found = session.api.account().await?;
    let server = session.api.server().await?;
    let (has_tags, has_direct) = (server.can("tags"), server.can("direct"));
    session.has_tags.store(has_tags, Ordering::Relaxed);
    if has_tags {
        session.work.tags();
    }
    let sending = Sending {
        needs_online: found.policy.is_relay(),
        most_bytes: found.policy.most_bytes(),
        most_directly: has_direct.then_some(found.policy.max_transfer_bytes.unwrap_or(u64::MAX)),
        waits_for: found.policy.hold_seconds,
        has_defaults: found.default_destination.is_some(),
        default_destination: found.default_destination.flatten(),
        can_keep_received: server.can("keep_received"),
    };
    core.store.set(SENDING, &sending)?;
    core.emit(Event::Sending(sending));
    check_password(core, session, &found)?;
    session.direct.is_offered(has_direct.then_some(server.stun));
    if has_direct && session.is_trusted() {
        tell_capabilities(core, session).await?;
    }
    Ok(())
}

/// Tells the server what this device can do, if that isn't what it says.
async fn tell_capabilities(core: &Core, session: &Session) -> Result<()> {
    let able = Capabilities::of_this_app(core.settings().direct);
    match session.device(&session.me) {
        Some(known) if known.capabilities != able => session.api.put_capabilities(&able).await,
        _ => Ok(()),
    }
}

/// Tells the person when another device changed the password, also after being offline.
fn check_password(core: &Core, session: &Session, found: &AccountRecord) -> Result<()> {
    let seen: Option<Option<jiff::Timestamp>> = core.store.setting(PASSWORD_SEEN)?;
    let now = found.password_changed_at;
    if seen == Some(now) {
        return Ok(());
    }
    // The first time there's nothing to compare with.
    let by = found.password_changed_by;
    if let Some(changed) = now
        && seen.is_some()
        && by != Some(session.me)
    {
        core.tell(Notice::PasswordChanged {
            by,
            name: by.and_then(|id| session.device(&id)).map(|d| d.name),
            at: changed.as_second(),
        });
    }
    core.store.set(PASSWORD_SEEN, &now)
}

pub(crate) async fn join_by_code(
    core: &Arc<Core>,
    server: &str,
    code: &Private,
    device_name: &str,
) -> Result<()> {
    let typed: String = code
        .0
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_uppercase();
    let typed = Zeroizing::new(typed);
    become_device(core, server, &SignIn::Code(&typed), device_name).await?;
    Ok(())
}

pub(crate) async fn join_by_link(
    core: &Arc<Core>,
    link: &Private,
    device_name: &str,
) -> Result<()> {
    let parsed = PairingLink::parse(&link.0)?;
    let how = SignIn::Link {
        pairing: parsed.pairing,
        join_token: Fixed(*parsed.secret.join_token(&parsed.pairing)),
    };
    let session = become_device(core, &parsed.origin, &how, device_name).await?;
    if session.is_trusted() {
        return Ok(());
    }
    // Kept until this device is trusted, so a restart in between doesn't strand it.
    core.vault.save_link(&link.0)?;
    if let Err(error) = pairing::answer_link(core, &session, &parsed).await
        && !error.is_temporary()
    {
        // The other device isn't the one whose code was scanned, or the code was used up.
        let _ = session.api.delete_self().await;
        end(core, None).await?;
        return Err(error);
    }
    Ok(())
}

/// Signs in, registers this device, and starts the session.
async fn become_device(
    core: &Arc<Core>,
    server: &str,
    how: &SignIn<'_>,
    device_name: &str,
) -> Result<Arc<Session>> {
    let _signing = core.signing.lock().await;
    if core.session().is_ok() {
        return Err(Error::refused("Sign out before signing in again."));
    }
    let name = device_name.trim();
    if name.is_empty() {
        return Err(Error::refused("Give this device a name."));
    }
    let server = check_server(server)?.to_string();
    let api = Api::new(&server, &core.options.client, None)?;
    // A join may be repeated until a device came of it; the other ways may not.
    let tries = match how {
        SignIn::Link { .. } | SignIn::Code(_) => TRIES,
        _ => 1,
    };
    let resets = matches!(how, SignIn::Reset { .. });
    let reset_before = core.store.setting(RESETTING)?.unwrap_or(false);
    if resets {
        core.store.set(RESETTING, &true)?;
    }
    let signed_in = repeat(core, tries, || api.sign_in(how)).await;
    if resets && !reset_before && matches!(signed_in, Err(Error::Api { .. })) {
        core.store.unset(RESETTING)?;
    }
    let NewSession { username, token } = signed_in?;
    let mut token = Zeroizing::new(token);
    if resets || reset_before {
        // The account starts over: what this device trusted before may be in a thief's hands.
        forget_keys(core)?;
        core.store.unset(RESETTING)?;
    }
    let mut is_new = core.vault.keys()?.is_none();
    loop {
        let api = Api::new(&server, &core.options.client, Some(token.clone()))?;
        let register = || register_device(core, &api, name);
        let (account, registered) = match repeat(core, TRIES, register).await {
            Err(error) if error.is(Code::DeviceRevoked) && !is_new => {
                forget_keys(core)?;
                is_new = true;
                continue;
            }
            result => result?,
        };
        token = Zeroizing::new(registered.token);
        let signed_in = Api::new(&server, &core.options.client, Some(token.clone()))?;
        let was_trusted = core
            .store
            .setting::<StoredAccount>(ACCOUNT)?
            .is_some_and(|known| known.account == account && known.trusted);
        let was_reset = match registered.device.state {
            // It came back first, to an account that knows nobody it trusted.
            DeviceState::Trusted => {
                !core.store.statements()?.is_empty()
                    && signed_in.devices().await?.statements.is_empty()
            }
            DeviceState::Pending => was_trusted,
            DeviceState::Revoked => true,
        };
        if was_reset && !is_new {
            // A sign-in is good for one device, so the new one needs its own. Until the old one is
            // gone its keys are needed to remove it.
            signed_in.delete_self().await?;
            forget_keys(core)?;
            is_new = true;
            if matches!(how, SignIn::Link { .. } | SignIn::Code(_)) {
                return Err(Error::refused(
                    "The account no longer knows this device, so it has to join as a new one. Show a new code and use that.",
                ));
            }
            token = Zeroizing::new(api.sign_in(how).await?.token);
            continue;
        }
        let stored = StoredAccount {
            server,
            username,
            account,
            device_name: registered.device.name,
            trusted: registered.device.state == DeviceState::Trusted,
        };
        core.vault.save_token(&token)?;
        core.store.set(ACCOUNT, &stored)?;
        core.store.unset(SIGNED_OUT)?;
        let keys = core.vault.keys_or_new()?;
        return start_session(core, stored, keys, token);
    }
}

/// Proves to the server that this device holds its keys, and gets the device's own sign-in.
async fn register_device(
    core: &Arc<Core>,
    api: &Api,
    name: &str,
) -> Result<(Id, crate::api::Registered)> {
    let challenge = api.challenge().await?;
    let account = challenge.account_id;
    let other_account = core
        .store
        .setting::<StoredAccount>(ACCOUNT)?
        .is_some_and(|known| known.account != account);
    if other_account {
        forget_keys(core)?;
    }
    let keys = core.vault.keys_or_new()?;
    let identity = keys.current();
    let device = NewDevice {
        kind: "desktop",
        platform: "windows",
        name,
        keys: identity.statement(&account),
        proof: prove_registration(identity, &account, &challenge.challenge.0),
        challenge: Bytes(challenge.challenge.0),
        capabilities: Capabilities::of_this_app(core.settings().direct),
    };
    let registered = api.register_device(&device).await?;
    if registered.device.id != identity.device_id() {
        return Err(Error::BadAnswer("it registered another device".into()));
    }
    Ok((account, registered))
}

/// Repeats a request whose answer was lost.
async fn repeat<T, F: Future<Output = Result<T>>>(
    core: &Core,
    tries: u32,
    mut request: impl FnMut() -> F,
) -> Result<T> {
    let mut tried = 1;
    loop {
        match request().await {
            Err(Error::Network(_)) if tried < tries => tried += 1,
            result => return result,
        }
        tokio::time::sleep(core.options.timing.first_retry).await;
    }
}

/// Ends the sign-in but keeps the keys, so this stays the same, trusted device.
pub(crate) async fn sign_out(core: &Arc<Core>) -> Result<()> {
    let _signing = core.signing.lock().await;
    let session = core.session()?;
    let tell = async {
        match session.is_trusted() {
            true => session.api.log_out().await,
            false => session.api.delete_self().await,
        }
    };
    // Offline, the server ends it by itself in time; this PC forgets it either way.
    let told = tokio::time::timeout(Duration::from_secs(5), tell).await;
    if !matches!(told, Ok(Ok(()))) {
        tracing::warn!("the server wasn't told about signing out");
    }
    end(core, None).await
}

/// The devices that would lose touch with another one if this one left.
pub(crate) fn plan_leave(core: &Core) -> Result<Vec<LostDevice>> {
    let session = core.session()?;
    let mut statements = session.known().statements.clone();
    let trusted = session.known().trust.trusted.clone();
    let before = statements.clone();
    statements.push(session.state(StatementKind::Revocation, session.me));
    let mut lost = HashSet::new();
    for device in trusted.iter().filter(|id| **id != session.me) {
        let view = |statements: &[Statement]| {
            plop_protocol::trust(&session.account, *device, statements).trusted
        };
        let after = view(&statements);
        lost.extend(view(&before).difference(&after).copied());
    }
    lost.remove(&session.me);
    Ok(devices::lost_devices(&session, &lost))
}

pub(crate) async fn leave(core: &Arc<Core>) -> Result<()> {
    let _signing = core.signing.lock().await;
    let session = core.session()?;
    if session.is_trusted() {
        let revocation = session.state(StatementKind::Revocation, session.me);
        session.api.post_statements(&[revocation], false).await?;
    }
    session.api.delete_self().await?;
    core.end_session().await;
    forget_keys(core)?;
    end(core, None).await
}

/// Ends the session from one of its own tasks.
pub(crate) fn end_later(core: &Arc<Core>, session: &Arc<Session>, why: SignedOut) {
    let (core, session) = (core.clone(), session.clone());
    tokio::spawn(async move {
        let _signing = core.signing.lock().await;
        // Someone may have signed out, and even in again, meanwhile.
        if !core.session().is_ok_and(|now| Arc::ptr_eq(&now, &session)) {
            return;
        }
        if why == SignedOut::TooManyAttempts {
            // The server ends the session at once, which mustn't be taken for the reason.
            let told = session.api.post_step(&session.me, &Step::Reject);
            let _ = tokio::time::timeout(Duration::from_secs(5), told).await;
        }
        if let Err(error) = end(&core, Some(why)).await {
            tracing::error!(err = %error.for_log(), "couldn't clean up after signing out");
        }
    });
}

async fn end(core: &Arc<Core>, why: Option<SignedOut>) -> Result<()> {
    let waiting = core.session().is_ok_and(|s| !s.is_trusted());
    let why = match why {
        // That's all a waiting device hears when it's turned away.
        Some(SignedOut::Expired) if waiting => Some(SignedOut::Removed),
        why => why,
    };
    core.end_session().await;
    core.vault.forget_sign_in()?;
    // A device nobody trusts has nothing to lose, and as a new one it can be compared again.
    if waiting || matches!(why, Some(SignedOut::Removed | SignedOut::KeysLost)) {
        forget_keys(core)?;
    }
    match why {
        Some(why) => core.store.set(SIGNED_OUT, &why)?,
        None => core.store.unset(SIGNED_OUT)?,
    }
    core.emit(Event::Connection(Connection::Offline));
    core.emit(Event::Invite(None));
    core.emit(Event::Comparison(None));
    core.emit(Event::Devices(vec![]));
    core.emit(Event::Account(Account::SignedOut { why }));
    show_transfers(core)
}

/// This device isn't part of the account any more: it must return as a new one, trusting nobody.
fn forget_keys(core: &Arc<Core>) -> Result<()> {
    core.vault.forget_keys()?;
    core.store.forget_account()?;
    library::clear_traces(core);
    partial::sweep(core);
    core.store.unset(PASSWORD_SEEN)?;
    core.store.unset(SENDING)?;
    core.emit(Event::Sending(Sending::default()));
    core.store.unset(ACCOUNT)
}

fn show_transfers(core: &Core) -> Result<()> {
    // Oldest first, since each new one is shown on top.
    for transfer in core.store.recent_transfers()?.into_iter().rev() {
        core.emit(Event::Transfer(Box::new(transfer)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Options;
    use crate::secrets::MemorySecrets;

    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_is_written_for_an_account_once_it_is_forgotten() {
        let folder = std::env::temp_dir().join(format!("plop-test-left-{:016x}", now()));
        let secrets = Arc::new(MemorySecrets::default());
        let core = Core::open(Options::new(folder.clone(), folder.clone(), secrets, "0")).unwrap();
        let stored = StoredAccount {
            server: "http://127.0.0.1:9".into(),
            username: "someone".into(),
            account: Id::random(),
            device_name: "Desk".into(),
            trusted: true,
        };
        let keys = core.vault.keys_or_new().unwrap();
        let session = start_session(&core, stored, keys, Zeroizing::default()).unwrap();
        let (started, has_started) = tokio::sync::oneshot::channel();
        let late = core.clone();
        // Like a task that has just heard the server's answer.
        let writes = tokio::spawn(async move {
            started.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            late.store.hear_tags(7, true, &[]).unwrap();
        });
        lock(&session.tasks).push(writes);
        has_started.await.unwrap();

        end(&core, Some(SignedOut::Removed)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(core.store.tags_revision().unwrap(), None);
        drop((core, session));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
