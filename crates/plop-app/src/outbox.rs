//! Writing and sending: what happens to the drafts, and whether one can be sent.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use gpui::{ClipboardItem, Context, PathPromptOptions};
use jiff::ZonedDateTime;
use plop_core::{Account, Command, Connection, Device, Id, Reply, SignedOut, Snapshot, limits};

use crate::app::{Page, Plop};
use crate::drafts::{self, Attached, Draft, Drafts, Found, Pasted, Place};
use crate::notices;
use crate::present::{SHORT_NAME, file_name, problem_words, short_device_name};
use crate::text::{shorten, size};

/// Typing isn't saved letter by letter.
const SAVE_AFTER: Duration = Duration::from_secs(1);

/// A draft while it's written.
#[derive(Default)]
pub struct Composing {
    pub draft: Draft,
    /// Why something the person just did didn't work.
    pub problem: Option<String>,
    /// How many groups of files are being looked at.
    pub adding: usize,
    pub is_sending: bool,
}

#[derive(Default)]
pub struct Outbox {
    account: Option<Id>,
    page: Composing,
    quick: Composing,
    /// Files of transfers the engine accepted but hasn't shown yet.
    accepted: HashMap<Id, Vec<PathBuf>>,
    will_save: bool,
}

impl Outbox {
    pub fn new(drafts: Drafts) -> Self {
        let composing = |draft| Composing {
            draft,
            ..Composing::default()
        };
        Self {
            account: drafts.account,
            page: composing(drafts.page),
            quick: composing(drafts.quick),
            ..Self::default()
        }
    }

    pub fn at(&self, place: Place) -> &Composing {
        match place {
            Place::Page => &self.page,
            Place::Quick => &self.quick,
        }
    }

    pub fn at_mut(&mut self, place: Place) -> &mut Composing {
        match place {
            Place::Page => &mut self.page,
            Place::Quick => &mut self.quick,
        }
    }

    pub fn has_draft(&self) -> bool {
        !self.page.draft.is_empty() || !self.quick.draft.is_empty()
    }

    fn drafts(&self) -> Drafts {
        Drafts {
            account: self.account,
            page: self.page.draft.clone(),
            quick: self.quick.draft.clone(),
        }
    }

    /// Drafts go with the account: when the person or another device ended the sign-in, or when
    /// another account signs in. Answers whether some went.
    fn follow(&mut self, account: &Account) -> bool {
        let goes = match account {
            Account::Ready(signed_in) => {
                let before = self.account.replace(signed_in.account);
                before.is_some_and(|before| before != signed_in.account)
            }
            Account::SignedOut {
                why: Some(SignedOut::Expired | SignedOut::KeysLost),
            }
            | Account::Waiting(_) => false,
            Account::SignedOut { .. } => self.account.take().is_some() || self.has_draft(),
        };
        if goes {
            self.page = Composing::default();
            self.quick = Composing::default();
        }
        goes
    }

    /// The files a pasted picture could still be needed as.
    fn needed(&self, snapshot: &Snapshot) -> HashSet<PathBuf> {
        let drafts = [&self.page.draft, &self.quick.draft];
        let drafted = drafts.into_iter().flat_map(|d| &d.files).map(|f| &f.path);
        let under_way = snapshot.transfers.iter().filter(|t| !t.state.is_finished());
        let sent = under_way
            .flat_map(|t| &t.files)
            .filter_map(|f| f.path.as_ref());
        let accepted = self.accepted.values().flatten();
        drafted.chain(sent).chain(accepted).cloned().collect()
    }
}

/// The device a draft goes to. None when the person has to choose.
pub fn destination<'a>(draft: &Draft, snapshot: &'a Snapshot) -> Option<&'a Device> {
    let wanted = draft.to.or_else(|| snapshot.default_destination())?;
    let device = snapshot.devices.iter().find(|d| d.id == wanted)?;
    device.is_destination().then_some(device)
}

