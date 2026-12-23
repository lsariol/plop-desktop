# Changelog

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
