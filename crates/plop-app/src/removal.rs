//! Removing a device. It may have approved others, which would be lost with it, so the person
//! decides about each of them first.

use plop_core::{Command, Id, LostDevice};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Keep,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    pub device: Id,
    /// Kept here, since the list of devices may lose it before the answer comes.
    has_inbox: bool,
    pub lost: Vec<(LostDevice, Option<Choice>)>,
    /// Whether the phones and browsers keep what they received.
    pub keep_received: bool,
}

/// Whose Inboxes a removal is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inboxes {
    /// Only PCs are removed, and they always keep their files.
    None,
    /// That of the device the person chose.
    Its,
    /// Those of every phone and browser that's removed.
    Theirs,
}

fn has_inbox(kind: &str) -> bool {
    kind != "desktop"
}

impl Removal {
    pub fn new(device: Id, kind: &str, lost: Vec<LostDevice>) -> Self {
        let lost = lost.into_iter().map(|device| (device, None)).collect();
        Self {
            device,
            has_inbox: has_inbox(kind),
            lost,
            keep_received: false,
        }
    }

    pub fn inboxes(&self) -> Inboxes {
        let takes_one_along = self
            .lost
            .iter()
            .any(|(device, choice)| *choice == Some(Choice::Remove) && has_inbox(&device.kind));
        match (self.has_inbox, takes_one_along) {
            (_, true) => Inboxes::Theirs,
            (true, false) => Inboxes::Its,
            (false, false) => Inboxes::None,
        }
    }

    pub fn choose(&mut self, device: &Id, choice: Choice) {
        for (lost, chosen) in &mut self.lost {
            if lost.id == *device {
                *chosen = Some(choice);
            }
        }
    }

    /// The command, once there's a choice for every device. Nothing is kept without one.
    pub fn command(&self, can_keep_received: bool) -> Option<Command> {
        let mut keep = Vec::new();
        let mut remove = Vec::new();
        for (device, choice) in &self.lost {
            match choice.as_ref()? {
                Choice::Keep => keep.push(device.id),
                Choice::Remove => remove.push(device.id),
            }
        }
        Some(Command::Revoke {
            device: self.device,
            keep,
            remove,
            keep_received: can_keep_received
                && self.keep_received
                && self.inboxes() != Inboxes::None,
        })
    }

    /// Brings the choices along when the engine's answer changed in the meantime.
    pub fn renew(&mut self, lost: Vec<LostDevice>) {
        let old = std::mem::take(&mut self.lost);
        self.lost = lost
            .into_iter()
            .map(|device| {
                let known = old.iter().find(|(known, _)| *known == device);
                (device, known.and_then(|(_, choice)| *choice))
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::present::tests::id;

    fn lost(number: u8, kind: &str) -> LostDevice {
        LostDevice {
            id: id(number),
            name: format!("Device {number}"),
            kind: kind.into(),
            approved_by: vec![id(1)],
        }
    }

    #[test]
    fn nothing_is_removed_until_every_device_has_a_choice() {
        let mut removal = Removal::new(id(1), "web", vec![lost(2, "web"), lost(3, "desktop")]);
        assert_eq!(removal.command(true), None);
        removal.choose(&id(2), Choice::Keep);
        assert_eq!(removal.command(true), None);
        removal.choose(&id(3), Choice::Keep);
        removal.choose(&id(3), Choice::Remove);
        let command = Command::Revoke {
            device: id(1),
            keep: vec![id(2)],
            remove: vec![id(3)],
            keep_received: false,
        };
        assert_eq!(removal.command(true), Some(command));

        removal.renew(vec![lost(2, "web"), lost(4, "web")]);
        assert_eq!(removal.lost[0].1, Some(Choice::Keep));
        assert_eq!(removal.lost[1].1, None);
        assert_eq!(removal.command(true), None);
    }

    #[test]
    fn a_device_that_approved_nobody_goes_at_once() {
        assert!(Removal::new(id(1), "web", vec![]).command(true).is_some());
    }

    #[test]
    fn the_choice_about_inboxes_is_only_for_phones_and_browsers() {
        let keeps = |removal: &Removal| match removal.command(true) {
            Some(Command::Revoke { keep_received, .. }) => keep_received,
            other => panic!("{other:?}"),
        };
        let mut phone = Removal::new(id(1), "web", vec![]);
        assert_eq!(phone.inboxes(), Inboxes::Its);
        assert!(!keeps(&phone), "erasing is the default");
        phone.keep_received = true;
        assert!(keeps(&phone));
        let erases = Command::Revoke {
            device: id(1),
            keep: vec![],
            remove: vec![],
            keep_received: false,
        };
        assert_eq!(phone.command(false), Some(erases), "the server can't");

        let mut pc = Removal::new(id(1), "desktop", vec![lost(2, "desktop"), lost(3, "web")]);
        pc.keep_received = true;
        pc.choose(&id(2), Choice::Remove);
        assert_eq!(pc.inboxes(), Inboxes::None);
        pc.choose(&id(3), Choice::Keep);
        assert_eq!(pc.inboxes(), Inboxes::None);
        assert!(!keeps(&pc));
        pc.choose(&id(3), Choice::Remove);
        assert_eq!(pc.inboxes(), Inboxes::Theirs);
        assert!(keeps(&pc));

        // The answer was lost, so the engine's next one has nobody left to choose for.
        phone.lost = vec![(lost(2, "web"), Some(Choice::Remove))];
        assert_eq!(phone.inboxes(), Inboxes::Theirs);
        phone.renew(vec![]);
        assert_eq!(phone.inboxes(), Inboxes::Its);
        assert!(keeps(&phone));
    }
}
