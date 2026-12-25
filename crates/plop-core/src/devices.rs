//! The account's devices: who is trusted, and who no longer is.

use std::collections::HashSet;
use std::sync::Arc;

use plop_protocol::{Id, Statement, StatementKind, trust};

use crate::account::{self, Known, Session, end_later};
use crate::api::DeviceState;
use crate::engine::Core;
use crate::error::{Error, Result};
use crate::store::KnownDevice;
use crate::view::{Device, Event, LostDevice, Notice, SignedOut};

/// Asks the server for devices and statements.
pub(crate) async fn refresh(core: &Arc<Core>, session: &Arc<Session>) -> Result<()> {
    let _refreshing = session.refreshing.lock().await;
    let listing = session.api.devices().await?;
    let mine = listing.devices.iter().find(|d| d.id == session.me);
    let (my_state, my_key_no, my_name) = match mine {
        Some(device) => (device.state, device.keys.key_no, device.name.clone()),
        None => return Err(Error::BadAnswer("this device isn't in its list".into())),
    };
    let lost_its_place = my_state == DeviceState::Pending && session.is_trusted();
    if my_state == DeviceState::Revoked || lost_its_place {
        end_later(core, session, SignedOut::Removed);
        return Err(Error::SignedOut);
    }

    // Keys that aren't the device's own, and statements nobody signed, never get further.
    let (records, forged): (Vec<_>, Vec<_>) = listing
        .devices
        .into_iter()
        .partition(|d| d.keys.verify(&session.account, &d.id).is_ok());
    for device in forged {
        tracing::warn!(device = %device.id, "the server gave keys that aren't this device's");
    }
    let statements: Vec<Statement> = listing
        .statements
        .into_iter()
        .filter(|s| s.verify(&session.account).is_ok())
        .collect();
    core.store.save_devices(&records)?;
    core.store.add_statements(&statements)?;
    session.known().online = records.iter().filter(|d| d.online).map(|d| d.id).collect();
    if my_state == DeviceState::Trusted {
        session.becomes_trusted(core)?;
    }
    session.is_called(core, my_name)?;
    recompute(core, session)?;
    session.direct.may_have_changed();
    if my_key_no < session.identity().key_no() {
        // Replacing the key was interrupted before the server had it.
        let keys = session.identity().statement(&session.account);
        session.api.put_keys(&keys).await?;
    }
    Ok(())
}

/// Tells about devices that started waiting for approval.
pub(crate) fn announce_waiting(core: &Core, session: &Session) {
    if !session.is_trusted() {
        return;
    }
    let mut known = session.known();
    let is_new = |d: &&KnownDevice| {
        let settled = d.id == session.me || known.trust.trusted.contains(&d.id);
        is_waiting(d) && !settled
    };
    let waiting: Vec<(Id, String)> = known
        .devices
        .iter()
        .filter(is_new)
        .map(|d| (d.id, d.name.clone()))
        .collect();
    known
        .announced
        .retain(|id| waiting.iter().any(|(waiting, _)| waiting == id));
    for (device, name) in waiting {
        if known.announced.insert(device) {
            core.tell(Notice::DeviceWaiting { device, name });
        }
    }
}

fn is_waiting(device: &KnownDevice) -> bool {
    device.listed && device.state == DeviceState::Pending
}

/// Works out trust again from everything recorded, and tells about what changed.
pub(crate) fn recompute(core: &Core, session: &Session) -> Result<()> {
    // Held all along, so an older result never follows a newer one.
    let mut known = session.known();
    let devices = core.store.devices()?;
    let statements = core.store.statements()?;
    let new = trust(&session.account, session.me, &statements);
    let trusted: Vec<Id> = new.trusted.iter().copied().collect();
    core.store.set_trusted(&trusted)?;

    let notices = changes(session.me, &devices, &statements, &new.trusted);
    let changed = known.trust != new;
    known.devices = devices;
    known.statements = statements;
    known.trust = new;
    show(core, session, &known);
    drop(known);
    for notice in notices {
        core.tell(notice);
    }
    if changed {
        session.transfers.hint_all();
    }
    Ok(())
}

