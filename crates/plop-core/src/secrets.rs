//! This device's keys and sign-in, kept out of files.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use plop_protocol::{Identity, Route, Sealer};
use zeroize::Zeroizing;

use crate::error::{Error, Result};

/// Where secrets are kept: Credential Manager, or memory in tests. Errors are sentences.
pub trait SecretStore: Send + Sync {
    fn load(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String>;
    fn save(&self, name: &str, secret: &[u8]) -> Result<(), String>;
    /// Removes a secret; fine if there was none.
    fn delete(&self, name: &str) -> Result<(), String>;
}

/// Secrets in Windows Credential Manager, under `<service>/<name>`.
pub struct WindowsSecrets {
    service: String,
}

impl WindowsSecrets {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    fn target(&self, name: &str) -> String {
        format!("{}/{name}", self.service)
    }
}

impl SecretStore for WindowsSecrets {
    fn load(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        plop_os::load_credential(&self.target(name)).map_err(|e| e.to_string())
    }

    fn save(&self, name: &str, secret: &[u8]) -> Result<(), String> {
        plop_os::save_credential(&self.target(name), secret).map_err(|e| e.to_string())
    }

    fn delete(&self, name: &str) -> Result<(), String> {
        plop_os::delete_credential(&self.target(name)).map_err(|e| e.to_string())
    }
}

/// Secrets that last as long as the value. Clones share them, as a restarted Plop would.
#[derive(Clone, Default)]
pub struct MemorySecrets(Arc<Mutex<HashMap<String, Zeroizing<Vec<u8>>>>>);

impl SecretStore for MemorySecrets {
    fn load(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        Ok(self.0.lock().unwrap().get(name).cloned())
    }

    fn save(&self, name: &str, secret: &[u8]) -> Result<(), String> {
        let secret = Zeroizing::new(secret.to_vec());
        self.0.lock().unwrap().insert(name.to_owned(), secret);
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(name);
        Ok(())
    }
}

const KEYS: &str = "keys";
const TOKEN: &str = "token";
/// The link this device joined with, until it's trusted.
const LINK: &str = "pairing-link";

/// This device's signing key and its encryption keys, oldest first.
#[derive(Clone)]
pub(crate) struct Keys(Vec<Arc<Identity>>);

/// The version byte in front of stored keys.
const FORMAT: u8 = 1;

impl Keys {
    fn generate() -> Self {
        Self(vec![Arc::new(Identity::generate())])
    }

    pub fn current(&self) -> &Arc<Identity> {
        self.0.last().expect("there's always a key")
    }

    pub fn number(&self, key_no: u64) -> Option<&Arc<Identity>> {
        self.0.iter().find(|k| k.key_no() == key_no)
    }

    pub fn has_old(&self) -> bool {
        self.0.len() > 1
    }

    /// These keys with a new encryption key after them.
    pub fn with_new(&self) -> Result<Self> {
        let current = self.current();
        let fresh = Identity::from_secrets(
            &current.signing_secret(),
            &Identity::generate().encryption_secret(),
            current.key_no() + 1,
        )?;
        let mut keys = self.0.clone();
        keys.push(Arc::new(fresh));
        Ok(Self(keys))
    }

    /// These keys without any older than `oldest`.
    pub fn since(&self, oldest: u64) -> Self {
        let mut keys = self.0.clone();
        let current = self.current().key_no();
        keys.retain(|k| k.key_no() >= oldest.min(current));
        Self(keys)
    }

    fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(33 + 40 * self.0.len()));
        out.push(FORMAT);
        out.extend_from_slice(self.current().signing_secret().as_slice());
        for key in &self.0 {
            out.extend_from_slice(&key.key_no().to_be_bytes());
            out.extend_from_slice(key.encryption_secret().as_slice());
        }
        out
    }

    fn decode(stored: &[u8]) -> Option<Self> {
        let signing: &[u8; 32] = stored.get(1..33)?.try_into().ok()?;
        let (keys, rest) = stored.get(33..)?.as_chunks::<40>();
        if stored[0] != FORMAT || keys.is_empty() || !rest.is_empty() {
            return None;
        }
        let read = |key: &[u8; 40]| {
            let (key_no, secret) = key.split_at(8);
            let key_no = u64::from_be_bytes(key_no.try_into().ok()?);
            let key = Identity::from_secrets(signing, secret.try_into().ok()?, key_no).ok()?;
            Some(Arc::new(key))
        };
        keys.iter().map(read).collect::<Option<_>>().map(Self)
    }

    /// Uses the keys once, so ones that don't work are noticed before anything depends on them.
    fn check(&self) -> Result<()> {
        use plop_protocol::{ContentKey, Id, open_key, seal_key};
        let (identity, account) = (self.current(), Id::random());
        let id = identity.device_id();
        identity.statement(&account).verify(&account, &id)?;
        let route = Route {
            account,
            transfer: Id::random(),
            sender: id,
            destination: id,
            key_no: identity.key_no(),
        };
        let key = ContentKey::random();
        let opened = open_key(
            &route,
            identity,
            &seal_key(&route, &identity.enc_pub(), &key)?,
        )?;
        let manifest = Sealer::new(route.transfer, &key).seal_manifest(b"check");
        Sealer::new(route.transfer, &opened).open_manifest(&manifest)?;
        Ok(())
    }
}

