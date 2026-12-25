//! The commands. Data goes to stdout, everything said about it to stderr.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use plop_core::{
    Account, Command, Connection, Device, Engine, Event, Events, Id, Item, Notice, Private, Query,
    Reply, Snapshot, Tag, TagChange, Transfer, TransferState,
};

use crate::Args;

const MOST_LISTED: usize = 50;
/// When nothing more is expected of the server.
const QUIET: Duration = Duration::from_secs(1);

pub const HELP: &str = "\
Runs Plop's engine from a terminal, for development only.

Usage: plop-dev [--profile <name>] [--server <address>] <command>

Signing in (each asks for the secrets it needs)
  register <username> --invite <code>   Make an account with this as its first device
  login <username>                      Sign in, then wait to be approved if that's needed
  reset <username>                      Set a new password with the operator's code
  join                                  Join with the link from another device's QR code
  join-code <code>                      Join with a short code, then compare a number
  wait                                  Go on waiting to be approved
  password                              Change the account's password
  logout                                Sign out, keeping this device's keys
  leave                                 Leave the account and erase the keys
  forget                                Remove everything this profile stored

Devices
  status                                Show the account and the connection
  devices                               List the devices
  invite                                Show a link and a short code, and wait for a device
  approve [device]                      Compare a number with a waiting device
  reject <device>                       Turn a waiting device away
  rename <device> <name>                Give a device another name
  revoke <device> [--keep-received]     Remove a device, and those it brought. Phones and
                                        browsers erase what they received, or keep it

Transfers
  send <device> [--text <text>] [file…] Send, and wait until it's delivered
  receive                               Receive until Ctrl+C
  transfers                             List the transfers

Library
  library [word…]                       List what was sent and received, or what has these words
  tags                                  List the account's tags
  tag <item> <name>                     Put a tag on an item, making it if it's new
  untag <item> <name>                   Take a tag off an item
  rename-tag <name> <new name>          Give a tag another name
  merge-tags <name> <into>              Turn a tag into another one, on every device
  delete-tag <name>                     Take a tag off everything, on every device

Flags
  -p, --profile <name>    Which device of this PC to be; \"desk\" if left out
  -s, --server <address>  The server, for the commands that sign in
  -y, --yes               Answer yes to every question
  -v, --verbose           Show the engine's log

A device is given by its name or its short code, such as \"1D73 1D05\".";

