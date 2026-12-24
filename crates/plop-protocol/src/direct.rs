use crate::device::verify;
use crate::encoding::tuple;
use crate::{Error, Id, Identity, PublicKey, Result, Signature, device_id, sha256};

/// One attempt at a direct connection between the ends of a transfer. The signatures on its
/// session descriptions hold only for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub account: Id,
    pub transfer: Id,
    /// Random for each attempt.
    pub session: Id,
    pub sender: Id,
    pub destination: Id,
}

impl Attempt {
    fn offer(&self, sdp: &str) -> Vec<u8> {
        self.signed("plop/v1/direct-offer", &[sdp])
    }

    fn answer(&self, offer_sdp: &str, sdp: &str) -> Vec<u8> {
        self.signed("plop/v1/direct-answer", &[offer_sdp, sdp])
    }

    fn signed(&self, label: &str, descriptions: &[&str]) -> Vec<u8> {
        let hashes: Vec<_> = descriptions.iter().map(|d| sha256(d.as_bytes())).collect();
        let mut fields: Vec<&[u8]> = vec![
            &self.account.0,
            &self.transfer.0,
            &self.session.0,
            &self.sender.0,
            &self.destination.0,
        ];
        fields.extend(hashes.iter().map(|hash| hash.0.as_slice()));
        tuple(label, &fields)
    }
}

/// Signs the sender's session description, exactly as it's sent.
pub fn sign_offer(sender: &Identity, attempt: &Attempt, sdp: &str) -> Signature {
    sender.sign(&attempt.offer(sdp))
}

/// Checks that an offer comes from the attempt's sender. Nothing in it may be used before this.
pub fn verify_offer(
    attempt: &Attempt,
    sender: &PublicKey,
    sdp: &str,
    signature: &Signature,
) -> Result<()> {
    if device_id(sender) != attempt.sender {
        return Err(Error::WrongDevice);
    }
    verify(sender, &attempt.offer(sdp), signature)
}

/// Signs the destination's session description together with the offer it answers.
pub fn sign_answer(
    destination: &Identity,
    attempt: &Attempt,
    offer_sdp: &str,
    sdp: &str,
) -> Signature {
    destination.sign(&attempt.answer(offer_sdp, sdp))
}

/// Checks that an answer comes from the attempt's destination, and answers this very offer.
/// Nothing in it may be used before this.
pub fn verify_answer(
    attempt: &Attempt,
    destination: &PublicKey,
    offer_sdp: &str,
    sdp: &str,
    signature: &Signature,
) -> Result<()> {
    if device_id(destination) != attempt.destination {
        return Err(Error::WrongDevice);
    }
    verify(destination, &attempt.answer(offer_sdp, sdp), signature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_fits_only_its_attempt() {
        let (from, to) = (Identity::generate(), Identity::generate());
        let attempt = Attempt {
            account: Id::random(),
            transfer: Id::random(),
            session: Id::random(),
            sender: from.device_id(),
            destination: to.device_id(),
        };
        let offer = sign_offer(&from, &attempt, "offer");
        let answer = sign_answer(&to, &attempt, "offer", "answer");
        let check_offer =
            |attempt: &Attempt, sdp| verify_offer(attempt, &from.sign_pub(), sdp, &offer);
        let check_answer = |attempt: &Attempt, offer, sdp| {
            verify_answer(attempt, &to.sign_pub(), offer, sdp, &answer)
        };
        assert_eq!(check_offer(&attempt, "offer"), Ok(()));
        assert_eq!(check_answer(&attempt, "offer", "answer"), Ok(()));

        let changed = Err(Error::Signature);
        assert_eq!(check_offer(&attempt, "other"), changed);
        assert_eq!(check_answer(&attempt, "offer", "other"), changed);
        assert_eq!(check_answer(&attempt, "other", "answer"), changed);
        let other = Id::random();
        for moved in [
            Attempt {
                account: other,
                ..attempt
            },
            Attempt {
                transfer: other,
                ..attempt
            },
            Attempt {
                session: other,
                ..attempt
            },
        ] {
            assert_eq!(check_offer(&moved, "offer"), changed);
            assert_eq!(check_answer(&moved, "offer", "answer"), changed);
        }
        let to_another = Attempt {
            destination: other,
            ..attempt
        };
        assert_eq!(check_offer(&to_another, "offer"), changed);
        let from_another = Attempt {
            sender: other,
            ..attempt
        };
        assert_eq!(check_answer(&from_another, "offer", "answer"), changed);

        // An answer can't pass for an offer, nor one end for the other.
        assert_eq!(
            verify_offer(&attempt, &from.sign_pub(), "answer", &answer),
            changed
        );
        let wrong = Err(Error::WrongDevice);
        let checked = verify_offer(&attempt, &to.sign_pub(), "offer", &offer);
        assert_eq!(checked, wrong);
        let checked = verify_answer(&attempt, &from.sign_pub(), "offer", "answer", &answer);
        assert_eq!(checked, wrong);
    }
}
