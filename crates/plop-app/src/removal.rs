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
    pub lost: Vec<(LostDevice, Option<Choice>)>,
}

impl Removal {
    pub fn new(device: Id, lost: Vec<LostDevice>) -> Self {
        let lost = lost.into_iter().map(|device| (device, None)).collect();
        Self { device, lost }
    }

    pub fn choose(&mut self, device: &Id, choice: Choice) {
        for (lost, chosen) in &mut self.lost {
            if lost.id == *device {
                *chosen = Some(choice);
            }
        }
    }

    /// The command, once there's a choice for every device. Nothing is kept without one.
    pub fn command(&self) -> Option<Command> {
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

    fn lost(number: u8) -> LostDevice {
        LostDevice {
            id: id(number),
            name: format!("Device {number}"),
            approved_by: vec![id(1)],
        }
    }

    #[test]
    fn nothing_is_removed_until_every_device_has_a_choice() {
        let mut removal = Removal::new(id(1), vec![lost(2), lost(3)]);
        assert_eq!(removal.command(), None);
        removal.choose(&id(2), Choice::Keep);
        assert_eq!(removal.command(), None);
        removal.choose(&id(3), Choice::Keep);
        removal.choose(&id(3), Choice::Remove);
        let command = Command::Revoke {
            device: id(1),
            keep: vec![id(2)],
            remove: vec![id(3)],
        };
        assert_eq!(removal.command(), Some(command));

        removal.renew(vec![lost(2), lost(4)]);
        assert_eq!(removal.lost[0].1, Some(Choice::Keep));
        assert_eq!(removal.lost[1].1, None);
        assert_eq!(removal.command(), None);
    }

    #[test]
    fn a_device_that_approved_nobody_goes_at_once() {
        assert!(Removal::new(id(1), vec![]).command().is_some());
    }
}