pub async fn run(engine: &Engine, command: &str, args: &Args, name: &str) -> Result<(), String> {
    let mut plop = Plop {
        engine,
        events: engine.events(),
        yes: args.yes,
    };
    let word = |form: &str| {
        let word = args.words.get(1).cloned();
        word.ok_or(format!("Usage: plop-dev {form}"))
    };
    let device_name = name.to_owned();
    match command {
        "register" => {
            let form = "register <username> --invite <code>";
            let invite = args
                .invite
                .as_deref()
                .ok_or(format!("Usage: plop-dev {form}"))?;
            plop.run(Command::Register {
                server: args.server()?,
                invite: invite.into(),
                username: word(form)?,
                password: ask("Password")?,
                device_name,
            })
            .await?;
            plop.become_trusted().await
        }
        "login" => {
            plop.run(Command::SignIn {
                server: args.server()?,
                username: word("login <username>")?,
                password: ask("Password")?,
                device_name,
            })
            .await?;
            plop.become_trusted().await
        }
        "reset" => {
            plop.run(Command::ResetPassword {
                server: args.server()?,
                username: word("reset <username>")?,
                code: ask("Reset code")?,
                password: ask("New password")?,
                device_name,
            })
            .await?;
            plop.become_trusted().await
        }
        "join" => {
            let link = ask("Link")?;
            plop.run(Command::JoinLink { link, device_name }).await?;
            plop.become_trusted().await
        }
        "join-code" => {
            plop.run(Command::JoinCode {
                server: args.server()?,
                code: word("join-code <code>")?.as_str().into(),
                device_name,
            })
            .await?;
            plop.become_trusted().await
        }
        "wait" => plop.become_trusted().await,
        "password" => {
            let password = ask("New password")?;
            plop.run(Command::ChangePassword { password }).await?;
            done("The password is changed.")
        }
        "logout" => {
            plop.run(Command::SignOut).await?;
            done("Signed out.")
        }
        "leave" => plop.leave().await,
        "status" => plop.status().await,
        "devices" => plop.devices().await,
        "invite" => plop.invite().await,
        "approve" => plop.approve(args.words.get(1)).await,
        "reject" => {
            let now = plop.connect().await?;
            let device = find(&now.devices, &word("reject <device>")?)?.id;
            plop.run(Command::Reject { device }).await?;
            done("Turned away.")
        }
        "rename" => {
            let form = "rename <device> <name>";
            let now = plop.connect().await?;
            let device = find(&now.devices, &word(form)?)?.id;
            let name = args.words.get(2).cloned();
            let name = name.ok_or(format!("Usage: plop-dev {form}"))?;
            plop.run(Command::Rename { device, name }).await?;
            done("Renamed.")
        }
        "revoke" => {
            let device = word("revoke <device> [--keep-received]")?;
            plop.revoke(&device, args.keep_received).await
        }
        "send" => {
            let to = word("send <device> [--text <text>] [file…]")?;
            let files = args.words[2..].iter().map(PathBuf::from).collect();
            plop.send(&to, args.text.clone(), files).await
        }
        "receive" => plop.receive().await,
        "transfers" => {
            for transfer in &engine.snapshot().transfers {
                println!("{}", describe(transfer));
            }
            Ok(())
        }
        "library" => plop.library(args.words[1..].join(" ")).await,
        "tags" | "tag" | "untag" | "rename-tag" | "merge-tags" | "delete-tag" => {
            plop.connect().await?;
            // The account's list comes a moment after the connection.
            plop.until_quiet().await;
            plop.tags(command, &args.words[1..]).await?;
            plop.until_quiet().await;
            Ok(())
        }
        other => Err(format!(
            "There's no command \"{other}\". See plop-dev help."
        )),
    }
}

struct Plop<'a> {
    engine: &'a Engine,
    events: Events,
    yes: bool,
}