/// What the person must be told: devices trusted or lost through someone else's word.
/// `devices` still say who was trusted before.
fn changes(
    me: Id,
    devices: &[KnownDevice],
    statements: &[Statement],
    trusted: &HashSet<Id>,
) -> Vec<Notice> {
    let mut notices = Vec::new();
    for device in devices.iter().filter(|d| d.id != me) {
        let about = |kind| {
            let about = move |s: &&Statement| s.kind == kind && s.subject == device.id;
            statements.iter().filter(about)
        };
        let (id, name) = (device.id, device.name.clone());
        match (device.trusted, trusted.contains(&device.id)) {
            (false, true) => {
                let mut approvals = about(StatementKind::Approval);
                if approvals.clone().any(|s| s.by == me) {
                    continue;
                }
                if let Some(approval) = approvals.find(|s| trusted.contains(&s.by)) {
                    notices.push(Notice::DeviceAdded {
                        device: id,
                        name,
                        by: approval.by,
                    });
                }
            }
            (true, false) => {
                let revocations: Vec<Id> = about(StatementKind::Revocation).map(|s| s.by).collect();
                if !revocations.contains(&me) {
                    notices.push(Notice::DeviceLost {
                        device: id,
                        name,
                        by: revocations.first().copied(),
                    });
                }
            }
            _ => {}
        }
    }
    notices
}

/// Shows the devices as they're known now.
pub(crate) fn show(core: &Core, session: &Session, known: &Known) {
    let shown = known.devices.iter().filter(|d| {
        let trusted = known.trust.trusted.contains(&d.id);
        trusted || d.listed && d.state != DeviceState::Revoked
    });
    let devices = shown
        .map(|d| Device {
            id: d.id,
            name: d.name.clone(),
            kind: d.kind.clone(),
            platform: d.platform.clone(),
            this_device: d.id == session.me,
            trusted: known.trust.trusted.contains(&d.id),
            waiting: is_waiting(d),
            online: known.online.contains(&d.id),
            push: d.push,
            can_receive: d.capabilities.receive,
            max_file_bytes: d.capabilities.max_file_bytes,
            direct: d.capabilities.direct,
            keys_refused: d.keys_refused,
            approved_by: approvers(&known.statements, &known.trust.trusted, &d.id),
            default_destination: d.default_destination,
            last_seen_at: d.last_seen_at,
        })
        .collect();
    core.emit(Event::Devices(devices));
}

/// The trusted devices that approved one.
fn approvers(statements: &[Statement], trusted: &HashSet<Id>, device: &Id) -> Vec<Id> {
    statements
        .iter()
        .filter(|s| s.kind == StatementKind::Approval && s.subject == *device)
        .filter(|s| trusted.contains(&s.by))
        .map(|s| s.by)
        .collect()
}

/// Keeps statements this device made or checked, and works out trust again.
pub(crate) fn add_statements(
    core: &Core,
    session: &Session,
    statements: &[Statement],
) -> Result<()> {
    core.store.add_statements(statements)?;
    recompute(core, session)
}

/// Describes devices for the person to decide about.
pub(crate) fn lost_devices(session: &Session, lost: &HashSet<Id>) -> Vec<LostDevice> {
    let known = session.known();
    let name = |id: &Id| {
        let device = known.devices.iter().find(|d| d.id == *id);
        device.map_or_else(|| id.short(), |d| d.name.clone())
    };
    let kind = |id: &Id| {
        let device = known.devices.iter().find(|d| d.id == *id);
        device.map(|d| d.kind.clone()).unwrap_or_default()
    };
    let mut lost: Vec<LostDevice> = lost
        .iter()
        .map(|id| LostDevice {
            id: *id,
            name: name(id),
            kind: kind(id),
            approved_by: approvers(&known.statements, &known.trust.trusted, id),
        })
        .collect();
    lost.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
    lost
}

/// The devices this one would stop trusting if it revoked `devices`, those left out.
fn would_lose(session: &Session, statements: &[Statement], devices: &[Id]) -> HashSet<Id> {
    let before = session.known().trust.trusted.clone();
    let mut statements = statements.to_vec();
    for device in devices {
        statements.push(session.state(StatementKind::Revocation, *device));
    }
    let after = trust(&session.account, session.me, &statements).trusted;
    let mut lost: HashSet<Id> = before.difference(&after).copied().collect();
    lost.retain(|id| !devices.contains(id));
    lost
}

/// Gives any of the account's devices another name, for everyone.
pub(crate) async fn rename(core: &Arc<Core>, device: Id, name: &str) -> Result<()> {
    let session = core.session()?;
    if !session.is_trusted() {
        return Err(Error::refused("This device isn't part of the account yet."));
    }
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::refused("Give the device a name."));
    }
    session.api.rename_device(&device, name).await?;
    refresh(core, &session).await
}

