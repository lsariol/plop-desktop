//! Introducing two devices to each other, by QR code or by comparing a number.
//!
//! The server only passes messages on. Each step here is worked out from the messages so far, so
//! one that arrived while Plop was away, or was answered twice, changes nothing.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use plop_protocol::{
    Hash, Id, Nonce, PairingLink, PairingSecret, Statement, StatementKind, comparison_code,
    comparison_commitment, sha256,
};

use crate::account::Session;
use crate::api::{Code, DeviceState, Step};
use crate::engine::Core;
use crate::error::{Error, Result};
use crate::store::{KnownDevice, now};
use crate::view::{Comparison, ComparisonEnd, Event, Invite, Notice, Private, SignedOut};
use crate::{account, devices};

/// How often two devices may compare numbers. More tries would let a hostile server wait for
/// two numbers that happen to agree.
const MAX_ATTEMPTS: u8 = 3;

/// The introductions this device is part of.
#[derive(Default)]
pub(crate) struct Pairing {
    invite: Option<OpenInvite>,
    comparison: Option<Attempt>,
    /// Attempts this device started, by the device that wants to join.
    started: HashMap<Id, u8>,
    /// Attempts others started with this device.
    answered: u8,
}

struct OpenInvite {
    pairing: Id,
    secret: PairingSecret,
    shown: Instant,
    shown_at: SystemTime,
    guest: Option<Guest>,
}

/// The one device a code lets in, until the server is known to trust it.
struct Guest {
    device: Id,
    name: String,
    approvals: [Statement; 2],
}

/// One comparison. A has shown it's trusted by some device; B wants to join.
struct Attempt {
    role: Role,
    peer: Id,
    peer_name: String,
    commit: Hash,
    /// This device's own nonce.
    nonce: Nonce,
    number: Option<String>,
    confirmed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    A,
    B,
}

impl Attempt {
    /// The device whose request the messages belong to: the one that wants to join.
    fn joining(&self, session: &Session) -> Id {
        match self.role {
            Role::A => self.peer,
            Role::B => session.me,
        }
    }
}

/// Shows a new code. An earlier one stops working.
pub(crate) async fn invite(core: &Core) -> Result<()> {
    let session = trusted_session(core)?;
    let mut pairing = session.pairing.lock().await;
    if let Some(old) = pairing.invite.take() {
        let _ = session.api.cancel_pairing(&old.pairing).await;
    }
    let (id, secret) = (Id::random(), PairingSecret::random());
    let token = secret.join_token(&id);
    let made = session
        .api
        .create_pairing(&id, &sha256(token.as_slice()))
        .await?;
    let link = PairingLink {
        origin: session.server().trim_end_matches('/').to_owned(),
        pairing: id,
        secret: secret.clone(),
        device: session.me,
    };
    pairing.invite = Some(OpenInvite {
        pairing: id,
        secret,
        shown: Instant::now(),
        shown_at: SystemTime::now(),
        guest: None,
    });
    let mut code = made.code;
    if code.len() == 8 && code.is_ascii() {
        code.insert(4, '-');
    }
    let longest = now() + core.options.timing.pairing.as_secs().cast_signed();
    core.emit(Event::Invite(Some(Invite {
        link: Private(link.reveal().to_string()),
        code: Private(code),
        expires_at: made.expires_at.as_second().min(longest),
    })));
    Ok(())
}

pub(crate) async fn cancel_invite(core: &Core) -> Result<()> {
    let session = core.session()?;
    let mut pairing = session.pairing.lock().await;
    let Some(invite) = pairing.invite.take() else {
        return Ok(());
    };
    core.emit(Event::Invite(None));
    session.api.cancel_pairing(&invite.pairing).await
}

