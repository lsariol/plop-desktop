//! What notifications say, what their buttons do, and how many arrivals become one.

use std::time::{Duration, Instant};

use plop_core::{Id, Notice, Snapshot, Transfer};
use plop_os::toast::Toast;

use crate::present::{device_name, files_words};
use crate::text::{count, links, plain, shorten};

/// Arrivals closer together than this share one notification.
const TOGETHER: Duration = Duration::from_secs(4);
/// How much of a message a notification shows.
const PREVIEW: usize = 200;

/// What a click on a notification or one of its buttons does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    /// Shows what arrived.
    Received,
    /// Shows the devices, where a waiting one can be approved.
    Devices,
    Settings,
    Copy(Id),
    OpenLink(Id),
    OpenFolder(Id),
    /// Opens the folder that holds everything received.
    OpenReceiveFolder,
}

impl Click {
    pub fn encode(&self) -> String {
        match self {
            Self::Received => "received".into(),
            Self::Devices => "devices".into(),
            Self::Settings => "settings".into(),
            Self::Copy(id) => format!("copy {id}"),
            Self::OpenLink(id) => format!("link {id}"),
            Self::OpenFolder(id) => format!("folder {id}"),
            Self::OpenReceiveFolder => "received-files".into(),
        }
    }

    /// Reads what Windows hands back. Anything else shows what arrived.
    pub fn decode(sent: &str) -> Self {
        let (what, id) = sent.split_once(' ').unwrap_or((sent, ""));
        match (what, id.parse().ok()) {
            ("devices", _) => Self::Devices,
            ("settings", _) => Self::Settings,
            ("copy", Some(id)) => Self::Copy(id),
            ("link", Some(id)) => Self::OpenLink(id),
            ("folder", Some(id)) => Self::OpenFolder(id),
            ("received-files", _) => Self::OpenReceiveFolder,
            _ => Self::Received,
        }
    }
}

fn toast(
    tag: String,
    title: String,
    body: String,
    click: Click,
    buttons: &[(&str, Click)],
) -> Toast {
    Toast {
        tag,
        title,
        body,
        click: click.encode(),
        buttons: buttons
            .iter()
            .map(|(label, click)| ((*label).to_owned(), click.encode()))
            .collect(),
        silent: false,
    }
}

/// Tags are at most 64 characters; this one is 22.
fn tag(id: &Id) -> String {
    id.to_string()
}

/// The notification for something that isn't an arrival. None for what only the window shows.
pub fn announce(notice: &Notice, snapshot: &Snapshot) -> Option<Toast> {
    let review = [("Review", Click::Devices)];
    let about = |id: &Id, title: String, body: String| {
        Some(toast(tag(id), title, body, Click::Devices, &review))
    };
    match notice {
        Notice::DeviceWaiting { device, name } => about(
            device,
            format!("{} wants to join", plain(name)),
            "Approve it only if you're adding this device now.".into(),
        ),
        Notice::DeviceAdded { device, name, by } => about(
            device,
            format!("{} was added", plain(name)),
            format!(
                "{} approved it. If that wasn't you, remove both.",
                device_name(snapshot, by)
            ),
        ),
        Notice::DeviceLost { device, name, by } => about(
            device,
            format!("{} was removed", plain(name)),
            match by {
                Some(by) => format!("{} removed it.", device_name(snapshot, by)),
                None => "The device that approved it was removed.".into(),
            },
        ),
        Notice::PasswordChanged { name, .. } => Some(toast(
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
        | Notice::ComparisonEnded { .. } => None,
    }
}

/// Said the first time the window is closed while Plop keeps running.
pub fn still_running() -> Toast {
    toast(
        "tray".into(),
        "Plop is still running".into(),
        "Things keep arriving. To quit, right-click Plop's icon beside the clock.".into(),
        Click::Received,
        &[("Change this", Click::Settings)],
    )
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
    let found = links(text);
    let has_link = found.len() == 1;

    if transfer.files.is_empty() {
        let is_link = has_link && found[0] == text;
        let title = format!("{} from {from}", if is_link { "Link" } else { "Message" });
        let mut buttons = vec![("Copy", Click::Copy(id))];
        if has_link {
            buttons.push(("Open link", Click::OpenLink(id)));
        }
        return toast(
            tag(&id),
            title,
            shorten(text, PREVIEW),
            Click::Received,
            &buttons,
        );
    }
    let names: Vec<String> = transfer.files.iter().map(|f| plain(&f.name)).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut buttons = vec![("Open folder", Click::OpenFolder(id))];
    let mut body = shorten(&names.join(", "), PREVIEW);
    if !text.is_empty() {
        buttons.push(("Copy text", Click::Copy(id)));
        body = format!("{}\n{body}", shorten(text, PREVIEW));
    }
    toast(
        tag(&id),
        format!("{} from {from}", files_words(&refs)),
        body,
        Click::Received,
        &buttons,
    )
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
    use crate::present::tests::{arrived, id, ready};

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
            Click::Copy(id(1)),
            Click::OpenLink(id(2)),
            Click::OpenFolder(id(3)),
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
        assert_eq!(labels(&files), ["Open folder"]);

        let both = single(&arrived(1, Some("Us"), &["a.jpg"]));
        assert_eq!(both.title, "1 photo from iPhone");
        assert_eq!(labels(&both), ["Open folder", "Copy text"]);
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