impl Plop<'_> {
    async fn run(&self, command: Command) -> Result<Reply, String> {
        self.engine.run(command).await.map_err(|e| e.message)
    }

    /// Follows events until `look` finds what it's after in one, or in the snapshot it leads to.
    async fn follow<T>(&mut self, mut look: impl FnMut(&Event, &Snapshot) -> Option<T>) -> T {
        let mut snapshot = self.engine.snapshot();
        loop {
            let event = self.events.next().await.expect("the engine is running");
            snapshot.apply(&event);
            if let Some(found) = look(&event, &snapshot) {
                return found;
            }
        }
    }

    /// Waits until the device list is the server's, which then shows this device online.
    async fn connect(&mut self) -> Result<Snapshot, String> {
        self.follow(|_, now| match (&now.account, &now.connection) {
            (Account::SignedOut { why }, _) => Some(Err(match why {
                Some(why) => format!("This profile is signed out ({why:?}). Sign in again."),
                None => "This profile isn't signed in.".to_owned(),
            })),
            (_, Connection::Online) if now.devices.iter().any(|d| d.this_device && d.online) => {
                Some(Ok(now.clone()))
            }
            (_, Connection::Retrying { why, .. }) => {
                eprintln!("! {why}");
                None
            }
            (_, Connection::TooOld) => Some(Err("The server needs a newer Plop.".into())),
            _ => None,
        })
        .await
    }

    async fn become_trusted(&mut self) -> Result<(), String> {
        // What came before signing in would say that it's still signed out.
        self.events = self.engine.events();
        if matches!(self.engine.snapshot().account, Account::Waiting(_)) {
            eprintln!("? Waiting to be approved: use \"approve\" on one of the account's devices.");
        }
        loop {
            let compared = self
                .follow(|event, now| match (&now.account, event) {
                    (Account::Ready(_), _) => Some(Ok(None)),
                    (Account::SignedOut { why }, _) => {
                        Some(Err(format!("It wasn't approved ({why:?}).")))
                    }
                    (_, Event::Notice(notice)) => {
                        eprintln!("! {}", tell(notice, now));
                        None
                    }
                    (_, Event::Comparison(Some(c))) if !c.confirmed => {
                        c.number.clone().map(|number| Ok(Some(number)))
                    }
                    _ => None,
                })
                .await?;
            match compared {
                Some(number) => self.compare_with(&number).await?,
                None => return done("This device is part of the account."),
            }
        }
    }

    /// Asks whether both devices show the same number.
    async fn compare_with(&self, number: &str) -> Result<(), String> {
        println!("{number}");
        let matches = self.confirm("Does the other device show the same number?")?;
        let answer = if matches {
            Command::NumbersMatch
        } else {
            Command::NumbersDiffer
        };
        self.run(answer).await?;
        Ok(())
    }

    fn confirm(&self, question: &str) -> Result<bool, String> {
        if self.yes {
            return Ok(true);
        }
        let answer = ask(&format!("{question} (y/N)"))?;
        Ok(answer.0.eq_ignore_ascii_case("y") || answer.0.eq_ignore_ascii_case("yes"))
    }

    async fn status(&mut self) -> Result<(), String> {
        let now = self.connect().await?;
        if let Account::Waiting(me) | Account::Ready(me) = &now.account {
            println!("Server:   {}", me.server);
            println!("Account:  {} ({})", me.username, me.account);
            println!("Device:   {} ({})", me.device_name, me.device.short());
        }
        println!("Files:    {}", now.settings.receive_folder.display());
        Ok(())
    }

    async fn devices(&mut self) -> Result<(), String> {
        let now = self.connect().await?;
        for device in &now.devices {
            let mut notes = vec![];
            let mut note = |is: bool, text| notes.extend(is.then_some(text));
            note(device.this_device, "this device");
            note(device.online, "online");
            note(device.waiting, "waiting to be approved");
            note(!device.trusted && !device.waiting, "not trusted");
            note(device.keys_refused, "its keys changed without its word");
            println!(
                "{}  {}  {}",
                device.id.short(),
                device.name,
                notes.join(", ")
            );
        }
        eprintln!("{} devices.", now.devices.len());
        Ok(())
    }

    async fn invite(&mut self) -> Result<(), String> {
        self.connect().await?;
        self.run(Command::Invite).await?;
        let invite = self.engine.snapshot().invite;
        let invite = invite.ok_or("The code is gone already.")?;
        println!("Link:  {}", invite.link.0);
        println!("Code:  {}", invite.code.0);
        eprintln!(
            "? Waiting for a device until {}.",
            local_time(invite.expires_at)
        );
        let joined = self
            .follow(|event, now| match event {
                Event::Notice(Notice::Paired { name, .. }) => Some(name.clone()),
                Event::Notice(notice) => {
                    eprintln!("! {}", tell(notice, now));
                    None
                }
                _ => None,
            })
            .await;
        done(&format!("\"{joined}\" is part of the account."))
    }

    async fn approve(&mut self, which: Option<&String>) -> Result<(), String> {
        let now = self.connect().await?;
        let waiting: Vec<Device> = now.devices.into_iter().filter(|d| d.waiting).collect();
        let device = match which {
            Some(which) => find(&waiting, which)?,
            None => waiting.first().ok_or("No device is waiting.")?,
        };
        let id = device.id;
        eprintln!(
            "? Comparing a number with \"{}\" ({}).",
            device.name,
            id.short()
        );
        self.run(Command::Compare { device: id }).await?;
        let number = self
            .follow(|event, now| match event {
                Event::Comparison(Some(c)) => c.number.clone().map(Ok),
                Event::Notice(notice @ Notice::ComparisonEnded { .. }) => {
                    Some(Err(tell(notice, now)))
                }
                _ => None,
            })
            .await?;
        self.compare_with(&number).await?;
        let ended = self
            .follow(|event, now| match event {
                Event::Notice(Notice::Paired { name, .. }) => Some(Ok(name.clone())),
                Event::Notice(notice @ Notice::ComparisonEnded { .. }) => {
                    Some(Err(tell(notice, now)))
                }
                Event::Comparison(None) if !now.devices.iter().any(|d| d.id == id) => {
                    Some(Err("The device is gone.".into()))
                }
                _ => None,
            })
            .await?;
        done(&format!("\"{ended}\" is part of the account."))
    }

    async fn revoke(&mut self, which: &str, keep_received: bool) -> Result<(), String> {
        let now = self.connect().await?;
        let device = find(&now.devices, which)?.id;
        let plan = self.run(Command::PlanRevoke { device }).await?;
        let Reply::WouldLose(lost) = plan else {
            return Err("The engine gave no plan.".into());
        };
        let (mut keep, mut remove) = (vec![], vec![]);
        for other in lost {
            let question = format!(
                "It approved \"{}\" ({}). Keep that one?",
                other.name,
                other.id.short()
            );
            let list = if self.confirm(&question)? {
                &mut keep
            } else {
                &mut remove
            };
            list.push(other.id);
        }
        if !self.confirm(&format!("Remove \"{which}\" for good?"))? {
            return Err("Nothing was removed.".into());
        }
        let revoke = Command::Revoke {
            device,
            keep,
            remove,
            keep_received,
        };
        self.run(revoke).await?;
        done("Removed.")
    }

    async fn leave(&mut self) -> Result<(), String> {
        self.connect().await?;
        if let Reply::WouldLose(lost) = self.run(Command::PlanLeave).await? {
            for other in &lost {
                eprintln!("! \"{}\" would lose touch with another device.", other.name);
            }
        }
        if !self.confirm("Leave the account and erase this device's keys?")? {
            return Err("Nothing changed.".into());
        }
        self.run(Command::Leave).await?;
        done("This device left the account.")
    }

    async fn send(
        &mut self,
        to: &str,
        text: Option<String>,
        files: Vec<PathBuf>,
    ) -> Result<(), String> {
        let now = self.connect().await?;
        let send = Command::Send {
            to: find(&now.devices, to)?.id,
            text,
            tags: vec![],
            files,
        };
        let Reply::Sending(mut id) = self.run(send).await? else {
            return Err("The engine didn't take it.".into());
        };
        let mut shown = None;
        let ended = self
            .follow(|event, now| {
                if let Event::Replaced { old, new } = event
                    && *old == id
                {
                    id = new.id;
                }
                let transfer = now.transfers.iter().find(|t| t.id == id)?;
                say_progress(transfer, &mut shown);
                transfer.state.is_finished().then(|| transfer.clone())
            })
            .await;
        println!("{}", describe(&ended));
        match ended.state {
            TransferState::Delivered => Ok(()),
            _ => Err("It wasn't delivered.".into()),
        }
    }

    async fn library(&self, text: String) -> Result<(), String> {
        let query = Query {
            text,
            ..Query::default()
        };
        let engine = self.engine;
        let tags = engine.tags().await.map_err(|e| e.message)?;
        let count = engine.library_count(query.clone()).await;
        let count = count.map_err(|e| e.message)?;
        let page = engine.library(query, None, MOST_LISTED).await;
        for item in &page.map_err(|e| e.message)?.items {
            println!("{}", describe_item(item, &tags));
        }
        eprintln!("{count} items.");
        Ok(())
    }

    async fn tags(&self, command: &str, words: &[String]) -> Result<(), String> {
        let tags = self.engine.tags().await.map_err(|e| e.message)?;
        let find = |name: &String| {
            let found = tags.iter().find(|tag| tag.name == *name);
            let found = found.ok_or(format!("There's no tag \"{name}\". See plop-dev tags."));
            found.map(|tag| tag.id)
        };
        let id = |item: &String| {
            let id = item.parse::<Id>();
            id.map_err(|_| format!("\"{item}\" isn't an item. See plop-dev library."))
        };
        match (command, words) {
            ("tags", []) => {
                for tag in &tags {
                    let color = tag.color.map(|color| format!("{color:?}"));
                    let pinned = if tag.pinned { ", pinned" } else { "" };
                    let color = color.unwrap_or("no color".into());
                    println!("{}  {} items  {color}{pinned}", tag.name, tag.count);
                }
                return Ok(());
            }
            ("tag", [item, name]) => {
                let create = Command::CreateTag {
                    name: name.clone(),
                    color: None,
                };
                let items = vec![id(item)?];
                let Reply::Tag(tag) = self.run(create).await? else {
                    return Err("The engine didn't make it.".into());
                };
                let (add, remove) = (vec![tag], vec![]);
                self.run(Command::SetTags { items, add, remove }).await?;
            }
            ("untag", [item, name]) => {
                let (items, add, remove) = (vec![id(item)?], vec![], vec![find(name)?]);
                self.run(Command::SetTags { items, add, remove }).await?;
            }
            ("rename-tag", [name, new]) => {
                let (tag, change) = (find(name)?, TagChange::Name(new.clone()));
                self.run(Command::ChangeTag { tag, change }).await?;
            }
            ("merge-tags", [name, into]) => {
                let (tag, into) = (find(name)?, find(into)?);
                self.run(Command::MergeTags { tag, into }).await?;
            }
            ("delete-tag", [name]) => {
                let tag = find(name)?;
                self.run(Command::DeleteTag { tag }).await?;
            }
            _ => return Err("That isn't how it's used. See plop-dev help.".into()),
        }
        done("Done.")
    }

    /// Waits until nothing has happened for a while.
    async fn until_quiet(&mut self) {
        while let Ok(Some(event)) = tokio::time::timeout(QUIET, self.events.next()).await {
            if let Event::Notice(notice) = event {
                eprintln!("! {}", tell(&notice, &self.engine.snapshot()));
            }
        }
    }

    async fn receive(&mut self) -> Result<(), String> {
        let mut shown = None;
        eprintln!("? Receiving. Press Ctrl+C to stop.");
        let receive = self.follow(|event, now| {
            match event {
                Event::Notice(Notice::Received { transfer }) => {
                    let found = now.transfers.iter().find(|t| t.id == *transfer);
                    found.inspect(|t| println!("{}", describe(t)));
                }
                Event::Notice(notice) => eprintln!("! {}", tell(notice, now)),
                Event::Connection(Connection::Retrying { why, .. }) => eprintln!("! {why}"),
                Event::Connection(Connection::Online) => eprintln!("✓ Connected."),
                Event::Transfer(transfer) => say_progress(transfer, &mut shown),
                Event::Account(Account::SignedOut { why }) => {
                    return Some(Err(format!("Signed out ({why:?}).")));
                }
                _ => {}
            }
            None
        });
        tokio::select! {
            ended = receive => ended,
            _ = tokio::signal::ctrl_c() => Ok(()),
        }
    }
}