/// What keeps a draft from being sent, however complete it is.
pub fn obstacle(draft: &Draft, snapshot: &Snapshot) -> Option<String> {
    let destination = destination(draft, snapshot);
    if draft.to.is_some() && destination.is_none() {
        return Some("The device you chose can't be sent to any more. Choose another one.".into());
    }
    let unusable = |file: &&Attached| !matches!(file.found, Found::NotLooked | Found::File { .. });
    if let Some(file) = draft.files.iter().find(unusable) {
        let name = shorten(&file_name(&file.path), SHORT_NAME);
        return Some(match file.found {
            Found::Forbidden => format!(
                "Windows doesn't let Plop read {name}. Change its permissions in File Explorer, or remove it here."
            ),
            Found::Unreadable => {
                format!("Plop can't read {name}. Check that you can open it, or remove it here.")
            }
            _ => format!("{name} isn't there any more. Remove it here, or put it back."),
        });
    }
    if let Some(destination) = destination
        && let Some(limit) = destination.max_file_bytes
    {
        let too_large =
            |file: &&Attached| matches!(file.found, Found::File { size } if size > limit);
        if let Some(file) = draft.files.iter().find(too_large) {
            return Some(format!(
                "{} is too large. {} takes files up to {}.",
                shorten(&file_name(&file.path), SHORT_NAME),
                short_device_name(snapshot, &destination.id),
                size(limit)
            ));
        }
    }
    if let Some(most) = snapshot.sending.most_bytes
        && !snapshot.sending.takes(draft.sizes())
    {
        return Some(format!(
            "That's too much for one send: your account allows {}. Send it in parts.",
            size(most)
        ));
    }
    if draft.text.len() > limits::MAX_TEXT {
        return Some("The message is too long. Save it as a file and send that.".into());
    }
    let destination = destination.filter(|_| snapshot.sending.needs_online)?;
    if snapshot.connection != Connection::Online {
        return Some("This PC is offline, and your server doesn't keep anything for later. Send this once it's connected.".into());
    }
    if !destination.online {
        let name = short_device_name(snapshot, &destination.id);
        return Some(format!(
            "{name} is offline, and your server doesn't keep anything for it. Open Plop on it, then send this."
        ));
    }
    None
}

/// What will happen because a device or this PC is offline. None when it goes out at once, or
/// not at all.
pub fn delay(destination: &Device, snapshot: &Snapshot) -> Option<String> {
    if snapshot.sending.needs_online {
        return None;
    }
    if snapshot.connection != Connection::Online {
        return Some("This PC is offline. What you send goes out once it's connected.".into());
    }
    offline_words(destination, snapshot)
}

/// What the default device being offline means for what's sent.
pub fn offline_words(device: &Device, snapshot: &Snapshot) -> Option<String> {
    if device.online {
        return None;
    }
    let name = short_device_name(snapshot, &device.id);
    if snapshot.sending.needs_online {
        return Some(format!(
            "{name} is offline, and your server doesn't keep anything for it. You can't send to it until it's back."
        ));
    }
    Some(match device.push {
        true => format!("{name} is asleep. It gets a notification when you send something."),
        false => format!("{name} is offline. What you send waits for it on the server."),
    })
}

impl Plop {
    /// Changes a draft and saves it soon.
    pub fn draft(&mut self, place: Place, cx: &mut Context<Self>, change: impl FnOnce(&mut Draft)) {
        let composing = self.outbox.at_mut(place);
        change(&mut composing.draft);
        composing.problem = None;
        self.save_drafts_soon(cx);
        cx.notify();
    }

