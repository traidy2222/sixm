//! Who a player is: an Ed25519 key made on their machine and kept in a
//! file, and the name they chose. No accounts anywhere: the public key is
//! the identity, and a server checks it by having the client sign a fresh
//! challenge.

use std::path::Path;

use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};

use crate::tls::{hex, unhex};
use crate::{Error, keyfile};

pub struct Identity {
    key: Ed25519KeyPair,
    pkcs8: Vec<u8>,
}

impl Identity {
    /// A new key.
    pub fn generate() -> Result<Identity, Error> {
        let doc = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| Error::Key("could not make a key".into()))?;
        Identity::from_pkcs8(doc.as_ref())
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Identity, Error> {
        let key = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|e| Error::Key(e.to_string()))?;
        Ok(Identity { key, pkcs8: pkcs8.to_vec() })
    }

    /// The key in `path`, or, when there is none, a new one written there.
    /// One that is there and can't be read is an error, not a new key.
    pub fn load_or_create(path: &Path) -> Result<Identity, Error> {
        if let Some(bytes) = keyfile::read(path)? {
            return Identity::from_pkcs8(&bytes);
        }
        let id = Identity::generate()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| Error::Io(e.to_string()))?;
        }
        if keyfile::write_new(path, &id.pkcs8)? {
            return Ok(id);
        }
        // Another program made one just now: that is the key.
        let bytes = keyfile::read(path)?.ok_or_else(|| Error::Io("the key file went away".into()))?;
        Identity::from_pkcs8(&bytes)
    }

    /// The key's PKCS#8 bytes (what [`Identity::load_or_create`] keeps).
    pub fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    /// The public key, hex.
    pub fn public_hex(&self) -> String {
        hex(self.key.public_key().as_ref())
    }

    /// `message` signed, hex.
    pub fn sign_hex(&self, message: &[u8]) -> String {
        hex(self.key.sign(message).as_ref())
    }
}

/// Whether `signature_hex` is `key_hex`'s signature of `message`.
pub fn verify(key_hex: &str, message: &[u8], signature_hex: &str) -> bool {
    let (Some(key), Some(sig)) = (unhex(key_hex), unhex(signature_hex)) else { return false };
    key.len() == 32 && UnparsedPublicKey::new(&ED25519, key).verify(message, &sig).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_and_checks() {
        let id = Identity::generate().unwrap();
        let sig = id.sign_hex(b"nonce");
        assert!(verify(&id.public_hex(), b"nonce", &sig));
        assert!(!verify(&id.public_hex(), b"other", &sig));
        let again = Identity::from_pkcs8(&id.pkcs8).unwrap();
        assert_eq!(again.public_hex(), id.public_hex());
    }

    #[test]
    fn the_same_key_comes_back_and_a_bad_file_is_left_alone() {
        let dir = keyfile::tests::folder("identity");
        let file = dir.join("in/identity.key");
        let made = Identity::load_or_create(&file).unwrap().public_hex();
        assert_eq!(Identity::load_or_create(&file).unwrap().public_hex(), made);
        std::fs::write(&file, b"not a key").unwrap();
        assert!(Identity::load_or_create(&file).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"not a key");
    }
}