fn find<'a>(devices: &'a [Device], which: &str) -> Result<&'a Device, String> {
    let code = which.replace(' ', "").to_uppercase();
    let is_it = |d: &&Device| d.name == which || d.id.short().replace(' ', "") == code;
    let mut found = devices.iter().filter(is_it);
    match (found.next(), found.next()) {
        (Some(device), None) => Ok(device),
        (None, _) => Err(format!(
            "There's no device \"{which}\". See plop-dev devices."
        )),
        _ => Err(format!(
            "Several devices are called \"{which}\". Give its short code instead."
        )),
    }
}

/// Says when a transfer's state or trouble changed.
fn say_progress(transfer: &Transfer, shown: &mut Option<(Id, TransferState, bool)>) {
    let now = (transfer.id, transfer.state, transfer.trouble.is_some());
    if shown.replace(now) == Some(now) {
        return;
    }
    let done = megabytes(transfer.done_bytes);
    let total = megabytes(transfer.total_bytes);
    match &transfer.trouble {
        Some(trouble) => eprintln!("! {:?}: {trouble:?}, at {done} of {total}", transfer.state),
        None => eprintln!("  {:?}, {done} of {total}", transfer.state),
    }
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

fn describe(transfer: &Transfer) -> String {
    let mut line = format!(
        "{}  {}  {:?}  {:?}  \"{}\"  {} files, {}",
        transfer.id,
        local_time(transfer.added_at),
        transfer.direction,
        transfer.state,
        transfer.peer_name,
        transfer.files.len(),
        megabytes(transfer.total_bytes),
    );
    if let Some(reason) = &transfer.reason {
        line += &format!("  ({reason})");
    }
    if let Some(folder) = &transfer.folder {
        line += &format!("\n  {}", folder.display());
    }
    line
}

fn describe_item(item: &Item, tags: &[Tag]) -> String {
    let mut line = format!(
        "{}  {}  {:?}  \"{}\"  {:?}",
        item.id,
        local_time(item.at),
        item.state,
        item.peer_name,
        item.kinds,
    );
    for tag in tags.iter().filter(|tag| item.tags.contains(&tag.id)) {
        line += &format!("  #{}", tag.name);
    }
    if let Some(text) = &item.text {
        let start: String = text.chars().take(80).collect();
        line += &format!("\n  {}", start.replace(char::is_control, " "));
    }
    for file in &item.files {
        line += &format!("\n  {}, {}", file.name, megabytes(file.size));
    }
    line
}

fn tell(notice: &Notice, now: &Snapshot) -> String {
    let name = |id: &Id| {
        let device = now.devices.iter().find(|d| d.id == *id);
        device.map_or_else(|| id.short(), |d| format!("\"{}\"", d.name))
    };
    match notice {
        Notice::DeviceWaiting { name, .. } => format!("\"{name}\" waits to be approved."),
        Notice::DeviceAdded { name: new, by, .. } => {
            format!("{} added \"{new}\".", name(by))
        }
        Notice::DeviceLost { name, .. } => format!("\"{name}\" isn't trusted any more."),
        Notice::ComparisonEnded { why, .. } => format!("The comparison ended ({why:?})."),
        Notice::PasswordChanged { by, .. } => match by {
            Some(by) => format!("{} changed the account's password.", name(by)),
            None => "The account's password was changed.".into(),
        },
        Notice::TagNotRenamed { name, .. } => {
            format!("Another device has a tag \"{name}\" already, so nothing was renamed.")
        }
        Notice::TagsFull { name } => {
            format!("The account has no room for the tag \"{name}\", so it's only on this device.")
        }
        other => format!("{other:?}"),
    }
}

fn local_time(seconds: i64) -> String {
    let at = jiff::Timestamp::from_second(seconds).unwrap_or_default();
    let here = at.to_zoned_datetime(jiff::tz::TimeZone::system());
    here.strftime("%Y-%m-%d %H:%M").to_string()
}

fn done(what: &str) -> Result<(), String> {
    eprintln!("✓ {what}");
    Ok(())
}

/// Reads one line. Secrets come this way too, so they stay out of the shell's history.
fn ask(what: &str) -> Result<Private, String> {
    eprint!("{what}: ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    match read {
        Ok(1..) => Ok(Private(line.trim_end_matches(['\r', '\n']).to_owned())),
        _ => Err(format!("No answer to \"{what}\".")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_is_found_by_name_or_short_code() {
        let device = |name: &str| Device {
            id: Id::random(),
            name: name.into(),
            kind: "web".into(),
            platform: String::new(),
            this_device: false,
            trusted: true,
            waiting: false,
            online: false,
            push: false,
            can_receive: true,
            max_file_bytes: None,
            direct: false,
            keys_refused: false,
            approved_by: vec![],
            default_destination: None,
            last_seen_at: None,
        };
        let devices = [device("Phone"), device("Laptop"), device("Laptop")];
        assert_eq!(find(&devices, "Phone").unwrap().id, devices[0].id);
        assert!(find(&devices, "Laptop").is_err());
        assert!(find(&devices, "Tablet").is_err());
        let code = devices[2].id.short();
        for typed in [code.clone(), code.replace(' ', "").to_lowercase()] {
            assert_eq!(find(&devices, &typed).unwrap().id, devices[2].id);
        }
    }
}
