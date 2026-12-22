//! Starting with Windows, through the user's own Run key.

use std::io;
use std::path::{Path, PathBuf};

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

/// A program's entry in the Run key. An entry with its name that starts another program isn't its
/// own, and counts as none.
#[derive(Clone, Debug)]
pub struct Entry {
    name: String,
    program: PathBuf,
    run: String,
    approved: String,
}

impl Entry {
    pub fn new(name: &str, program: PathBuf) -> Self {
        Self {
            name: name.to_owned(),
            program,
            run: RUN.to_owned(),
            approved: APPROVED.to_owned(),
        }
    }

    /// An entry somewhere Windows doesn't look, for development and tests.
    pub fn pretend(name: &str, program: PathBuf, key: &str) -> Self {
        Self {
            name: name.to_owned(),
            program,
            run: format!(r"{key}\Run"),
            approved: format!(r"{key}\StartupApproved"),
        }
    }

    pub fn state(&self) -> Startup {
        if self.command().is_none() {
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

    /// Starts the program with `arguments` when this person signs in to Windows.
    pub fn turn_on(&self, arguments: &str) -> io::Result<()> {
        let command = format!("\"{}\" {arguments}", self.program.display());
        CURRENT_USER
            .create(&self.run)
            .and_then(|key| key.set_string(&self.name, &command))
            .map_err(io::Error::from)
    }

    /// The command of the entry, if there is one.
    pub fn command(&self) -> Option<String> {
        CURRENT_USER
            .open(&self.run)
            .and_then(|key| key.get_string(&self.name))
            .ok()
            .filter(|command| starts(command, &self.program))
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

/// Whether a command starts this program, with or without quotes around it.
fn starts(command: &str, program: &Path) -> bool {
    let command = command.trim().to_lowercase();
    let program = program.to_string_lossy().to_lowercase();
    match command.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next() == Some(program.as_str()),
        None => command
            .strip_prefix(program.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' ')),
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
        let entry = Entry::pretend("Plop", r"C:\Plop\Plop.exe".into(), &key);
        assert_eq!(entry.state(), Startup::Off);
        entry.turn_off().unwrap();

        entry.turn_on("--background").unwrap();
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

        // Another program with the same name keeps its entry.
        let other = Entry::pretend("Plop", r"C:\Other\Plop.exe".into(), &key);
        other.turn_on("").unwrap();
        assert_eq!(entry.state(), Startup::Off);
        entry.turn_off().unwrap();
        assert_ne!(other.state(), Startup::Off);
        CURRENT_USER.remove_tree(&key).unwrap();
    }

    #[test]
    fn an_entry_belongs_to_the_program_it_starts() {
        let program = Path::new(r"C:\Apps\Plop\Plop.exe");
        for own in [
            r#""C:\Apps\Plop\Plop.exe" --background"#,
            r#""c:\apps\plop\PLOP.EXE""#,
            r"C:\Apps\Plop\Plop.exe --background",
        ] {
            assert!(starts(own, program), "{own}");
        }
        for other in [
            r#""C:\Other\Plop.exe" --background"#,
            r"C:\Apps\Plop\Plop.exe.bat",
            r#""C:\Other\run.exe" "C:\Apps\Plop\Plop.exe""#,
            "",
        ] {
            assert!(!starts(other, program), "{other}");
        }
    }
}
