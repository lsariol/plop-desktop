//! Starting with Windows, through the user's own Run key.

use std::io;

use windows_registry::{CURRENT_USER, Type};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Where Windows' Settings and Task Manager keep what the person turned off there.
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Startup {
    On,
    Off,
    /// There's an entry, but the person turned it off in Windows' own settings.
    TurnedOffInWindows,
}

/// A program's entry in the Run key.
#[derive(Clone, Debug)]
pub struct Entry {
    name: String,
    run: String,
    approved: String,
}

impl Entry {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            run: RUN.to_owned(),
            approved: APPROVED.to_owned(),
        }
    }

    /// An entry somewhere Windows doesn't look, for development and tests.
    pub fn pretend(name: &str, key: &str) -> Self {
        Self {
            name: name.to_owned(),
            run: format!(r"{key}\Run"),
            approved: format!(r"{key}\StartupApproved"),
        }
    }

    pub fn state(&self) -> Startup {
        let entry = CURRENT_USER
            .open(&self.run)
            .and_then(|key| key.get_string(&self.name));
        if entry.is_err() {
            return Startup::Off;
        }
        let approved = CURRENT_USER
            .open(&self.approved)
            .and_then(|key| key.get_value(&self.name));
        match approved {
            Ok(value) if is_turned_off(&value) => Startup::TurnedOffInWindows,
            _ => Startup::On,
        }
    }

    /// Starts `command` when this person signs in to Windows.
    pub fn turn_on(&self, command: &str) -> io::Result<()> {
        CURRENT_USER
            .create(&self.run)
            .and_then(|key| key.set_string(&self.name, command))
            .map_err(io::Error::from)
    }

    /// The command of the entry, if there is one.
    pub fn command(&self) -> Option<String> {
        CURRENT_USER
            .open(&self.run)
            .and_then(|key| key.get_string(&self.name))
            .ok()
    }

    /// Leaves what the person chose in Windows' settings, so it counts again if the entry returns.
    pub fn turn_off(&self) -> io::Result<()> {
        if self.command().is_none() {
            return Ok(());
        }
        CURRENT_USER
            .options()
            .read()
            .write()
            .open(&self.run)
            .and_then(|key| key.remove_value(&self.name))
            .map_err(io::Error::from)
    }
}

/// Shows the version in Windows' list of installed apps, where updates don't change it.
pub fn show_installed_version(id: &str, version: &str) -> io::Result<()> {
    CURRENT_USER
        .options()
        .write()
        .open(format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{id}"
        ))
        .and_then(|key| key.set_string("DisplayVersion", version))
        .map_err(io::Error::from)
}

/// Windows writes 12 bytes. The first is even while the entry may run, and odd when it's off.
fn is_turned_off(value: &windows_registry::Value) -> bool {
    value.ty() == Type::Bytes && value.first().is_some_and(|first| first % 2 == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_entry_and_what_the_person_chose_in_windows() {
        let key = format!(r"Software\plop-test-startup-{}", std::process::id());
        let entry = Entry::pretend("Plop", &key);
        assert_eq!(entry.state(), Startup::Off);
        entry.turn_off().unwrap();

        entry.turn_on(r#""C:\Plop\Plop.exe" --background"#).unwrap();
        assert_eq!(entry.state(), Startup::On);
        let command = entry.command();
        assert_eq!(
            command.as_deref(),
            Some(r#""C:\Plop\Plop.exe" --background"#)
        );

        let approved = CURRENT_USER
            .create(format!(r"{key}\StartupApproved"))
            .unwrap();
        let mut choice = [0; 12];
        for (first, state) in [
            (3, Startup::TurnedOffInWindows),
            (2, Startup::On),
            (7, Startup::TurnedOffInWindows),
            (6, Startup::On),
        ] {
            choice[0] = first;
            approved.set_bytes("Plop", Type::Bytes, &choice).unwrap();
            assert_eq!(entry.state(), state, "{first}");
        }

        entry.turn_off().unwrap();
        assert_eq!(entry.state(), Startup::Off);
        CURRENT_USER.remove_tree(&key).unwrap();
    }
}