/// B's side of a QR code: checks the device that showed it, then proves having seen the code.
pub(crate) async fn answer_link(core: &Core, session: &Session, link: &PairingLink) -> Result<()> {
    let _pairing = session.pairing.lock().await;
    let mut listing = session.api.devices().await?;
    listing
        .devices
        .retain(|d| d.keys.verify(&session.account, &d.id).is_ok());
    if !listing.devices.iter().any(|d| d.id == link.device) {
        return Err(Error::refused(
            "The server gave other keys than the code's own device has. Nothing was joined; show a new code and try again.",
        ));
    }
    let answered = steps(session, &session.me).await?;
    if answered.iter().any(|s| matches!(s, Step::Qr { .. })) {
        return Ok(());
    }
    // The code itself vouches for the device, so this one trusts it from here on.
    let approval = session.state(StatementKind::Approval, link.device);
    core.store.save_devices(&listing.devices)?;
    devices::add_statements(core, session, std::slice::from_ref(&approval))?;
    let mac = link
        .secret
        .mac(&session.account, &link.pairing, &link.device, &session.me);
    let step = Step::Qr {
        pairing_id: link.pairing,
        mac,
        approval,
    };
    session.api.post_step(&session.me, &step).await
}

/// Starts comparing a number with another device: A's first message.
pub(crate) async fn compare(core: &Core, device: Id) -> Result<()> {
    let session = trusted_session(core)?;
    let mut pairing = session.pairing.lock().await;
    let peer = session
        .device(&device)
        .filter(|d| d.listed && d.id != session.me)
        .ok_or_else(|| Error::refused("That device isn't waiting any more."))?;
    // One that's still waiting may have missed the end of an earlier comparison.
    if session.trusts(&device) && peer.state != DeviceState::Pending {
        return Err(Error::refused("That device is trusted already."));
    }
    if session.known().trust.revoked.contains(&device) {
        return Err(Error::refused(
            "That device was removed, which can't be undone. It can join again as a new device.",
        ));
    }
    let started = pairing.started.entry(device).or_default();
    if *started >= MAX_ATTEMPTS {
        return Err(Error::refused(
            "Three comparisons with that device were started already. Turn it away and sign in on it again: it then comes back as a new device.",
        ));
    }
    let nonce = Nonce::random();
    let commit = comparison_commitment(&session.account, &session.me, &device, &nonce);
    let step = Step::Commit {
        from: session.me,
        commit,
    };
    session.api.post_step(&device, &step).await?;
    *started += 1;
    pairing.comparison = Some(Attempt {
        role: Role::A,
        peer: device,
        peer_name: peer.name,
        commit,
        nonce,
        number: None,
        confirmed: false,
    });
    show(core, &pairing);
    Ok(())
}

/// The person saw the same number on both devices: only now does this one sign its approval.
pub(crate) async fn numbers_match(core: &Core) -> Result<()> {
    let session = core.session()?;
    let mut pairing = session.pairing.lock().await;
    let attempt = pairing
        .comparison
        .as_mut()
        .filter(|attempt| attempt.number.is_some())
        .ok_or_else(|| Error::refused("There's no number to compare."))?;
    if !attempt.confirmed {
        let approval = session.state(StatementKind::Approval, attempt.peer);
        let step = Step::Approve {
            approval: approval.clone(),
        };
        session
            .api
            .post_step(&attempt.joining(&session), &step)
            .await?;
        attempt.confirmed = true;
        devices::add_statements(core, &session, &[approval])?;
    }
    show(core, &pairing);
    session.work.pairing();
    Ok(())
}

/// The numbers differ, or the person doesn't know the device: it ends for both.
pub(crate) async fn numbers_differ(core: &Core) -> Result<()> {
    let session = core.session()?;
    let mut pairing = session.pairing.lock().await;
    let Some(attempt) = pairing.comparison.take() else {
        return Ok(());
    };
    show(core, &pairing);
    let joining = attempt.joining(&session);
    session.api.post_step(&joining, &Step::Reject).await
}

