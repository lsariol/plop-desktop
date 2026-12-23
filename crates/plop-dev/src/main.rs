//! Runs Plop's engine from a terminal, for development only.
//!
//! Each profile is a device of its own, so one PC can play several. Its data is in
//! `.dev/plop-dev/<profile>` under the current folder, its keys in Credential Manager under
//! `plop-dev/<profile>`.

mod commands;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use plop_core::{Engine, Options, SecretStore, WindowsSecrets};

/// What was typed after `plop-dev`.
#[derive(Default)]
struct Args {
    profile: Option<String>,
    server: Option<String>,
    invite: Option<String>,
    text: Option<String>,
    keep_received: bool,
    yes: bool,
    verbose: bool,
    /// The command and what follows it.
    words: Vec<String>,
}

impl Args {
    fn parse(args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut parsed = Self::default();
        let mut args = args;
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or(format!("{arg} needs a value after it."));
            match arg.as_str() {
                "--profile" | "-p" => parsed.profile = Some(value()?),
                "--server" | "-s" => parsed.server = Some(value()?),
                "--invite" => parsed.invite = Some(value()?),
                "--text" | "-t" => parsed.text = Some(value()?),
                "--keep-received" => parsed.keep_received = true,
                "--yes" | "-y" => parsed.yes = true,
                "--verbose" | "-v" => parsed.verbose = true,
                "--help" | "-h" => parsed.words = vec!["help".into()],
                flag if flag.starts_with('-') => return Err(format!("There's no flag {flag}.")),
                _ => parsed.words.push(arg),
            }
        }
        Ok(parsed)
    }

    fn server(&self) -> Result<String, String> {
        let missing = "Say which server, like --server http://localhost:8080.";
        self.server.clone().ok_or_else(|| missing.into())
    }
}

/// One device on this PC.
struct Profile {
    folder: PathBuf,
    secrets: WindowsSecrets,
}

impl Profile {
    fn named(name: &str) -> Result<Self, String> {
        let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
        if name.is_empty() || !name.chars().all(is_plain) {
            return Err("A profile's name has only letters, digits and dashes.".into());
        }
        let here = std::env::current_dir().map_err(|e| format!("Disk: {e}"))?;
        Ok(Self {
            folder: here.join(".dev").join("plop-dev").join(name),
            secrets: WindowsSecrets::new(format!("plop-dev/{name}")),
        })
    }

    fn start(self) -> Result<Engine, String> {
        let options = Options::new(
            self.folder.join("data"),
            self.folder.join("received"),
            Arc::new(self.secrets),
            env!("CARGO_PKG_VERSION"),
        );
        Engine::start(options).map_err(|e| e.message)
    }

    /// Removes everything this tool ever stored for the profile.
    fn forget(self) -> Result<(), String> {
        for name in ["keys", "token", "pairing-link"] {
            self.secrets.delete(name)?;
        }
        match std::fs::remove_dir_all(&self.folder) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("Disk: {}: {e}", self.folder.display()))
            }
            _ => Ok(()),
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let result = match Args::parse(std::env::args().skip(1)) {
        Ok(args) => run(args).await,
        Err(why) => Err(why),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("✗ {why}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> Result<(), String> {
    if args.verbose {
        tracing_subscriber::fmt()
            .with_max_level(tracing_subscriber::filter::LevelFilter::DEBUG)
            .with_writer(std::io::stderr)
            .init();
    }
    let command = args.words.first().map_or("help", String::as_str);
    if command == "help" {
        println!("{}", commands::HELP);
        return Ok(());
    }
    let profile = Profile::named(args.profile.as_deref().unwrap_or("desk"))?;
    if command == "forget" {
        profile.forget()?;
        eprintln!("✓ Everything of this profile is gone.");
        return Ok(());
    }
    let name = args.profile.clone().unwrap_or("desk".into());
    let engine = profile.start()?;
    commands::run(&engine, command, &args, &name).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Args, String> {
        Args::parse(line.split(' ').map(str::to_owned))
    }

    #[test]
    fn flags_can_stand_anywhere() {
        let args = parse("-p phone send Desk a.txt --text hello b.txt").unwrap();
        assert_eq!(args.profile.as_deref(), Some("phone"));
        assert_eq!(args.text.as_deref(), Some("hello"));
        assert_eq!(args.words, ["send", "Desk", "a.txt", "b.txt"]);
        assert!(parse("send --text").is_err());
        assert!(parse("--what").is_err());
    }

    #[test]
    fn a_profile_cant_leave_its_folder() {
        for name in ["", "..", "a/b", "a\\b", "C:"] {
            assert!(Profile::named(name).is_err());
        }
        assert!(Profile::named("desk-2").is_ok());
    }
}