    fn save_drafts_soon(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.outbox.will_save, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = this.update(cx, |this, _| {
                if this.outbox.will_save {
                    this.save_drafts();
                }
            });
        })
        .detach();
    }

    pub fn save_drafts(&mut self) {
        self.outbox.will_save = false;
        if self.is_demo {
            return;
        }
        if let Err(e) = self.outbox.drafts().save(&self.profile.data) {
            tracing::warn!(err = %e, "the drafts couldn't be saved");
        }
    }

    /// Keeps the drafts and pasted pictures in step with the account and its transfers.
    pub fn look_after_drafts(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let went = self.outbox.follow(&snapshot.account);
        let known = |id: &Id| snapshot.transfers.iter().any(|t| t.id == *id);
        self.outbox.accepted.retain(|id, _| !known(id));
        if !self.is_demo && self.outbox.page.adding + self.outbox.quick.adding == 0 {
            let needed = self.outbox.needed(snapshot);
            if self.pictures_needed.as_ref() != Some(&needed) {
                drafts::clear_pictures(&self.profile.pasted(), &needed);
                self.pictures_needed = Some(needed);
            }
        }
        if went {
            self.save_drafts();
        }
    }

    /// Asks which files to add.
    pub fn choose_files(&mut self, place: Place, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(files))) = chosen.await {
                let _ = this.update(cx, |this, cx| this.add_files(place, files, cx));
            }
        })
        .detach();
    }

    /// Adds chosen, dropped or pasted files.
    pub fn add_files(&mut self, place: Place, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.add(place, cx, move || Ok(drafts::look(files)));
    }

    /// Takes files and pictures from the clipboard. False when the text box should take it.
    pub fn paste(&mut self, place: Place, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        match drafts::pasted(item) {
            Pasted::Text => return false,
            Pasted::Files(files) => self.add_files(place, files, cx),
            Pasted::Picture(picture) => {
                let folder = self.profile.pasted();
                self.add(place, cx, move || {
                    let path = drafts::keep_picture(&folder, &picture, &ZonedDateTime::now())?;
                    Ok(drafts::look(vec![path]))
                });
            }
        }
        true
    }

    fn add(
        &mut self,
        place: Place,
        cx: &mut Context<Self>,
        find: impl FnOnce() -> std::io::Result<Vec<Attached>> + Send + 'static,
    ) {
        let composing = self.outbox.at_mut(place);
        if composing.is_sending {
            return;
        }
        composing.adding += 1;
        composing.problem = None;
        let finding = cx.background_executor().spawn(async move { find() });
        cx.spawn(async move |this, cx| {
            let found = finding.await;
            let _ = this.update(cx, |this, cx| {
                let composing = this.outbox.at_mut(place);
                composing.adding = composing.adding.saturating_sub(1);
                composing.problem = match found {
                    Ok(files) => composing.draft.attach(files),
                    Err(e) => {
                        tracing::warn!(err = %e, "a pasted picture couldn't be kept");
                        Some(
                            "The picture couldn't be pasted. Save it as a file, then add that."
                                .into(),
                        )
                    }
                };
                this.save_drafts_soon(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Looks at the files again, which may have changed since they were added.
    pub fn look_at_files(&mut self, place: Place, cx: &mut Context<Self>) {
        let files = &self.outbox.at(place).draft.files;
        if files.is_empty() || self.is_demo {
            return;
        }
        let paths = files.iter().map(|f| f.path.clone()).collect();
        let looking = cx
            .background_executor()
            .spawn(async move { drafts::look(paths) });
        cx.spawn(async move |this, cx| {
            let found = looking.await;
            let _ = this.update(cx, |this, cx| this.found(place, found, cx));
        })
        .detach();
    }

    fn found(&mut self, place: Place, files: Vec<Attached>, cx: &mut Context<Self>) {
        let mut found: HashMap<PathBuf, Found> =
            files.into_iter().map(|f| (f.path, f.found)).collect();
        for file in &mut self.outbox.at_mut(place).draft.files {
            if let Some(found) = found.remove(&file.path) {
                file.found = found;
            }
        }
        cx.notify();
    }

    fn cannot_send(&mut self, place: Place, why: String, cx: &mut Context<Self>) {
        self.tell_if_unseen(place, &why);
        let composing = self.outbox.at_mut(place);
        composing.is_sending = false;
        composing.problem = Some(why);
        cx.notify();
    }

    /// Whoever closed the window right after sending would never learn that it didn't work.
    fn tell_if_unseen(&mut self, place: Place, why: &str) {
        let is_seen = match place {
            Place::Page => self.has_window() && self.page == Page::Send,
            Place::Quick => self.quick.is_some() || self.opening_quick,
        };
        if !is_seen {
            self.show(notices::not_sent(place, why));
        }
    }

    /// Hands a draft to the engine. It stays until the engine has recorded the transfer.
    pub fn send_draft(&mut self, place: Place, cx: &mut Context<Self>) {
        let composing = self.outbox.at(place);
        if composing.is_sending || composing.adding > 0 {
            return;
        }
        if composing.draft.is_empty() {
            let why = "Write something or add a file first.";
            return self.cannot_send(place, why.into(), cx);
        }
        let paths: Vec<PathBuf> = match self.is_demo {
            true => vec![],
            false => composing
                .draft
                .files
                .iter()
                .map(|f| f.path.clone())
                .collect(),
        };
        let composing = self.outbox.at_mut(place);
        composing.is_sending = true;
        composing.problem = None;
        let looking = cx
            .background_executor()
            .spawn(async move { drafts::look(paths) });
        cx.spawn(async move |this, cx| {
            let found = looking.await;
            let answer = this.update(cx, |this, cx| {
                this.found(place, found, cx);
                this.hand_over(place, cx)
            });
            let Ok(Some(answer)) = answer else {
                return;
            };
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| match answer {
                Ok(reply) => this.accepted(place, &reply, cx),
                Err(problem) => {
                    tracing::warn!(why = ?problem.kind, "a draft couldn't be sent");
                    this.cannot_send(place, problem_words(&problem), cx);
                    this.look_at_files(place, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn hand_over(&mut self, place: Place, cx: &mut Context<Self>) -> Option<crate::engine::Answer> {
        let draft = self.outbox.at(place).draft.clone();
        let snapshot = self.snapshot.as_ref()?;
        let why = match destination(&draft, snapshot) {
            _ if self.outbox.at(place).draft.is_empty() => None,
            Some(to) => match obstacle(&draft, snapshot) {
                None => {
                    return Some(self.run(Command::Send {
                        to: to.id,
                        text: Some(draft.text).filter(|text| !text.trim().is_empty()),
                        tags: draft.tags,
                        files: draft.files.into_iter().map(|f| f.path).collect(),
                    }));
                }
                why => why,
            },
            None => Some(
                obstacle(&draft, snapshot).unwrap_or_else(|| "Choose a device to send to.".into()),
            ),
        };
        // The obstacle itself is shown all the time.
        let is_shown = why == obstacle(&draft, snapshot);
        if let Some(why) = &why {
            self.tell_if_unseen(place, why);
        }
        let composing = self.outbox.at_mut(place);
        composing.is_sending = false;
        composing.problem = why.filter(|_| !is_shown);
        cx.notify();
        None
    }

    fn accepted(&mut self, place: Place, reply: &Reply, cx: &mut Context<Self>) {
        let composing = std::mem::take(self.outbox.at_mut(place));
        if let Reply::Sending(id) = reply {
            let files = composing.draft.files.into_iter().map(|f| f.path);
            self.outbox.accepted.insert(*id, files.collect());
        }
        // Were Plop to end now, the draft must not come back and be sent twice.
        self.save_drafts();
        self.look_after_drafts();
        match place {
            Place::Page if self.page == Page::Send => self.go_to(Page::Sent, cx),
            Place::Page => {}
            Place::Quick => self.close_quick_send(cx),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use plop_core::{Direction, SignedIn, TransferState};

    use super::*;
    use crate::present::tests::{arrived, device, id, ready};

    fn file(name: &str, size: u64) -> Attached {
        Attached {
            path: format!(r"C:\{name}").into(),
            found: Found::File { size },
        }
    }

    fn draft(files: Vec<Attached>) -> Draft {
        Draft {
            files,
            ..Draft::default()
        }
    }

    #[test]
    fn a_draft_goes_to_the_chosen_device_or_the_default_one() {
        let mut s = ready();
        let mut draft = draft(vec![]);
        let to = |draft: &Draft, s: &Snapshot| destination(draft, s).map(|d| d.id);
        assert_eq!(to(&draft, &s), Some(id(2)), "the only other device");
        s.devices.push(device(3, "Laptop"));
        assert_eq!(to(&draft, &s), None, "the person has to choose");
        s.sending.default_destination = Some(id(3));
        assert_eq!(to(&draft, &s), Some(id(3)));
        draft.to = Some(id(2));
        assert_eq!(to(&draft, &s), Some(id(2)));
        assert_eq!(obstacle(&draft, &s), None);
        // The chosen one was removed meanwhile. Nothing goes anywhere else by itself.
        s.devices.remove(1);
        assert_eq!(to(&draft, &s), None);
        assert!(obstacle(&draft, &s).unwrap().contains("Choose another one"));
    }

    #[test]
    fn what_is_too_large_is_told_before_sending() {
        let mut s = ready();
        s.devices[1].max_file_bytes = Some(5 << 20);
        let fits = draft(vec![file("a.jpg", 5 << 20), file("b.jpg", 1)]);
        assert_eq!(obstacle(&fits, &s), None);
        let large = draft(vec![file("a.jpg", 1), file("film.mp4", (5 << 20) + 1)]);
        assert_eq!(
            obstacle(&large, &s).unwrap(),
            "film.mp4 is too large. iPhone takes files up to 5.0 MB."
        );
        s.sending.most_bytes = Some(5 << 20);
        let words = obstacle(&fits, &s).unwrap();
        assert!(words.contains("your account allows 5.0 MB"), "{words}");

        let mut long = draft(vec![]);
        long.text = "a".repeat(limits::MAX_TEXT + 1);
        assert!(obstacle(&long, &s).unwrap().contains("too long"));
    }

    #[test]
    fn an_offline_device_is_waited_for_or_said_to_be_out_of_reach() {
        let mut s = ready();
        let draft = draft(vec![]);
        let words = |s: &Snapshot| {
            let device = destination(&draft, s).unwrap();
            (obstacle(&draft, s), delay(device, s))
        };
        assert_eq!(words(&s), (None, None));
        s.devices[1].online = false;
        let (None, Some(delay)) = words(&s) else {
            panic!("it waits");
        };
        assert!(delay.contains("waits for it on the server"), "{delay}");
        s.devices[1].push = true;
        assert!(words(&s).1.unwrap().contains("asleep"));
        s.sending.needs_online = true;
        let (Some(why), None) = words(&s) else {
            panic!("it can't be sent");
        };
        assert!(why.contains("doesn't keep anything"), "{why}");
        s.devices[1].online = true;
        assert_eq!(words(&s), (None, None));
        s.connection = Connection::Connecting;
        assert!(words(&s).0.unwrap().starts_with("This PC is offline"));
        s.sending.needs_online = false;
        assert!(words(&s).1.unwrap().starts_with("This PC is offline"));
    }

    #[test]
    fn a_file_that_is_gone_is_named() {
        let mut gone = file("notes.txt", 1);
        gone.found = Found::Gone;
        let words = obstacle(&draft(vec![file("a", 1), gone]), &ready()).unwrap();
        assert!(words.starts_with("notes.txt isn't there"), "{words}");
    }

    #[test]
    fn drafts_go_with_the_account() {
        let signed_in = |account| {
            Account::Ready(SignedIn {
                account: id(account),
                server: String::new(),
                username: String::new(),
                device: id(1),
                device_name: String::new(),
            })
        };
        let signed_out = |why| Account::SignedOut { why };
        let written = |then: &[Account]| {
            let mut outbox = Outbox::default();
            assert!(!outbox.follow(&signed_in(1)));
            outbox.quick.draft.text = "hi".into();
            for account in then {
                outbox.follow(account);
            }
            outbox.has_draft()
        };
        assert!(written(&[signed_in(1)]));
        assert!(written(&[
            signed_out(Some(SignedOut::Expired)),
            signed_in(1)
        ]));
        assert!(!written(&[
            signed_out(Some(SignedOut::Expired)),
            signed_in(2)
        ]));
        assert!(!written(&[signed_out(None)]));
        assert!(!written(&[signed_out(Some(SignedOut::Removed))]));
    }

    #[test]
    fn a_pasted_picture_is_needed_until_its_transfer_ended() {
        let mut outbox = Outbox::default();
        let mut s = ready();
        let picture = file("pasted.png", 1);
        let is_needed = |outbox: &Outbox, s: &Snapshot| outbox.needed(s).contains(&picture.path);
        outbox.page.draft.files = vec![picture.clone()];
        assert!(is_needed(&outbox, &s));
        // Handed over, but not in the list yet.
        outbox.page.draft.files.clear();
        outbox.accepted.insert(id(1), vec![picture.path.clone()]);
        assert!(is_needed(&outbox, &s));
        outbox.accepted.clear();
        let mut transfer = arrived(1, None, &["pasted.png"]);
        transfer.direction = Direction::Outgoing;
        transfer.files[0].path = Some(picture.path.clone());
        transfer.state = TransferState::Sent;
        s.transfers = vec![transfer];
        assert!(is_needed(&outbox, &s));
        s.transfers[0].state = TransferState::Delivered;
        assert!(!is_needed(&outbox, &s));
    }
}