/// Chooses where a device's new sends go. None means the account's default.
pub(crate) async fn set_device_default(core: &Arc<Core>, device: Id, to: Option<Id>) -> Result<()> {
    let session = check_default(core, to)?;
    if to == Some(device) {
        return Err(Error::refused("A device can't send to itself."));
    }
    session.api.set_device_default(&device, to).await?;
    refresh(core, &session).await
}

/// Chooses where every device without a default of its own sends to.
pub(crate) async fn set_account_default(core: &Arc<Core>, to: Option<Id>) -> Result<()> {
    let session = check_default(core, to)?;
    session.api.set_account_default(to).await?;
    account::refresh(core, &session).await
}

fn check_default(core: &Core, to: Option<Id>) -> Result<Arc<Session>> {
    let session = core.session()?;
    if !session.is_trusted() {
        return Err(Error::refused("This device isn't part of the account yet."));
    }
    if !core.sending().has_defaults {
        return Err(Error::refused(
            "This server doesn't have default devices yet. It needs an update.",
        ));
    }
    if to.is_some_and(|to| !session.trusts(&to)) {
        return Err(Error::refused(
            "That device isn't one of your trusted devices.",
        ));
    }
    Ok(session)
}

pub(crate) fn plan_revoke(core: &Core, device: Id) -> Result<Vec<LostDevice>> {
    let session = core.session()?;
    check_can_revoke(&session, &device)?;
    let statements = session.known().statements.clone();
    let lost = would_lose(&session, &statements, &[device]);
    Ok(lost_devices(&session, &lost))
}

fn check_can_revoke(session: &Session, device: &Id) -> Result<()> {
    if *device == session.me {
        return Err(Error::refused(
            "To remove this device itself, leave the account.",
        ));
    }
    match session.device(device) {
        Some(_) => Ok(()),
        None => Err(Error::refused("That device isn't part of this account.")),
    }
}

/// Removes a device. The person must have chosen for every other device that goes with it.
pub(crate) async fn revoke(
    core: &Arc<Core>,
    device: Id,
    keep: &[Id],
    remove: &[Id],
    keep_received: bool,
) -> Result<()> {
    let session = core.session()?;
    check_can_revoke(&session, &device)?;
    if keep_received && !core.sending().can_keep_received {
        return Err(Error::refused(
            "This server can't let a removed device keep its Inbox yet. It needs an update.",
        ));
    }
    let known = session.known().statements.clone();
    let lost = would_lose(&session, &known, &[device]);
    let chosen = |id: &Id| keep.contains(id) != remove.contains(id);
    if !lost.iter().all(chosen) || !keep.iter().chain(remove).all(|id| lost.contains(id)) {
        return Err(Error::refused(
            "The devices changed meanwhile. Look at the list again, and choose for each one.",
        ));
    }
    let sign = |kind, ids: &[Id]| -> Vec<Statement> {
        ids.iter().map(|id| session.state(kind, *id)).collect()
    };
    let mut statements = sign(StatementKind::Approval, keep);
    statements.extend(sign(StatementKind::Revocation, remove));
    statements.extend(sign(StatementKind::Revocation, &[device]));
    session
        .api
        .post_statements(&statements, keep_received)
        .await?;
    add_statements(core, &session, &statements)
}

/// Makes a new encryption key. The old one stays until no transfer needs it.
pub(crate) async fn replace_key(core: &Arc<Core>) -> Result<()> {
    let _signing = core.signing.lock().await;
    let session = core.session()?;
    if !session.is_trusted() {
        return Err(Error::refused("This device isn't part of the account yet."));
    }
    let keys = session.keys().with_new()?;
    core.vault.save_keys(&keys)?;
    session.set_keys(keys);
    // If this fails, the next look at the device list notices and tries again.
    let statement = session.identity().statement(&session.account);
    let published = session.api.put_keys(&statement).await;
    session.work.everything();
    published
}

/// Erases encryption keys older than any an unfinished transfer needs. `published` is the key the
/// server gave others before it was asked which transfers are unfinished.
pub(crate) async fn retire_keys(
    core: &Core,
    session: &Session,
    published: Option<u64>,
    in_use: impl Iterator<Item = u64>,
) -> Result<()> {
    if !session.keys().has_old() {
        return Ok(());
    }
    // Held from reading the keys to saving them, so one that's being made isn't erased.
    let _signing = core.signing.lock().await;
    let keys = session.keys();
    // Only once the server hands out the new key can no new transfer use the old one.
    if published != Some(keys.current().key_no()) {
        return Ok(());
    }
    let current = keys.current().key_no();
    let keys = keys.since(in_use.fold(current, u64::min));
    core.vault.save_keys(&keys)?;
    session.set_keys(keys);
    Ok(())
}
