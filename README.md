# Plop for Windows

Sends messages, photos and files between your phone and your PC, sealed end to end: the server in
between moves them without being able to read them.

**This app isn't finished.** The repository holds its engine, which works, and a command-line tool
to run it with while developing. There is no window or installer yet.

## What it does

- **Receiving:** everything sent to this PC lands in a folder of its own, by default something like
  `Documents\Plop\2026\12\22\074259-b00108`, with the message beside the files as `message.txt`.
  The folder appears only once everything in it has arrived and been checked.
- **Sending:** a message, files or both go to any other device of the account, and the sender
  sees when they were delivered.
- **Interruptions:** a transfer cut off by a lost connection or a restart goes on where it
  stopped. Nothing is saved twice.
- **Devices:** a new device joins by scanning a code, or by comparing a six-digit number on both
  screens. The devices decide between themselves whom to trust, so the server can't add one, and
  any of them can be removed again.
- **Accounts:** an account takes an invite code. A forgotten password can be replaced from a
  trusted device, or with a code from the server's operator.

## Requirements

- Windows 10 or 11.
- [Rust](https://rustup.rs) with the MSVC toolchain, which needs Visual Studio's C++ build tools.
  The right version installs itself on the first build.
- For the full checks: cargo-deny (`cargo install --locked cargo-deny`).

## Getting started

This plays two devices on one PC, with a stand-in for the server. In PowerShell from the repository
folder, start the server and leave it running:

```powershell
cargo run --release -p plop-fake --bin plop-fake
```

In a second window, make an account, then a code for another device. The tool asks for a password;
any will do:

```powershell
cargo build --release -p plop-dev
Set-Alias plop-dev .\target\release\plop-dev.exe
plop-dev --profile desk --server http://localhost:8787 register someone --invite invite
plop-dev --profile desk invite
```

In a third window, join with the link the second one shows, then start receiving:

```powershell
Set-Alias plop-dev .\target\release\plop-dev.exe
plop-dev --profile laptop join
plop-dev --profile laptop receive
```

Back in the second window, send something:

```powershell
plop-dev --profile desk send laptop --text "Hello" README.md
```

`plop-dev help` lists every command.

## Configuration

There is no settings file. `--server` names the server when signing in, and `--profile` which
device to be. A profile keeps its data and what it receives in `.dev\plop-dev\<profile>` under the
current folder, and its keys in Windows Credential Manager under `plop-dev/<profile>`.
`plop-dev --profile <profile> forget` removes both.

The stand-in server listens only on this PC, on port 8787 or the one given after its name. It keeps
everything in memory and accepts the invite code `invite`.

## Development

The checks, in PowerShell from the repository folder:

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo deny check
```

The tests use the stand-in server, temporary folders, and Credential Manager entries of their own,
which they remove.

| Crate | What it does |
|---|---|
| `plop-protocol` | The protocol: keys, sealing, signatures and whom to trust. No network or files. |
| `plop-core` | The engine: account, devices, transfers and the local database, behind commands, events and a snapshot for an interface |
| `plop-os` | What needs Windows itself: Credential Manager, known folders, free disk space |
| `plop-fake` | A stand-in for the server, for the tests and for trying things out |
| `plop-dev` | The command-line tool, for development only |

`crates/plop-protocol/tests/vectors` holds the values that every Plop client and the server must
agree on.

## License

Plop is released under the MIT license. See [LICENSE](LICENSE).
