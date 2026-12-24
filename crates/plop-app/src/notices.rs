//! What notifications say, what their buttons do, and how many arrivals become one.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use plop_core::{Device, Direction, Id, Notice, Snapshot, Transfer};
use plop_os::toast::Toast;

use crate::alarms::Alarm;
use crate::drafts::Place;
use crate::present::{
    Part, are_photos, copy_words, device_name, failure_words, files_words, unsent_words,
};
use crate::text::{count, links_within, plain, shorten, show};

/// Arrivals closer together than this share one notification.
const TOGETHER: Duration = Duration::from_secs(4);
/// How much of a message a notification shows.
const PREVIEW: usize = 200;
/// Names come from other devices and may be long. Windows refuses notifications that are too big.
const LONGEST_TITLE: usize = 120;
const LONGEST_BODY: usize = 500;
/// Windows shows about four lines of 50 characters. A link is offered only if it's surely seen
/// whole, so it has to end within these lines of this many characters.
const SEEN: (usize, usize) = (4, 40);

// Groups of notifications that are withdrawn together.
const NEWS: &str = "news";
const ALARMS: &str = "alarms";
/// Devices that wait for approval.
pub const WAITING: &str = "waiting";

/// What a click on a notification or one of its buttons does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    /// Shows what arrived.
    Received,
    /// Shows what this PC sent.
    Sent,
    /// Shows the page for sending.
    Send,
    QuickSend,
    /// Shows the devices, where a waiting one can be approved.
    Devices,
    Settings,
    Copy(Id, Part),
    OpenLink(Id),
    OpenFolder(Id),
    /// Opens the folder that holds everything received.
    OpenReceiveFolder,
    /// Shows one thing that arrived, or that was sent.
    Show(Direction, Id),
}

impl Click {
    pub fn encode(&self) -> String {
        match self {
            Self::Received => "received".into(),
            Self::Sent => "sent".into(),
            Self::Send => "send".into(),
            Self::QuickSend => "quick-send".into(),
            Self::Devices => "devices".into(),
            Self::Settings => "settings".into(),
            Self::Copy(id, Part::Text) => format!("copy {id}"),
            Self::Copy(id, Part::Photos) => format!("photos {id}"),
            Self::OpenLink(id) => format!("link {id}"),
            Self::OpenFolder(id) => format!("folder {id}"),
            Self::OpenReceiveFolder => "received-files".into(),
            Self::Show(Direction::Incoming, id) => format!("show {id}"),
            Self::Show(Direction::Outgoing, id) => format!("show-sent {id}"),
        }
    }

    /// Reads what Windows hands back. Anything else shows what arrived.
    pub fn decode(sent: &str) -> Self {
        let (what, id) = sent.split_once(' ').unwrap_or((sent, ""));
        match (what, id.parse().ok()) {
            ("sent", _) => Self::Sent,
            ("send", _) => Self::Send,
            ("quick-send", _) => Self::QuickSend,
            ("devices", _) => Self::Devices,
            ("settings", _) => Self::Settings,
            ("copy", Some(id)) => Self::Copy(id, Part::Text),
            ("photos", Some(id)) => Self::Copy(id, Part::Photos),
            ("link", Some(id)) => Self::OpenLink(id),
            ("folder", Some(id)) => Self::OpenFolder(id),
            ("received-files", _) => Self::OpenReceiveFolder,
            ("show", Some(id)) => Self::Show(Direction::Incoming, id),
            ("show-sent", Some(id)) => Self::Show(Direction::Outgoing, id),
            _ => Self::Received,
        }
    }
}

fn toast(
    group: &'static str,
    tag: String,
    title: String,
    body: String,
    click: Click,
    buttons: &[(&str, Click)],
) -> Toast {
    Toast {
        group,
        tag,
        title: shorten(&title, LONGEST_TITLE),
        body: shorten(&body, LONGEST_BODY),
        click: click.encode(),
        buttons: buttons
            .iter()
            .map(|(label, click)| ((*label).to_owned(), click.encode()))
            .collect(),
        silent: false,
    }
}

/// Tags are at most 64 characters; this one is 22.
pub fn tag(id: &Id) -> String {
    id.to_string()
}