/// The engine's own secrets in a store.
pub(crate) struct Vault(pub Arc<dyn SecretStore>);

impl Vault {
    /// Reads this device's keys back from the store, making them first if there are none.
    pub fn keys_or_new(&self) -> Result<Keys> {
        if let Some(keys) = self.keys()? {
            return Ok(keys);
        }
        self.save_keys(&Keys::generate())?;
        self.keys()?
            .ok_or_else(|| Error::Secrets("the new keys can't be read back".into()))
    }

    /// This device's keys; none when there aren't any that work.
    pub fn keys(&self) -> Result<Option<Keys>> {
        let stored = self.0.load(KEYS).map_err(Error::Secrets)?;
        Ok(stored
            .and_then(|stored| Keys::decode(&stored))
            .filter(|keys| keys.check().is_ok()))
    }

    pub fn save_keys(&self, keys: &Keys) -> Result<()> {
        self.0.save(KEYS, &keys.encode()).map_err(Error::Secrets)
    }

    pub fn token(&self) -> Result<Option<Zeroizing<String>>> {
        self.text(TOKEN)
    }

    pub fn save_token(&self, token: &str) -> Result<()> {
        self.0.save(TOKEN, token.as_bytes()).map_err(Error::Secrets)
    }

    pub fn link(&self) -> Result<Option<Zeroizing<String>>> {
        self.text(LINK)
    }

    pub fn save_link(&self, link: &str) -> Result<()> {
        self.0.save(LINK, link.as_bytes()).map_err(Error::Secrets)
    }

    pub fn forget_link(&self) -> Result<()> {
        self.0.delete(LINK).map_err(Error::Secrets)
    }

    pub fn forget_sign_in(&self) -> Result<()> {
        self.forget_link()?;
        self.0.delete(TOKEN).map_err(Error::Secrets)
    }

    pub fn forget_keys(&self) -> Result<()> {
        self.0.delete(KEYS).map_err(Error::Secrets)
    }

    fn text(&self, name: &str) -> Result<Option<Zeroizing<String>>> {
        let stored = self.0.load(name).map_err(Error::Secrets)?;
        stored
            .map(|bytes| String::from_utf8(bytes.to_vec()).map(Zeroizing::new))
            .transpose()
            .map_err(|_| Error::Secrets(format!("the stored {name} is damaged")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_stored_replaced_and_retired() {
        let vault = Vault(Arc::new(MemorySecrets::default()));
        assert!(vault.keys().unwrap().is_none());
        let first = vault.keys_or_new().unwrap();
        let again = vault.keys_or_new().unwrap();
        assert_eq!(first.current().device_id(), again.current().device_id());

        let second = first.with_new().unwrap();
        vault.save_keys(&second).unwrap();
        let loaded = vault.keys().unwrap().unwrap();
        assert_eq!(loaded.current().key_no(), 2);
        assert_eq!(loaded.current().device_id(), first.current().device_id());
        assert_eq!(
            loaded.number(1).unwrap().enc_pub(),
            first.current().enc_pub()
        );
        assert!(!loaded.since(2).has_old());
        assert!(loaded.since(1).has_old());
        assert_eq!(loaded.since(9).current().key_no(), 2, "the last one stays");
    }

    #[test]
    fn damaged_keys_count_as_none() {
        let store = MemorySecrets::default();
        let vault = Vault(Arc::new(store.clone()));
        let keys = vault.keys_or_new().unwrap().encode();
        for damaged in [&keys[..keys.len() - 1], &keys[..33], b"", b"\x02"] {
            store.save(KEYS, damaged).unwrap();
            assert!(vault.keys().unwrap().is_none());
        }
    }
}
