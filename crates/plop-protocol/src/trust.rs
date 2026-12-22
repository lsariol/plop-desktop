use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::device::{device_id, verify};
use crate::encoding::tuple;
use crate::{Error, Id, Identity, PublicKey, Result, Signature};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatementKind {
    Approval,
    Revocation,
}

impl StatementKind {
    fn label(self) -> &'static str {
        match self {
            Self::Approval => "plop/v1/approval",
            Self::Revocation => "plop/v1/revocation",
        }
    }
}

/// One device's signed word on whether another belongs to the account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Statement {
    pub kind: StatementKind,
    pub by: Id,
    pub by_sign_pub: PublicKey,
    pub subject: Id,
    pub issued_at: u64,
    pub sig: Signature,
}

impl Statement {
    pub fn sign(
        identity: &Identity,
        kind: StatementKind,
        account: &Id,
        subject: Id,
        issued_at: u64,
    ) -> Self {
        let by = identity.device_id();
        Self {
            kind,
            by,
            by_sign_pub: identity.sign_pub(),
            subject,
            issued_at,
            sig: identity.sign(&message(kind, account, &by, &subject, issued_at)),
        }
    }

    /// Checks that the device it names signed it, for this account.
    pub fn verify(&self, account: &Id) -> Result<()> {
        if device_id(&self.by_sign_pub) != self.by {
            return Err(Error::WrongDevice);
        }
        let message = message(self.kind, account, &self.by, &self.subject, self.issued_at);
        verify(&self.by_sign_pub, &message, &self.sig)
    }
}

fn message(kind: StatementKind, account: &Id, by: &Id, subject: &Id, issued_at: u64) -> Vec<u8> {
    let issued_at = issued_at.to_be_bytes();
    tuple(kind.label(), &[&account.0, &by.0, &subject.0, &issued_at])
}

/// What a device makes of every statement it has seen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trust {
    pub trusted: HashSet<Id>,
    /// Devices revoked by anyone I can reach, whether or not I'd trust them otherwise.
    pub revoked: HashSet<Id>,
}

/// Works out which devices `me` trusts. Statements that don't verify are ignored.
pub fn trust(account: &Id, me: Id, statements: &[Statement]) -> Trust {
    let mut approvals: HashMap<Id, Vec<Id>> = HashMap::new();
    let mut revocations: HashMap<Id, Vec<Id>> = HashMap::new();
    for statement in statements.iter().filter(|s| s.verify(account).is_ok()) {
        let edges = match statement.kind {
            StatementKind::Approval => &mut approvals,
            StatementKind::Revocation => &mut revocations,
        };
        edges
            .entry(statement.by)
            .or_default()
            .push(statement.subject);
    }
    let revoked: HashSet<Id> = follow(me, &approvals, &HashSet::new())
        .iter()
        .filter_map(|by| revocations.get(by))
        .flatten()
        .copied()
        .collect();
    Trust {
        trusted: follow(me, &approvals, &revoked),
        revoked,
    }
}

/// `me` and every device reachable from it through approvals, never entering one of `skip`.
fn follow(me: Id, approvals: &HashMap<Id, Vec<Id>>, skip: &HashSet<Id>) -> HashSet<Id> {
    let mut seen = HashSet::from([me]);
    let mut queue = VecDeque::from([me]);
    while let Some(next) = queue.pop_front() {
        for subject in approvals.get(&next).into_iter().flatten() {
            if !skip.contains(subject) && seen.insert(*subject) {
                queue.push_back(*subject);
            }
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// Builds statements between named devices: "a>b" approves, "a!b" revokes.
    fn graph(account: &Id, edges: &[&str]) -> (BTreeMap<char, Identity>, Vec<Statement>) {
        let mut devices = BTreeMap::new();
        let mut statements = Vec::new();
        for (at, edge) in edges.iter().enumerate() {
            let [by, action, subject] = edge.chars().collect::<Vec<_>>()[..] else {
                panic!("{edge}")
            };
            for name in [by, subject] {
                devices.entry(name).or_insert_with(Identity::generate);
            }
            let kind = match action {
                '>' => StatementKind::Approval,
                _ => StatementKind::Revocation,
            };
            let subject = devices[&subject].device_id();
            statements.push(Statement::sign(
                &devices[&by],
                kind,
                account,
                subject,
                at as u64,
            ));
        }
        (devices, statements)
    }

    #[test]
    fn trust_follows_approvals_and_stops_at_revocations() {
        for (name, edges, want) in [
            ("alone", &["b>c"][..], "a"),
            ("a pair", &["a>b", "b>a"], "ab"),
            ("an approval must come from someone I trust", &["b>a"], "a"),
            (
                "through another device",
                &["a>b", "b>a", "b>c", "c>b"],
                "abc",
            ),
            ("revoked by me", &["a>b", "b>a", "a!b"], "a"),
            (
                "revoked by a device I reach only through it",
                &["a>b", "b>c", "c>d", "c!b"],
                "a",
            ),
            (
                "the rest approved again first",
                &["a>b", "b>c", "a>c", "a!b"],
                "ac",
            ),
            ("a stranger can't revoke", &["a>b", "x!b"], "ab"),
            (
                "two devices revoke each other",
                &["a>b", "a>c", "b!c", "c!b"],
                "a",
            ),
            (
                "a thief's second device goes with the first",
                &["a>b", "b>a", "b>x", "x>b", "a!b"],
                "a",
            ),
            ("I still trust myself when revoked", &["a>b", "b!a"], "ab"),
            (
                "approving again doesn't undo a revocation",
                &["a>b", "a!b", "a>b"],
                "a",
            ),
        ] {
            let account = Id::random();
            let (devices, statements) = graph(&account, &[edges, &["a!z"]].concat());
            let found = trust(&account, devices[&'a'].device_id(), &statements).trusted;
            let names: String = devices
                .iter()
                .filter(|(_, d)| found.contains(&d.device_id()))
                .map(|(name, _)| *name)
                .collect();
            assert_eq!(names, want, "{name}");
        }
    }

    #[test]
    fn forged_statements_are_ignored() {
        let account = Id::random();
        let (devices, statements) = graph(&account, &["a>b", "x>x"]);
        let (a, x) = (&devices[&'a'], &devices[&'x']);
        let approve = |by: &Identity, account: &Id| {
            Statement::sign(by, StatementKind::Approval, account, x.device_id(), 1)
        };
        let mut claims_to_be_a = approve(x, &account);
        claims_to_be_a.by = a.device_id();
        let mut with_a_key = claims_to_be_a.clone();
        with_a_key.by_sign_pub = a.sign_pub();
        let mut turned_around =
            Statement::sign(a, StatementKind::Revocation, &account, x.device_id(), 1);
        turned_around.kind = StatementKind::Approval;
        for forged in [
            claims_to_be_a,
            with_a_key,
            approve(a, &Id::random()),
            turned_around,
        ] {
            assert!(forged.verify(&account).is_err());
            let all = [statements.clone(), vec![forged]].concat();
            let found = trust(&account, a.device_id(), &all).trusted;
            assert!(!found.contains(&x.device_id()));
        }
    }
}
