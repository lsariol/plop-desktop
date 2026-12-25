# Changelog

## v0.5.0 (2026-12-25)

Transfers are faster, can go straight between two devices, and can be paused, resumed and sent to
another device. Between a PC and a phone, direct connections take a server with Plop v0.9.0.
There was no v0.4.0.

### Added

- When both devices are online and can reach each other, large files go directly between them, still
  end-to-end encrypted. If that doesn't work, or is slower, they go through the server. Settings turns
  it off.
- Files larger than the server can keep, up to the account's limit, go straight to the other device
  once both are connected.
- Transfers can be paused and resumed, also after a restart.
- Something nobody has received yet can go to another device instead, also while this PC is offline.
  If the first device turns out to have it already, that's shown.
- Speed, time left and the progress of each file. "Transfer details" shows the route, what compression
  saved and what had to be sent again.
- Limits for the speed of uploads and downloads.
- The shortcut for Quick Send can be a single F key, up to F24. Settings says when other programs
  won't get that key any more.

### Changed

- Several transfers move at the same time. Small ones start right away, and big ones go on beside
  them.
- Back, the star and the arrows stay in sight while an opened thing is scrolled. The name of the page
  leads back to its list, and from there to the top.
- Files that are already compressed aren't compressed again.
- The list stays quick during large transfers.

### Fixed

- Sends finish on a very slow connection, where they used to start over.
- Something stays open when its transfer starts over.
- Leaving an account no longer sometimes keeps its unused tags.

## v0.3.1 (2026-12-24)

The first version with everything described under v0.3.0, which was never available to download.

### Fixed

- A device that had just gone offline could, in rare cases, be shown as online again.

## v0.3.0 (2026-12-24)

Received and Sent show what's in them, and everything can be found again. Tags are the same on all
devices with a server that has Plop v0.7.0.

The first start after the update brings the list up to date, which can take a few seconds if it's
long.

### Added

- Received and Sent show photos, videos, messages, links and files as tiles, instead of a list of
  transfers. They can also be shown as a list, or as a gallery with only photos and videos.
- Search looks through messages, links, file names, tags and devices. Filters narrow it down by kind,
  date, device, tag, favorites and what's new, and a calendar leads to any day.
- Opening something shows a large preview, all its files, its message and its tags. A file that was
  moved can be pointed out again.
- Tags can be put on anything and taken off again, for several things at once too. A new page gives
  them colors, pins, renames, merges and deletes them.
- Favorites, and a mark on what's new.
- What was received can be deleted, which moves it to the Recycle Bin, or only removed from the list.
- A setting removes old things from the list by themselves. It's off unless you turn it on.
- The list can be exported as a JSON file.
- A right-click menu, which the keyboard opens too.
- Plop follows the text size set in Windows.

### Changed

- Clicking a notification opens what it's about.
- Dates and times follow the regional settings of Windows.
- A copy of Plop's database is kept for two weeks before an update changes it, or until something is
  removed.

### Fixed

- The installer opens on a PC without Microsoft's Visual C++ runtime.
- A device that went offline while the list of devices was loading no longer stays "Online".

## v0.2.0 (2026-12-23)

Plop for Windows can now send, not only receive. Sending to a phone or browser needs a server with
Plop v0.6.0.

### Added

- Messages and files can be sent from the PC to any other device of the account, with tags. Files
  are chosen, dropped on the window or pasted.
- Quick Send: Ctrl+Alt+P opens a small window for sending from anywhere. The shortcut can be changed
  or turned off in Settings.
- The Sent page shows what's under way, what was delivered, and what couldn't be and why. A send that
  failed can be sent again.
- A default destination can be set for this PC, or for all devices.
- Removing a phone or browser asks whether what it received is erased there or kept.

## v0.1.0 (2026-12-23)

The first version of Plop for Windows. It receives what your phone and browsers send, and replaces
the Windows client that came with Plop v0.4.0 and earlier. It needs a server with Plop v0.5.0.

### Added

- Messages, photos and files sent to this PC are decrypted here and saved in a dated folder of their
  own, with the message beside the files. The folder appears only once everything in it has arrived
  and been checked.
- A transfer that's cut off by a lost connection or a restart goes on where it stopped, and nothing
  is saved twice.
- A phone is added by scanning a QR code. Any other device is added with a short code, or by
  comparing six digits on both screens.
- Notifications say what arrived, and can copy a photo or a text to the clipboard.
- Plop stays beside the clock when its window is closed, and starts quietly with Windows unless you
  turn that off.
- The receive folder, the notifications and starting with Windows can be changed in Settings.
- The installer needs no administrator rights, and Plop updates itself while nobody uses the PC.
- Uninstalling always keeps received files, and deletes Plop's settings only if you ask for it.
- A light and a dark look that follow Windows' theme.