/// Turns away a device that waits for approval.
pub(crate) async fn reject(core: &Core, device: Id) -> Result<()> {
    let session = trusted_session(core)?;
    let mut pairing = session.pairing.lock().await;
    if pairing
        .comparison
        .as_ref()
        .is_some_and(|c| c.peer == device)
    {
        pairing.comparison = None;
        show(core, &pairing);
    }
    session.api.post_step(&device, &Step::Reject).await?;
    session.work.devices();
    Ok(())
}

fn trusted_session(core: &Core) -> Result<Arc<Session>> {
    let session = core.session()?;
    if session.is_trusted() {
        Ok(session)
    } else {
        Err(Error::refused(
            "This device is still waiting to be approved.",
        ))
    }
}

/// Looks at the messages of every introduction this device is part of, and answers them.
pub(crate) async fn refresh(core: &Arc<Core>, session: &Arc<Session>) -> Result<()> {
    if !session.is_trusted()
        && let Some(link) = core.vault.link()?
    {
        answer_link(core, session, &PairingLink::parse(&link)?).await?;
    }
    let mut pairing = session.pairing.lock().await;
    if session.is_trusted() {
        check_invite(core, session, &mut pairing).await?;
    }
    match &pairing.comparison {
        Some(attempt) if attempt.role == Role::A => {
            go_on_as_a(core, session, &mut pairing).await?;
        }
        _ => go_on_as_b(core, session, &mut pairing).await?,
    }
    finish_if_done(core, session, &mut pairing);
    Ok(())
}

/// The messages about a device that's joining. None once its introduction is over.
async fn steps(session: &Session, joining: &Id) -> Result<Vec<Step>> {
    match session.api.steps(joining).await {
        Err(e) if matches!(e.code(), Some(Code::NotFound | Code::WrongState)) => Ok(vec![]),
        result => result,
    }
}

/// A's side of a QR code: lets in the one device that proves it saw the code. The answer to that
/// may get lost, so it's done only once the device is trusted.
async fn check_invite(core: &Core, session: &Session, pairing: &mut Pairing) -> Result<()> {
    let Some(invite) = &mut pairing.invite else {
        return Ok(());
    };
    if invite.guest.is_none() {
        let limit = core.options.timing.pairing;
        // Both clocks, since one may stand still while the PC sleeps and the other can be changed.
        if invite.shown.elapsed() > limit || invite.shown_at.elapsed().is_ok_and(|e| e > limit) {
            pairing.invite = None;
            core.emit(Event::Invite(None));
            return Ok(());
        }
        invite.guest = find_guest(session, invite).await?;
        if invite.guest.is_some() {
            // One code lets in one device, so nobody else needs to see it.
            core.emit(Event::Invite(None));
        }
    }
    if let Some(Guest {
        device,
        name,
        approvals,
    }) = &invite.guest
    {
        let is_in = |d: &KnownDevice| d.listed && d.state == DeviceState::Trusted;
        if !session.device(device).is_some_and(|d| is_in(&d)) {
            let approval = approvals[0].clone();
            let posted = session
                .api
                .post_step(device, &Step::Approve { approval })
                .await;
            match posted {
                Err(error)
                    if matches!(
                        error.code(),
                        Some(Code::NotFound | Code::WrongState | Code::Conflict)
                    ) =>
                {
                    tracing::warn!(err = %error, "the device that scanned the code is gone");
                    pairing.invite = None;
                    return Ok(());
                }
                posted => posted?,
            }
        }
        devices::add_statements(core, session, approvals)?;
        core.tell(Notice::Paired {
            device: *device,
            name: name.clone(),
        });
        pairing.invite = None;
    }
    Ok(())
}

