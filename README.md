# Plop for Windows

Sends messages, photos and files between your phone and your PC, sealed end to end: the server in
between moves them without being able to read them.

It works with a [Plop server](https://github.com/lsariol/plop), which also serves the web app for the
phone.

## What it does

- **Receiving:** everything sent to this PC lands in a folder of its own, by default something like
  `Documents\Plop\2026\12\22\074259-b00108`, with the message beside the files as `message.txt`.
  The folder appears only once everything in it has arrived and been checked.
- **Sending:** a message, files or both go to any other device of the account, with tags if you like.
  Files are chosen, dropped on the window or pasted. The Sent page shows what's under way, what was
  delivered and what couldn't be, and why.
- **The library:** Received and Sent show photos, videos, messages, links and files as tiles, a list
  or a gallery. They can be searched, narrowed down by kind, date, device or tag, and opened at any
  day from a calendar. Opening one shows a large preview and everything that came with it.
- **Tags:** they have a color, can be pinned, renamed and merged, and are the same on all your
  devices if the server supports it. The server can read their names, but not what has them.
- **Deleting:** what you received goes to the Recycle Bin. It can also leave the list alone, or do so
  by itself after a time you choose. Files you sent are never touched. The list can be exported.
- **Quick Send:** Ctrl+Alt+P opens a small window for sending from anywhere, and so does the tray
  menu. Where your keyboard types a character with that, or another program has it, Plop takes
  another shortcut. Settings shows which one, and it can be changed there, also to a single F key, or
  turned off. What you typed stays in the window until it's sent.
- **Default destinations:** a PC can send to a device of your choice unless you pick another one, and
  so can the whole account, if the server supports it.
- **Direct connections:** large files go straight between two devices that are online and can reach
  each other, and through the server otherwise. To find the way, Plop asks Cloudflare's public STUN
  server for this PC's internet address and tells it to the other device. Settings turns this off.
- **Control:** a transfer can be paused, resumed, or sent to another device as long as nobody has
  received it. It shows its speed, the time left and each file's progress. Settings can limit the
  speed of uploads and downloads.
- **Interruptions:** a transfer cut off by a lost connection or a restart goes on where it
  stopped. Nothing is saved twice.
- **Devices:** a new device joins by scanning a code, or by comparing a six-digit number on both
  screens. The devices decide between themselves whom to trust, so the server can't add one, and
  any of them can be removed again. When you remove a phone or a browser, you choose whether what it
  received is erased there or kept, if the server supports it.
- **In the background:** Plop stays beside the clock, starts with Windows if you like, and tells you
  what arrived. It says so when something needs you, such as a full drive.
- **Updates:** Plop updates itself while nobody uses the PC.
- **Accounts:** an account takes an invite code. A forgotten password can be replaced from a
  trusted device, or with a code from the server's operator.

## Requirements

Windows 10 or 11, and an account on a Plop server.

To build it:

- [Rust](https://rustup.rs) with the MSVC toolchain, which needs Visual Studio's C++ build tools.
  The right version installs itself on the first build.

## Getting started

Download `Plop-win-Setup.exe` from the [latest release](https://github.com/lsariol/plop-desktop/releases/latest)
and open it. Windows warns about it because the installer isn't signed: choose **More info**, then
**Run anyway**. It installs for your user only, without administrator rights.

Plop then asks for your account, or for an invite code to create one, and shows a QR code that adds
your phone. To uninstall it, use **Installed apps** in Windows' settings. That keeps your settings
unless you choose to delete them, and always leaves the files you received.

### Trying it without a server

To look at Plop's window without an account or a server, start the demo in PowerShell from the
repository folder. A name after `--demo` shows one state, such as `devices`, `send` or
`quick`; `crates/plop-app/src/demo.rs` lists them all:

```powershell
cargo run -p plop-app -- --demo received
```

The rest of this section plays two devices on one PC, with a stand-in for the server. In PowerShell
from the repository folder, start the server and leave it running:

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

What a person can choose is in Plop's Settings. These variables are for development. Only an
installed release uses a person's real data. Every other build is a development copy, which never
touches an installed Plop: it has its own name in Windows and keeps everything in `.dev\run`. An
installed release ignores the first three variables.

| Variable | What it does |
|---|---|
| `PLOP_DEV_FOLDER` | The folder a development copy keeps everything in, instead of `.dev\run` |
| `PLOP_DEV_SERVER` | The server a development copy suggests, `http://127.0.0.1:8787` by default |
| `PLOP_UPDATE_SOURCE` | The folder or address a development copy takes updates from |
| `PLOP_LOG` | What goes in the log, such as `debug`. The log is in the data folder, under `logs` |

`plop-dev` has no settings file. `--server` names the server when signing in, and `--profile` which
device to be. A profile keeps its data and what it receives in `.dev\plop-dev\<profile>` under the
current folder, and its keys in Windows Credential Manager under `plop-dev/<profile>`.
`plop-dev --profile <profile> forget` removes both.

The stand-in server listens only on this PC, on port 8787 or the one given after its name. It keeps
everything in memory and accepts the invite code `invite`.

## Development

All checks, in PowerShell from the repository folder:

```powershell
powershell -File scripts/check.ps1
```

Every color is in `crates/plop-app/src/palette.rs`. After changing one, or a drawing in
`crates/plop-app/assets/icon`, make the icons again:

```powershell
cargo run -p plop-app --example icons
```

This draws every state of the window, in the light, dark and contrast themes, into picture files in
`.dev\shots`. No window shows up:

```powershell
cargo test -p plop-app pictures -- --ignored
```

This shows real notifications and presses their buttons, under a name of its own. It takes over the
screen for about a minute, so leave the PC alone meanwhile:

```powershell
cargo run -p plop-os --example notifications
```

This builds the installer and the update files into `.dev\releases`. It says which tools it needs
and how to install them:

```powershell
powershell -File scripts/package.ps1
```

The tests use the stand-in server, temporary folders, and Credential Manager entries of their own,
which they remove.

| Crate | What it does |
|---|---|
| `plop-protocol` | The protocol: keys, sealing, signatures and whom to trust. No network or files. |
| `plop-direct` | Direct connections between two devices, which carry sealed pieces of files without the server |
| `plop-core` | The engine: account, devices, transfers and the local database, behind commands, events and a snapshot for an interface |
| `plop-app` | Plop itself: the window, the tray icon, notifications and updates |
| `plop-os` | What needs Windows itself: Credential Manager, notifications, the clipboard, the Recycle Bin, thumbnails, the tray icon, the shortcut, windows on top, starting with Windows |
| `plop-fake` | A stand-in for the server, for the tests and for trying things out |
| `plop-dev` | The command-line tool, for development only |

`crates/plop-protocol/tests/vectors` holds the values that every Plop client and the server must
agree on.

## License

Plop is released under the MIT license. See [LICENSE](LICENSE). Its font, Figtree, is under the
[SIL Open Font License](crates/plop-app/assets/font/OFL.txt).
