//! Writing and sending: what happens to the drafts, and whether one can be sent.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{ClipboardItem, Context, PathPromptOptions};
use jiff::{Timestamp, ZonedDateTime};
use plop_core::{
    Account, Command, Connection, Device, Direction, Id, Passage, Reply, SignedOut, Snapshot,
    Transfer, TransferState, allowance, limits,
};

use crate::app::{Page, Plop};
use crate::drafts::{self, Attached, Draft, Drafts, Found, Pasted, Place};
use crate::notices;
use crate::present::{SHORT_NAME, file_name, problem_words, short_device_name};
use crate::text::{shorten, size};

/// Typing isn't saved letter by letter.
const SAVE_AFTER: Duration = Duration::from_secs(1);
/// How long to wait after saving failed.
const SAVE_AGAIN: Duration = Duration::from_secs(10);
/// How long, in seconds, a pasted picture that didn't get anywhere can still be sent again.
const PICTURES_KEPT: i64 = 30 * 24 * 3600;

/// A draft while it's written.
#[derive(Default)]
pub struct Composing {
    pub draft: Draft,
    /// Why something the person just did didn't work.
    pub problem: Option<String>,
    /// How many groups of files are being looked at.
    pub adding: usize,
    pub is_sending: bool,
    /// Files added while the draft is being sent, which are for the next one.
    later: Vec<Attached>,
}

impl Composing {
    /// Ends sending, whichever way, and adds the files that waited for that.
    fn stop_sending(&mut self) {
        self.is_sending = false;
        self.problem = self.draft.attach(std::mem::take(&mut self.later));
    }
}

#[derive(Default)]
pub struct Outbox {
    account: Option<Id>,
    page: Composing,
    quick: Composing,
    /// Files of transfers the engine accepted but hasn't shown yet.
    accepted: HashMap<Id, Vec<PathBuf>>,
    /// The pasted pictures that are still there.
    pub pictures: HashSet<PathBuf>,
    /// The files that were needed when the others were removed.
    needed_before: Option<HashSet<PathBuf>>,
    is_unsaved: bool,
    /// Something is already on its way to save them.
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

    /// Saves the drafts. False if that failed.
    pub fn save(&mut self, folder: &Path) -> bool {
        let saved = self.drafts().save(folder);
        if let Err(e) = &saved
            && !self.is_unsaved
        {
            tracing::warn!(err = %e, "the drafts couldn't be saved");
        }
        self.is_unsaved = saved.is_err();
        !self.is_unsaved
    }