/// The notification for something that isn't an arrival. None for what only the window shows.
pub fn announce(notice: &Notice, snapshot: &Snapshot) -> Option<Toast> {
    let review = [("Review", Click::Devices)];
    let about = |group, id: &Id, title: String, body: String| {
        Some(toast(group, tag(id), title, body, Click::Devices, &review))
    };
    match notice {
        Notice::DeviceWaiting { device, name } => about(
            WAITING,
            device,
            format!("{} wants to join", plain(name)),
            "Approve it only if you're adding this device now.".into(),
        ),
        Notice::DeviceAdded { device, name, by } => about(
            NEWS,
            device,
            format!("{} was added", plain(name)),
            format!(
                "{} approved it. If that wasn't you, remove both.",
                device_name(snapshot, by)
            ),
        ),
        Notice::DeviceLost { device, name, by } => about(
            NEWS,
            device,
            format!("{} was removed", plain(name)),
            match by {
                Some(by) => format!("{} removed it.", device_name(snapshot, by)),
                None => "The device that approved it was removed.".into(),
            },
        ),
        Notice::PasswordChanged { name, .. } => Some(toast(
            NEWS,
            "password".into(),
            "Your password was changed".into(),
            match name {
                Some(name) => format!(
                    "{} changed it. If that wasn't you, remove that device and set a new password.",
                    plain(name)
                ),
                None => "It was set with a reset code. If that wasn't you, set a new one.".into(),
            },
            Click::Settings,
            &[("Open settings", Click::Settings)],
        )),
        Notice::Received { .. }
        | Notice::Delivered { .. }
        | Notice::Failed { .. }
        | Notice::Paired { .. }
        | Notice::ComparisonEnded { .. }
        | Notice::TagNotRenamed { .. }
        | Notice::TagsFull { .. } => None,
    }
}

/// The devices whose approval was decided, here or on another device.
pub fn no_longer_waiting(before: &[Device], after: &[Device]) -> Vec<Id> {
    let waiting = |devices: &[Device]| -> HashSet<Id> {
        let waiting = devices.iter().filter(|d| d.waiting);
        waiting.map(|d| d.id).collect()
    };
    let still = waiting(after);
    let mut decided = waiting(before);
    decided.retain(|id| !still.contains(id));
    decided.into_iter().collect()
}

/// Something that keeps things from arriving.
pub fn alarm(alarm: &Alarm) -> Toast {
    let label = if alarm.click == Click::Settings {
        "Open settings"
    } else {
        "Open Plop"
    };
    toast(
        ALARMS,
        alarm.kind.tag().into(),
        alarm.title.into(),
        alarm.body.clone(),
        alarm.click,
        &[(label, alarm.click)],
    )
}

/// Where an alarm's notification is, to withdraw it.
pub fn alarm_place(kind: crate::alarms::Kind) -> (&'static str, &'static str) {
    (ALARMS, kind.tag())
}

/// Said when a draft couldn't be sent and nobody was looking any more.
pub fn not_sent(place: Place, why: &str) -> Toast {
    let (group, tag) = not_sent_place(place);
    let (where_it_is, click) = match place {
        Place::Page => ("on the Send page", Click::Send),
        Place::Quick => ("in Quick Send", Click::QuickSend),
    };
    toast(
        group,
        tag.into(),
        "Something wasn't sent".into(),
        format!("{why} It's still {where_it_is}."),
        click,
        &[("Show", click)],
    )
}

/// Where that notification is, to withdraw it.
pub fn not_sent_place(place: Place) -> (&'static str, &'static str) {
    match place {
        Place::Page => (NEWS, "not-sent-page"),
        Place::Quick => (NEWS, "not-sent-quick"),
    }
}