/// The first waiting device that proves it saw the code.
async fn find_guest(session: &Session, invite: &OpenInvite) -> Result<Option<Guest>> {
    let waiting: Vec<KnownDevice> = {
        let known = session.known();
        let waiting = known.devices.iter().filter(|d| d.listed);
        waiting
            .filter(|d| d.state == DeviceState::Pending)
            .cloned()
            .collect()
    };
    for device in waiting {
        for step in steps(session, &device.id).await? {
            let Step::Qr {
                pairing_id,
                mac,
                approval,
            } = step
            else {
                continue;
            };
            let (account, id) = (&session.account, &invite.pairing);
            let is_proof = pairing_id == *id
                && invite
                    .secret
                    .verify_mac(account, id, &session.me, &device.id, &mac)
                && is_approval(session, &approval, &device.id);
            if is_proof {
                let mine = session.state(StatementKind::Approval, device.id);
                return Ok(Some(Guest {
                    device: device.id,
                    name: device.name,
                    approvals: [mine, approval],
                }));
            }
        }
    }
    Ok(None)
}

/// Whether a statement is `by`'s own approval of this device.
fn is_approval(session: &Session, statement: &Statement, by: &Id) -> bool {
    statement.kind == StatementKind::Approval
        && statement.by == *by
        && statement.subject == session.me
        && statement.verify(&session.account).is_ok()
}

/// What follows the last commit, which starts the newest attempt.
fn newest_attempt(steps: &[Step]) -> Option<(Id, Hash, &[Step])> {
    let at = steps
        .iter()
        .rposition(|s| matches!(s, Step::Commit { .. }))?;
    match &steps[at] {
        Step::Commit { from, commit } => Some((*from, *commit, &steps[at + 1..])),
        _ => None,
    }
}

async fn go_on_as_a(core: &Core, session: &Session, pairing: &mut Pairing) -> Result<()> {
    let Some(attempt) = &mut pairing.comparison else {
        return Ok(());
    };
    let peer = attempt.peer;
    // Once it's turned away, the server forgets the device and its messages.
    if !session.device(&peer).is_some_and(|d| d.listed) {
        end(core, pairing, ComparisonEnd::Rejected);
        return Ok(());
    }
    let log = steps(session, &peer).await?;
    keep_approvals(core, session, &log, &peer)?;
    let Some((_, commit, answers)) = newest_attempt(&log) else {
        return Ok(());
    };
    if commit != attempt.commit {
        end(core, pairing, ComparisonEnd::Replaced);
        return Ok(());
    }
    if answers.iter().any(|s| matches!(s, Step::Reject)) {
        end(core, pairing, ComparisonEnd::Rejected);
        return Ok(());
    }
    // Only the first nonce counts: a second one could be an answer to ours.
    let theirs = answers.iter().find_map(|s| match s {
        Step::NonceB { nonce } => Some(*nonce),
        _ => None,
    });
    let Some(theirs) = theirs.filter(|_| attempt.number.is_none()) else {
        return Ok(());
    };
    if !answers.iter().any(|s| matches!(s, Step::NonceA { .. })) {
        let step = Step::NonceA {
            nonce: attempt.nonce,
        };
        session.api.post_step(&peer, &step).await?;
    }
    let code = comparison_code(
        &session.account,
        &session.me,
        &peer,
        &attempt.nonce,
        &theirs,
    );
    attempt.number = Some(spaced(&code));
    show(core, pairing);
    Ok(())
}