    /// The files a pasted picture could still be needed as: written but not sent, on their way, or
    /// not delivered, since those can be sent again for a while.
    fn needed(&self, snapshot: &Snapshot, now: i64) -> HashSet<PathBuf> {
        let composing = [&self.page, &self.quick];
        let written = composing
            .into_iter()
            .flat_map(|c| c.draft.files.iter().chain(&c.later))
            .map(|f| &f.path);
        let accepted = self.accepted.values().flatten();

        fn paths(t: &Transfer) -> impl Iterator<Item = PathBuf> {
            t.files.iter().filter_map(|f| f.path.clone())
        }
        let outgoing = || {
            let all = snapshot.transfers.iter();
            all.filter(|t| t.direction == Direction::Outgoing)
        };
        let delivered: HashSet<PathBuf> = outgoing()
            .filter(|t| t.state == TransferState::Delivered)
            .flat_map(paths)
            .collect();
        let is_recent = |t: &&Transfer| t.finished_at.is_some_and(|at| now - at < PICTURES_KEPT);
        let lost = outgoing().filter(is_recent).flat_map(paths);
        let lost = lost.filter(|path| !delivered.contains(path));
        let under_way = outgoing().filter(|t| !t.state.is_finished());

        written
            .chain(accepted)
            .cloned()
            .chain(under_way.flat_map(paths))
            .chain(lost)
            .collect()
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
    if let Passage::TooLarge(most) = snapshot.passage(draft.sizes(), destination) {
        return Some(format!(
            "That's too much for one send: your account allows {}. Send it in parts.",
            allowance(most)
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

/// What will happen because of its size, or because a device or this PC is offline. None when it goes
/// out at once, or not at all.
pub fn delay(draft: &Draft, destination: &Device, snapshot: &Snapshot) -> Option<String> {
    if snapshot.sending.needs_online {
        return None;
    }
    if snapshot.passage(draft.sizes(), Some(destination)) == Passage::OnlyDirect {
        let most = snapshot.sending.most_bytes.unwrap_or_default();
        return Some(format!(
            "Your server can keep {}. This is larger, so it goes straight to {}, once both devices are connected.",
            allowance(most),
            short_device_name(snapshot, &destination.id)
        ));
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
        if self.is_demo {
            return;
        }
        self.outbox.is_unsaved = true;
        self.keep_saving(SAVE_AFTER, cx);
    }

    /// Saves the drafts after a while, and again until it works.
    fn keep_saving(&mut self, first: Duration, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.outbox.will_save, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let mut wait = first;
            loop {
                cx.background_executor().timer(wait).await;
                let is_done = this.update(cx, |this, _| {
                    let outbox = &mut this.outbox;
                    let is_done = !outbox.is_unsaved || outbox.save(&this.profile.data);
                    outbox.will_save = !is_done;
                    is_done
                });
                if is_done.unwrap_or(true) {
                    break;
                }
                wait = SAVE_AGAIN;
            }
        })
        .detach();
    }

    pub fn save_drafts(&mut self, cx: &mut Context<Self>) {
        if !self.is_demo && !self.outbox.save(&self.profile.data) {
            self.keep_saving(SAVE_AGAIN, cx);
        }
    }

    /// Keeps the drafts and pasted pictures in step with the account and its transfers.
    pub fn look_after_drafts(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let went = self.outbox.follow(&snapshot.account);
        let known = |id: &Id| snapshot.transfers.iter().any(|t| t.id == *id);
        self.outbox.accepted.retain(|id, _| !known(id));
        if !self.is_demo && self.outbox.page.adding + self.outbox.quick.adding == 0 {
            let needed = self.outbox.needed(snapshot, Timestamp::now().as_second());
            if self.outbox.needed_before.as_ref() != Some(&needed) {
                self.outbox.pictures = drafts::clear_pictures(&self.profile.pasted(), &needed);
                self.outbox.needed_before = Some(needed);
            }
        }
        if went {
            self.save_drafts(cx);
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
        composing.adding += 1;
        composing.problem = None;
        let finding = cx.background_executor().spawn(async move { find() });
        cx.spawn(async move |this, cx| {
            let found = finding.await;
            let _ = this.update(cx, |this, cx| {
                // Taken out again before anything else changes, a picture would stay otherwise.
                this.outbox.needed_before = None;
                let composing = this.outbox.at_mut(place);
                composing.adding = composing.adding.saturating_sub(1);
                composing.problem = match found {
                    Ok(files) if composing.is_sending => {
                        composing.later.extend(files);
                        None
                    }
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
        composing.stop_sending();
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
        composing.stop_sending();
        if !is_shown {
            composing.problem = why;
        }
        cx.notify();
        None
    }

    fn accepted(&mut self, place: Place, reply: &Reply, cx: &mut Context<Self>) {
        let composing = self.outbox.at_mut(place);
        let sent = std::mem::take(&mut composing.draft);
        composing.stop_sending();
        let has_more = composing.adding > 0 || !composing.draft.is_empty();
        if let Reply::Sending(id) = reply {
            let files = sent.files.into_iter().map(|f| f.path);
            self.outbox.accepted.insert(*id, files.collect());
        }
        // Were Plop to end now, the draft must not come back and be sent twice.
        self.save_drafts(cx);
        self.look_after_drafts(cx);
        self.withdraw(notices::not_sent_place(place));
        match place {
            // The next draft has begun already.
            _ if has_more => {}
            Place::Page if self.page == Page::Send => self.go_to(Page::Sent, cx),
            Place::Page => {}
            Place::Quick => self.close_quick_send(cx),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt as _;

    use gpui::{Image, ImageFormat, TestAppContext};
    use plop_core::SignedIn;

    use super::*;
    use crate::app::tests::{Trial, everything};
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
        assert!(words.contains("your account allows 5 MB"), "{words}");

        // It may still go directly, if both devices take that.
        s.devices[1].max_file_bytes = None;
        s.sending.most_bytes = Some(1000 << 20);
        s.sending.most_directly = Some(10 << 30);
        let film = |gigabytes: u64| draft(vec![file("film.mp4", gigabytes << 30)]);
        let words = |draft: &Draft, s: &Snapshot| {
            let device = destination(draft, s).unwrap();
            (obstacle(draft, s), delay(draft, device, s))
        };
        let refused = |most: &str| {
            let words = "That's too much for one send: your account allows";
            Some(format!("{words} {most}. Send it in parts."))
        };
        assert_eq!(words(&film(2), &s).0, refused("1000 MB"));
        s.devices[1].direct = true;
        for online in [true, false] {
            s.devices[1].online = online;
            let straight = "Your server can keep 1000 MB. This is larger, so it goes straight to iPhone, once both devices are connected.";
            assert_eq!(words(&film(2), &s), (None, Some(straight.into())));
        }
        assert_eq!(words(&film(11), &s).0, refused("10 GB"));
        s.settings.direct = false;
        assert_eq!(words(&film(2), &s).0, refused("1000 MB"));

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
            (obstacle(&draft, s), delay(&draft, device, s))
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
    fn a_pasted_picture_is_needed_until_it_is_delivered_or_old() {
        let mut outbox = Outbox::default();
        let mut s = ready();
        let picture = file("pasted.png", 1);
        let is_needed_at =
            |outbox: &Outbox, s: &Snapshot, now| outbox.needed(s, now).contains(&picture.path);
        let is_needed = |outbox: &Outbox, s: &Snapshot| is_needed_at(outbox, s, 0);
        outbox.page.draft.files = vec![picture.clone()];
        assert!(is_needed(&outbox, &s));
        // Handed over, but not in the list yet.
        outbox.page.draft.files.clear();
        assert!(!is_needed(&outbox, &s));
        outbox.accepted.insert(id(1), vec![picture.path.clone()]);
        assert!(is_needed(&outbox, &s));
        outbox.accepted.clear();
        let mut transfer = arrived(1, None, &["pasted.png"]);
        transfer.direction = Direction::Outgoing;
        transfer.files[0].path = Some(picture.path.clone());
        transfer.state = TransferState::Sent;
        transfer.finished_at = None;
        s.transfers = vec![transfer.clone()];
        assert!(is_needed(&outbox, &s));
        s.transfers[0].finished_at = Some(1000);
        s.transfers[0].state = TransferState::Delivered;
        assert!(!is_needed(&outbox, &s));
        for lost in [
            TransferState::Failed,
            TransferState::Expired,
            TransferState::Declined,
            TransferState::Canceled,
        ] {
            s.transfers[0].state = lost;
            assert!(is_needed_at(&outbox, &s, 1000 + PICTURES_KEPT - 1));
            assert!(!is_needed_at(&outbox, &s, 1000 + PICTURES_KEPT));
        }
        // Sent again, it's needed until that one is delivered.
        transfer.id = id(2);
        s.transfers.push(transfer);
        assert!(is_needed(&outbox, &s));
        s.transfers[1].state = TransferState::Delivered;
        s.transfers[1].finished_at = Some(2000);
        assert!(!is_needed(&outbox, &s));
    }

    impl Trial {
        fn file(&self, name: &str) -> PathBuf {
            let path = self.folder.join(name);
            std::fs::write(&path, name).unwrap();
            path
        }

        fn draft(&self, place: Place, cx: &mut TestAppContext, change: impl FnOnce(&mut Draft)) {
            self.plop
                .update(cx, |plop, cx| plop.draft(place, cx, change));
        }

        fn add(&self, place: Place, file: &Path, cx: &mut TestAppContext) {
            let files = vec![file.to_owned()];
            self.plop
                .update(cx, |plop, cx| plop.add_files(place, files, cx));
            cx.run_until_parked();
        }

        /// Pastes a picture and answers where it's kept.
        fn paste(&self, cx: &mut TestAppContext) -> PathBuf {
            self.plop.update(cx, |plop, cx| {
                assert!(plop.paste(Place::Page, &picture(), cx));
            });
            cx.run_until_parked();
            self.plop.update(cx, |plop, _| {
                let files = &plop.outbox.at(Place::Page).draft.files;
                files.last().unwrap().path.clone()
            })
        }

        fn send(&self, place: Place, cx: &mut TestAppContext) {
            self.plop.update(cx, |plop, cx| plop.send_draft(place, cx));
            cx.run_until_parked();
        }

        fn show_transfers(&self, transfers: Vec<Transfer>, cx: &mut TestAppContext) {
            self.tell.unbounded_send(everything(transfers)).unwrap();
            cx.run_until_parked();
        }

        fn files_at(&self, place: Place, cx: &mut TestAppContext) -> Vec<String> {
            self.plop.update(cx, |plop, _| {
                let files = &plop.outbox.at(place).draft.files;
                files.iter().map(|f| file_name(&f.path)).collect()
            })
        }

        /// What the notifications about unsent drafts said.
        fn told(&self, cx: &mut TestAppContext) -> Vec<String> {
            let shown = self
                .plop
                .update(cx, |plop, _| std::mem::take(&mut plop.shown));
            let not_sent = shown.into_iter().filter(|t| t.tag.starts_with("not-sent"));
            not_sent.map(|t| t.body).collect()
        }

        fn saved(&self) -> Drafts {
            Drafts::load(&self.folder.join("data"))
        }
    }

    fn picture() -> ClipboardItem {
        ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, b"png".to_vec()))
    }

    fn outgoing(n: u8, state: TransferState, file: &Path) -> Transfer {
        let mut transfer = arrived(n, None, &["pasted.png"]);
        transfer.direction = Direction::Outgoing;
        transfer.files[0].path = Some(file.to_owned());
        transfer.state = state;
        let now = Timestamp::now().as_second();
        transfer.finished_at = state.is_finished().then_some(now);
        transfer
    }

    #[gpui::test]
    fn a_draft_is_gone_from_the_disk_once_it_is_sent(cx: &mut TestAppContext) {
        let trial = Trial::new("saved", cx);
        trial.draft(Place::Page, cx, |draft| draft.text = "hi".into());
        cx.executor().advance_clock(SAVE_AFTER);
        cx.run_until_parked();
        assert_eq!(trial.saved().page.text, "hi");
        trial.send(Place::Page, cx);
        assert_eq!(trial.engine.sent.borrow().len(), 1);
        assert_eq!(trial.saved(), Drafts::default());
    }

    #[gpui::test]
    fn saving_that_failed_is_tried_until_it_works(cx: &mut TestAppContext) {
        let trial = Trial::new("save-again", cx);
        trial.draft(Place::Page, cx, |draft| draft.text = "hi".into());
        cx.executor().advance_clock(SAVE_AFTER);
        cx.run_until_parked();
        // Another program reads the file and lets nobody change it.
        let open = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(trial.folder.join("data").join("drafts.json"))
            .unwrap();
        trial.send(Place::Page, cx);
        for _ in 0..3 {
            assert_eq!(trial.saved().page.text, "hi");
            cx.executor().advance_clock(SAVE_AGAIN);
            cx.run_until_parked();
        }
        drop(open);
        cx.executor().advance_clock(SAVE_AGAIN);
        cx.run_until_parked();
        assert_eq!(trial.saved(), Drafts::default());
    }

    #[gpui::test]
    fn a_pasted_picture_stays_until_it_is_delivered(cx: &mut TestAppContext) {
        let trial = Trial::new("pictures-kept", cx);
        let picture = trial.paste(cx);
        trial.send(Place::Page, cx);
        assert!(trial.files_at(Place::Page, cx).is_empty());
        // The engine took it, but its list doesn't have it yet.
        trial.show_transfers(vec![], cx);
        assert!(picture.exists());
        let sending = |state| outgoing(50, state, &picture);
        trial.show_transfers(vec![sending(TransferState::Sending)], cx);
        assert!(picture.exists());
        trial.show_transfers(vec![sending(TransferState::Failed)], cx);
        assert!(picture.exists());
        trial.plop.update(cx, |plop, _| {
            assert!(plop.outbox.pictures.contains(&picture));
        });
        let again = outgoing(51, TransferState::Delivered, &picture);
        trial.show_transfers(vec![sending(TransferState::Failed), again], cx);
        assert!(!picture.exists());
    }

    #[gpui::test]
    fn a_picture_that_is_just_being_pasted_is_not_removed(cx: &mut TestAppContext) {
        let trial = Trial::new("pictures-added", cx);
        let first = trial.paste(cx);
        trial.show_transfers(vec![], cx);
        let next = first.with_file_name("next.png");
        trial.plop.update(cx, |plop, cx| {
            plop.draft(Place::Page, cx, |draft| draft.files.clear());
            assert!(plop.paste(Place::Page, &picture(), cx));
            // It's on the disk, but the draft doesn't have it yet.
            std::fs::write(&next, "png").unwrap();
            plop.look_after_drafts(cx);
            assert!(next.exists());
        });
        cx.run_until_parked();
        // Nothing has it once that's done.
        trial.show_transfers(vec![], cx);
        assert!(!next.exists());
        // Taken out at once, a picture goes too.
        trial.draft(Place::Page, cx, |draft| draft.files.clear());
        trial.show_transfers(vec![], cx);
        let last = trial.paste(cx);
        trial.draft(Place::Page, cx, |draft| draft.files.clear());
        trial.show_transfers(vec![], cx);
        assert!(!last.exists());
    }

    #[gpui::test]
    fn files_are_checked_once_more_before_they_are_sent(cx: &mut TestAppContext) {
        let trial = Trial::new("last-check", cx);
        let file = trial.file("notes.txt");
        trial.add(Place::Quick, &file, cx);
        std::fs::remove_file(&file).unwrap();
        // Quick Send was closed right after sending, so nobody sees what it says.
        trial.send(Place::Quick, cx);
        assert!(trial.engine.sent.borrow().is_empty());
        let told = trial.told(cx);
        assert_eq!(told.len(), 1);
        assert!(told[0].starts_with("notes.txt isn't there"), "{told:?}");
        assert_eq!(trial.files_at(Place::Quick, cx), ["notes.txt"]);

        trial.file("notes.txt");
        trial.send(Place::Quick, cx);
        assert_eq!(trial.engine.sent.borrow().len(), 1);
        assert!(trial.told(cx).is_empty());
    }

    #[gpui::test]
    fn a_refusal_is_told_by_a_notification_only_when_nobody_sees_it(cx: &mut TestAppContext) {
        let trial = Trial::new("refused", cx);
        trial.engine.refuses.set(true);
        trial.draft(Place::Quick, cx, |draft| draft.text = "hi".into());
        trial.draft(Place::Page, cx, |draft| draft.text = "hi".into());
        trial.send(Place::Quick, cx);
        let told = trial.told(cx);
        assert_eq!(told.len(), 1);
        assert!(told[0].ends_with("It's still in Quick Send."), "{told:?}");
        trial.send(Place::Page, cx);
        assert_eq!(trial.told(cx).len(), 1);

        trial.show_windows(cx);
        trial.plop.update(cx, |plop, _| plop.page = Page::Send);
        trial.send(Place::Quick, cx);
        trial.send(Place::Page, cx);
        assert!(trial.told(cx).is_empty());
        // Another page doesn't show it.
        trial
            .plop
            .update(cx, |plop, cx| plop.go_to(Page::Settings, cx));
        trial.send(Place::Page, cx);
        assert_eq!(trial.told(cx).len(), 1);
    }

    #[gpui::test]
    fn files_added_while_sending_are_for_the_next_draft(cx: &mut TestAppContext) {
        let trial = Trial::new("later", cx);
        let (first, second) = (trial.file("first.txt"), trial.file("second.txt"));
        for refuses in [true, false] {
            trial.engine.refuses.set(refuses);
            trial.engine.is_slow.set(true);
            trial.draft(Place::Page, cx, |draft| draft.files.clear());
            trial.add(Place::Page, &first, cx);
            trial.plop.update(cx, |plop, _| plop.page = Page::Send);
            trial.send(Place::Page, cx);
            trial.add(Place::Page, &second, cx);
            assert_eq!(trial.files_at(Place::Page, cx), ["first.txt"]);
            trial.engine.let_through();
            cx.run_until_parked();
            let left: &[&str] = match refuses {
                true => &["first.txt", "second.txt"],
                false => &["second.txt"],
            };
            assert_eq!(trial.files_at(Place::Page, cx), left);
        }
        // What's left would be out of sight on another page.
        trial
            .plop
            .update(cx, |plop, _| assert_eq!(plop.page, Page::Send));
    }
}