/// Transfers that ended without arriving, all of one direction in one notification.
pub fn lost(direction: Direction, transfers: &[Transfer]) -> Option<Toast> {
    let of_direction = transfers.iter().filter(|t| t.direction == direction);
    let transfers: Vec<&Transfer> = of_direction.collect();
    let first = transfers.first()?;
    let click = match (&transfers[..], direction) {
        ([one], _) => Click::Show(direction, one.id),
        (_, Direction::Incoming) => Click::Received,
        (_, Direction::Outgoing) => Click::Sent,
    };
    if direction == Direction::Outgoing {
        let (title, body) = match transfers.len() {
            1 => (
                format!("Something didn't get to {}", plain(&first.peer_name)),
                unsent_words(first, true),
            ),
            many => (
                format!("{many} things you sent didn't arrive"),
                "Open Plop to see which ones.".to_owned(),
            ),
        };
        return Some(toast(
            NEWS,
            tag(&first.id),
            title,
            body,
            click,
            &[("Show", click)],
        ));
    }
    let from = plain(&first.peer_name);
    let (title, body) = match transfers.len() {
        1 => (
            format!("Something from {from} didn't arrive"),
            failure_words(first.reason.as_deref()),
        ),
        many => (
            format!("{many} things didn't arrive"),
            "Open Plop to see which ones, then send them again.".to_owned(),
        ),
    };
    Some(toast(
        NEWS,
        tag(&first.id),
        title,
        body,
        click,
        &[("Show", click)],
    ))
}

/// Said when Plop crashed again and again and stays closed. The click starts it.
pub fn stays_closed() -> Toast {
    toast(
        ALARMS,
        "crashed".into(),
        "Plop stopped working".into(),
        "It crashed several times, so it stays closed and nothing arrives. Open it to try again."
            .into(),
        Click::Received,
        &[("Open Plop", Click::Received)],
    )
}

/// The link a notification for this transfer opens, if it has one.
pub fn link(transfer: &Transfer) -> Option<String> {
    let mut shown = links_within(transfer.text.as_deref()?, SEEN.0, SEEN.1);
    shown.pop().filter(|_| shown.is_empty())
}

/// The arrivals that share a notification.
#[derive(Default)]
pub struct Arrivals {
    waiting: Vec<Transfer>,
    last: Option<Instant>,
}

impl Arrivals {
    pub fn add(&mut self, transfer: Transfer, now: Instant) {
        if self.last.is_none_or(|last| now - last > TOGETHER) {
            self.waiting.clear();
        }
        self.last = Some(now);
        self.waiting.retain(|known| known.id != transfer.id);
        self.waiting.push(transfer);
    }

    pub fn ids(&self) -> Vec<Id> {
        self.waiting.iter().map(|transfer| transfer.id).collect()
    }

    /// The notification for them. It replaces the one from before the last arrival.
    pub fn toast(&self) -> Option<Toast> {
        match &self.waiting[..] {
            [] => None,
            [one] => Some(single(one)),
            [first, ..] => Some(together(tag(&first.id), &self.waiting)),
        }
    }
}

fn single(transfer: &Transfer) -> Toast {
    let from = plain(&transfer.peer_name);
    let id = transfer.id;
    let text = transfer.text.as_deref().map(str::trim).unwrap_or_default();

    if transfer.files.is_empty() {
        let link = link(transfer);
        let is_link = link.as_deref() == Some(text);
        let title = format!("{} from {from}", if is_link { "Link" } else { "Message" });
        let mut buttons = vec![("Copy", Click::Copy(id, Part::Text))];
        if link.is_some() {
            buttons.push(("Open link", Click::OpenLink(id)));
        }
        return toast(
            NEWS,
            tag(&id),
            title,
            preview(text),
            Click::Show(Direction::Incoming, id),
            &buttons,
        );
    }
    let names: Vec<String> = transfer.files.iter().map(|f| plain(&f.name)).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut buttons = Vec::new();
    let mut body = shorten(&names.join(", "), PREVIEW);
    if are_photos(&transfer.files) {
        let words = copy_words(Part::Photos, names.len(), text.is_empty());
        buttons.push((words, Click::Copy(id, Part::Photos)));
    }
    if !text.is_empty() {
        buttons.push(("Copy text", Click::Copy(id, Part::Text)));
        body = format!("{}\n{body}", preview(text));
    }
    buttons.push(("Show in folder", Click::OpenFolder(id)));
    toast(
        NEWS,
        tag(&id),
        format!("{} from {from}", files_words(&refs)),
        body,
        Click::Show(Direction::Incoming, id),
        &buttons,
    )
}