async fn go_on_as_b(core: &Arc<Core>, session: &Arc<Session>, pairing: &mut Pairing) -> Result<()> {
    let log = steps(session, &session.me).await?;
    let Some((from, commit, answers)) = newest_attempt(&log) else {
        return Ok(());
    };
    keep_approvals(core, session, &log, &from)?;
    if answers.iter().any(|s| matches!(s, Step::Reject)) {
        end(core, pairing, ComparisonEnd::Rejected);
        return Ok(());
    }
    let theirs = answers.iter().find_map(|s| match s {
        Step::NonceA { nonce } => Some(*nonce),
        _ => None,
    });
    let mine = answers.iter().find_map(|s| match s {
        Step::NonceB { nonce } => Some(*nonce),
        _ => None,
    });
    if pairing
        .comparison
        .as_ref()
        .is_none_or(|c| c.commit != commit)
    {
        if mine.is_some() || session.is_trusted() && session.trusts(&from) {
            // Answered before a restart, so its nonce is gone; or already over.
            return Ok(());
        }
        // The device list was just checked: its keys are this ID's own.
        let Some(peer) = session.device(&from).filter(|d| d.id != session.me) else {
            return Err(Error::BadAnswer(
                "an unknown device compares numbers".into(),
            ));
        };
        pairing.answered += 1;
        if pairing.answered > MAX_ATTEMPTS {
            end(core, pairing, ComparisonEnd::TooManyAttempts);
            if !session.is_trusted() {
                let _ = session.api.post_step(&session.me, &Step::Reject).await;
                account::end_later(core, session, SignedOut::TooManyAttempts);
            }
            return Ok(());
        }
        pairing.comparison = Some(Attempt {
            role: Role::B,
            peer: from,
            peer_name: peer.name,
            commit,
            nonce: Nonce::random(),
            number: None,
            confirmed: false,
        });
        show(core, pairing);
    }
    let Some(attempt) = &mut pairing.comparison else {
        return Ok(());
    };
    match mine {
        None => {
            let step = Step::NonceB {
                nonce: attempt.nonce,
            };
            return session.api.post_step(&session.me, &step).await;
        }
        Some(nonce) if nonce != attempt.nonce => {
            end(core, pairing, ComparisonEnd::Tampered);
            return Ok(());
        }
        Some(_) => {}
    }
    let Some(theirs) = theirs.filter(|_| attempt.number.is_none()) else {
        return Ok(());
    };
    if comparison_commitment(&session.account, &from, &session.me, &theirs) != commit {
        end(core, pairing, ComparisonEnd::Tampered);
        return Ok(());
    }
    let code = comparison_code(
        &session.account,
        &from,
        &session.me,
        &theirs,
        &attempt.nonce,
    );
    attempt.number = Some(spaced(&code));
    show(core, pairing);
    Ok(())
}

/// Keeps the other side's approval of this device, which others need to see.
fn keep_approvals(core: &Core, session: &Session, log: &[Step], peer: &Id) -> Result<()> {
    let approvals: Vec<Statement> = log
        .iter()
        .filter_map(|step| match step {
            Step::Approve { approval } => Some(approval),
            _ => None,
        })
        .filter(|approval| is_approval(session, approval, peer))
        .filter(|approval| !session.known().statements.contains(approval))
        .cloned()
        .collect();
    if approvals.is_empty() {
        return Ok(());
    }
    devices::add_statements(core, session, &approvals)
}

/// A comparison is over once both devices have approved each other.
fn finish_if_done(core: &Core, session: &Session, pairing: &mut Pairing) {
    let Some(attempt) = &pairing.comparison else {
        return;
    };
    let peer = attempt.peer;
    if !session.trusts(&peer) {
        return;
    }
    let approved = session
        .known()
        .statements
        .iter()
        .any(|s| is_approval(session, s, &peer));
    if approved {
        let name = attempt.peer_name.clone();
        pairing.comparison = None;
        show(core, pairing);
        core.tell(Notice::Paired { device: peer, name });
    }
}

fn end(core: &Core, pairing: &mut Pairing, why: ComparisonEnd) {
    if let Some(attempt) = pairing.comparison.take() {
        show(core, pairing);
        core.tell(Notice::ComparisonEnded {
            device: attempt.peer,
            why,
        });
    }
}

fn show(core: &Core, pairing: &Pairing) {
    let shown = pairing.comparison.as_ref().map(|attempt| Comparison {
        device: attempt.peer,
        name: attempt.peer_name.clone(),
        number: attempt.number.clone(),
        confirmed: attempt.confirmed,
    });
    core.emit(Event::Comparison(shown));
}

/// `493201` as `493 201`.
fn spaced(code: &str) -> String {
    let (first, second) = code.split_at(3);
    format!("{first} {second}")
}