fn preview(text: &str) -> String {
    shorten(&show(text, PREVIEW, 2 * PREVIEW).text, PREVIEW)
}

fn together(tag: String, transfers: &[Transfer]) -> Toast {
    let mut from: Vec<String> = Vec::new();
    for transfer in transfers {
        let name = plain(&transfer.peer_name);
        if !from.contains(&name) {
            from.push(name);
        }
    }
    let sender = match &from[..] {
        [one] => one.clone(),
        many => count(many.len(), "device", "devices"),
    };
    let files: Vec<String> = transfers
        .iter()
        .flat_map(|t| &t.files)
        .map(|f| plain(&f.name))
        .collect();
    let messages = transfers.iter().filter(|t| t.files.is_empty()).count();
    let mut parts = Vec::new();
    if !files.is_empty() {
        let names: Vec<&str> = files.iter().map(String::as_str).collect();
        parts.push(files_words(&names));
    }
    if messages > 0 {
        parts.push(count(messages, "message", "messages"));
    }
    let buttons = if files.is_empty() {
        vec![("Show", Click::Received)]
    } else {
        vec![
            ("Show", Click::Received),
            ("Open folder", Click::OpenReceiveFolder),
        ]
    };
    toast(
        NEWS,
        tag,
        format!("{} from {sender}", parts.join(" and ")),
        shorten(&files.join(", "), PREVIEW),
        Click::Received,
        &buttons,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alarms;
    use crate::present::tests::{arrived, device, id, ready};

    fn labels(toast: &Toast) -> Vec<&str> {
        toast
            .buttons
            .iter()
            .map(|(label, _)| label.as_str())
            .collect()
    }

    #[test]
    fn clicks_survive_the_way_through_windows() {
        for click in [
            Click::Received,
            Click::Devices,
            Click::Settings,
            Click::Sent,
            Click::Send,
            Click::QuickSend,
            Click::Copy(id(1), Part::Text),
            Click::Copy(id(1), Part::Photos),
            Click::OpenLink(id(2)),
            Click::OpenFolder(id(3)),
            Click::Show(Direction::Incoming, id(4)),
            Click::Show(Direction::Outgoing, id(5)),
            Click::OpenReceiveFolder,
        ] {
            assert_eq!(Click::decode(&click.encode()), click);
        }
        for odd in ["", "copy", "copy x", "run calc.exe"] {
            assert_eq!(Click::decode(odd), Click::Received);
        }
    }

    #[test]
    fn buttons_fit_what_arrived() {
        let message = single(&arrived(1, Some("Milk and eggs"), &[]));
        assert_eq!(message.title, "Message from iPhone");
        assert_eq!(message.body, "Milk and eggs");
        assert_eq!(labels(&message), ["Copy"]);

        let link = single(&arrived(1, Some("https://a.example"), &[]));
        assert_eq!(link.title, "Link from iPhone");
        assert_eq!(labels(&link), ["Copy", "Open link"]);

        let two = single(&arrived(
            1,
            Some("https://a.example https://b.example"),
            &[],
        ));
        assert_eq!(labels(&two), ["Copy"]);

        let files = single(&arrived(1, None, &["a.jpg", "b.pdf"]));
        assert_eq!(files.title, "2 files from iPhone");
        assert_eq!(files.body, "a.jpg, b.pdf");
        assert_eq!(labels(&files), ["Show in folder"]);

        let both = single(&arrived(1, Some("Us"), &["a.jpg"]));
        assert_eq!(both.title, "1 photo from iPhone");
        assert_eq!(labels(&both), ["Copy photo", "Copy text", "Show in folder"]);

        let photo = single(&arrived(1, None, &["a.HEIC"]));
        assert_eq!(labels(&photo), ["Copy", "Show in folder"]);
        let photos = single(&arrived(1, Some("Us"), &["a.jpg", "b.png"]));
        assert_eq!(
            labels(&photos),
            ["Copy photos", "Copy text", "Show in folder"]
        );
    }

    #[test]
    fn a_link_is_offered_only_where_it_can_be_seen() {
        let offers_link = |text: &str| {
            let message = arrived(1, Some(text), &[]);
            let shown = single(&message);
            assert_eq!(link(&message).is_some(), labels(&shown).len() == 2);
            link(&message)
        };
        let long = "a word or two ".repeat(11);
        assert_eq!(offers_link(&format!("{long}https://a.example")), None);
        for end in ["\n", "\r", "\r\n", "\u{85}", "\u{2028}", "\u{2029}"] {
            let after = |lines| offers_link(&format!(".{}https://a.example", end.repeat(lines)));
            assert!(after(3).is_some(), "{end:?}");
            assert!(after(4).is_none(), "{end:?}");
        }
        // Lines that wrap count as often as they do.
        let wrapped = "a word and another\n".repeat(2) + &"x".repeat(41);
        assert_eq!(offers_link(&format!("{wrapped}\nhttps://a.example")), None);
        let wide = "\u{1F986}".repeat(75);
        assert_eq!(offers_link(&format!("{wide} https://a.example")), None);
        let endless = format!("https://a.example/{}", "x".repeat(200));
        assert_eq!(offers_link(&endless), None);
        assert_eq!(offers_link("https://a.example@evil.example"), None);
        // The one that's seen is the one that's opened.
        let two = format!("https://a.example {long} https://b.example");
        assert_eq!(offers_link(&two).as_deref(), Some("https://a.example"));
        let turned = arrived(1, Some("https://a.example/\u{202e}gpj.exe"), &[]);
        assert_eq!(link(&turned), Some(single(&turned).body));
    }

    #[test]
    fn a_device_waits_until_someone_decided() {
        let mut before = vec![device(1, "Desk"), device(3, "Pixel"), device(4, "Tablet")];
        before[1].waiting = true;
        before[2].waiting = true;
        assert!(no_longer_waiting(&before, &before).is_empty());
        let mut added = before.clone();
        added[1].waiting = false;
        assert_eq!(no_longer_waiting(&before, &added), [id(3)]);
        assert_eq!(no_longer_waiting(&before, &before[..2]), [id(4)]);

        let snapshot = ready();
        let (device, name) = (id(3), "Pixel".to_owned());
        let waiting = Notice::DeviceWaiting {
            device,
            name: name.clone(),
        };
        let added = Notice::DeviceAdded {
            device,
            name,
            by: id(2),
        };
        // Taking back that it waits leaves the news that it was added.
        assert_eq!(announce(&waiting, &snapshot).unwrap().group, WAITING);
        assert_ne!(announce(&added, &snapshot).unwrap().group, WAITING);
    }

    #[test]
    fn what_did_not_arrive_is_told_together() {
        let mut one = arrived(1, None, &["a.jpg"]);
        one.reason = Some("digest_mismatch".into());
        let lost = |transfers: &[Transfer]| lost(Direction::Incoming, transfers);
        let shown = lost(std::slice::from_ref(&one)).unwrap();
        assert_eq!(shown.title, "Something from iPhone didn't arrive");
        assert!(shown.body.contains("damaged"));
        assert_eq!(
            lost(&[one.clone(), one]).unwrap().title,
            "2 things didn't arrive"
        );
        assert_eq!(lost(&[]), None);
    }

    #[test]
    fn what_was_not_sent_is_told_apart_from_what_did_not_arrive() {
        let mut unsent = arrived(1, None, &["a.jpg"]);
        unsent.direction = Direction::Outgoing;
        unsent.state = plop_core::TransferState::Expired;
        let both = [unsent.clone(), arrived(2, None, &["b.jpg"])];
        let shown = lost(Direction::Outgoing, &both).unwrap();
        assert_eq!(shown.title, "Something didn't get to iPhone");
        assert_eq!(
            shown.body,
            "iPhone didn't pick it up in time. Send it again."
        );
        let its_own = Click::Show(Direction::Outgoing, unsent.id);
        assert_eq!(Click::decode(&shown.click), its_own);
        let arrived = lost(Direction::Incoming, &both).unwrap();
        assert_ne!((arrived.tag, arrived.click), (shown.tag, shown.click));
        let two = lost(Direction::Outgoing, &[unsent.clone(), unsent]).unwrap();
        assert_eq!(two.title, "2 things you sent didn't arrive");
    }

    #[test]
    fn even_the_biggest_notification_is_far_below_what_windows_takes() {
        // A name can be about this long before the server refuses it, and each `"` needs six
        // characters.
        for filler in ["\"", "\u{1F986}", "W"] {
            let endless = filler.repeat(5_000);
            let mut transfer = arrived(1, Some(&endless), &["a", "b", "c"]);
            transfer.peer_name = endless.clone();
            for file in &mut transfer.files {
                file.name = endless.clone();
            }
            let mut other = transfer.clone();
            other.id = id(2);
            let mut snapshot = ready();
            snapshot.devices[1].name = endless.clone();
            let mut toasts = vec![single(&transfer)];
            toasts.push(together("t".into(), &[transfer.clone(), other]));
            transfer.files.clear();
            toasts.push(single(&transfer));
            toasts.extend(lost(Direction::Incoming, std::slice::from_ref(&transfer)));
            transfer.direction = Direction::Outgoing;
            transfer.reason = Some("destination_offline".into());
            toasts.extend(lost(Direction::Outgoing, &[transfer]));
            toasts.extend(announce(
                &Notice::DeviceAdded {
                    device: id(3),
                    name: endless.clone(),
                    by: id(2),
                },
                &snapshot,
            ));
            let alarms = alarms::current(None, Some(&endless), true);
            toasts.push(alarm(&alarms[0]));
            for toast in toasts {
                let size = toast.xml().encode_utf16().count();
                assert!(size < 6_000, "{size}");
                assert!(!toast.title.is_empty() && toast.tag.len() <= 64);
            }
        }
    }

    #[test]
    fn an_alarm_leads_to_where_it_is_solved() {
        let mut snapshot = ready();
        snapshot.connection = plop_core::Connection::TooOld;
        let alarms = alarms::current(Some(&snapshot), None, true);
        let shown = alarm(&alarms[0]);
        assert_eq!(shown.title, "Plop needs an update");
        assert_eq!(Click::decode(&shown.click), Click::Settings);
        assert_eq!(labels(&shown), ["Open settings"]);
    }

    #[test]
    fn many_at_once_become_one() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut arrivals = Arrivals::default();
        assert_eq!(arrivals.toast(), None);
        arrivals.add(arrived(1, None, &["a.jpg"]), start);
        let first = arrivals.toast().unwrap();
        arrivals.add(arrived(2, None, &["b.jpg", "c.jpg"]), after(3));
        arrivals.add(arrived(3, Some("hi"), &[]), after(6));
        let all = arrivals.toast().unwrap();
        assert_eq!(all.title, "3 photos and 1 message from iPhone");
        assert_eq!(all.tag, first.tag);
        assert_eq!(labels(&all), ["Show", "Open folder"]);

        arrivals.add(arrived(4, Some("later"), &[]), after(60));
        assert_eq!(arrivals.toast().unwrap().title, "Message from iPhone");
    }

    #[test]
    fn announces_what_matters_for_the_account() {
        let snapshot = ready();
        let waiting = Notice::DeviceWaiting {
            device: id(3),
            name: "Pixel".into(),
        };
        let shown = announce(&waiting, &snapshot).unwrap();
        assert_eq!(shown.title, "Pixel wants to join");
        assert_eq!(labels(&shown), ["Review"]);

        let added = Notice::DeviceAdded {
            device: id(3),
            name: "Pixel".into(),
            by: id(2),
        };
        assert!(
            announce(&added, &snapshot)
                .unwrap()
                .body
                .starts_with("iPhone approved it.")
        );
        let password = Notice::PasswordChanged {
            by: Some(id(2)),
            name: Some("iPhone".into()),
            at: 1,
        };
        assert!(
            announce(&password, &snapshot)
                .unwrap()
                .body
                .starts_with("iPhone changed it.")
        );
        assert_eq!(
            announce(&Notice::Failed { transfer: id(1) }, &snapshot),
            None
        );
    }
}
