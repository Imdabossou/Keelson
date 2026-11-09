//! Encryption at rest for secrets the server must be able to read back, such as authenticator keys.
//! Everything else sensitive (passwords, tokens) is hashed and cannot be read back at all.
use crate::error::{AppError, Result};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use rand::Rng;

#[derive(Clone)]
pub struct Vault(Option<[u8; 32]>);

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() { "Vault(set)" } else { "Vault(unset)" })
    }
}

impl Vault {
    /// The key is 64 hex characters. `openssl rand -hex 32` makes one.
    pub fn from_hex(key: Option<&str>) -> anyhow::Result<Self> {
        let Some(key) = key.filter(|k| !k.is_empty()) else { return Ok(Vault(None)) };
        let bytes = hex::decode(key).map_err(|_| anyhow::anyhow!("ENCRYPTION_KEY must be 64 hex characters"))?;
        let arr: [u8; 32] = bytes.try_into().map_err(|_| anyhow::anyhow!("ENCRYPTION_KEY must be 64 hex characters"))?;
        Ok(Vault(Some(arr)))
    }

    fn key(&self) -> Result<&[u8; 32]> {
        self.0.as_ref().ok_or_else(|| AppError::Rule("This needs ENCRYPTION_KEY to be set on the server. Ask your administrator.".into()))
    }

    pub fn encrypt(&self, plain: &str) -> Result<String> {
        let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*self.key()?));
        let mut nonce = [0u8; 12];
        rand::rng().fill_bytes(&mut nonce);
        let ct = cipher.encrypt(&Nonce::from(nonce), plain.as_bytes()).map_err(|_| anyhow::anyhow!("encrypt failed"))?;
        Ok(format!("{}:{}", hex::encode(nonce), hex::encode(ct)))
    }

    pub fn decrypt(&self, stored: &str) -> Result<String> {
        let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*self.key()?));
        let (n, c) = stored.split_once(':').ok_or_else(|| anyhow::anyhow!("bad ciphertext"))?;
        let nonce = hex::decode(n).map_err(|_| anyhow::anyhow!("bad nonce"))?;
        let nonce: [u8; 12] = nonce.try_into().map_err(|_| AppError::Internal(anyhow::anyhow!("bad nonce length")))?;
        let ct = hex::decode(c).map_err(|_| anyhow::anyhow!("bad ciphertext"))?;
        let plain = cipher.decrypt(&Nonce::from(nonce), ct.as_ref()).map_err(|_| anyhow::anyhow!("decrypt failed: was ENCRYPTION_KEY changed?"))?;
        Ok(String::from_utf8(plain).map_err(|_| anyhow::anyhow!("bad plaintext"))?)
    }
}

#[cfg(test)]
mod tests {
    use super::Vault;

    #[test]
    fn round_trips_and_detects_tampering_and_wrong_keys() {
        let v = Vault::from_hex(Some(&"ab".repeat(32))).unwrap();
        let a = v.encrypt("secret").unwrap();
        assert_ne!(a, v.encrypt("secret").unwrap(), "a fresh nonce each time");
        assert_eq!(v.decrypt(&a).unwrap(), "secret");
        let mut bad = a.clone();
        let last = bad.pop().unwrap();
        bad.push(if last == '0' { '1' } else { '0' });
        assert!(v.decrypt(&bad).is_err());
        let other = Vault::from_hex(Some(&"cd".repeat(32))).unwrap();
        assert!(other.decrypt(&a).is_err());
        assert!(Vault::from_hex(Some("short")).is_err());
        assert!(Vault::from_hex(None).unwrap().encrypt("x").is_err());
    }

    #[test]
    fn values_stored_before_the_aes_gcm_upgrade_still_decrypt() {
        // Made by aes-gcm 0.10.3 with key ab*32 and nonce 03*12.
        let old = "030303030303030303030303:c4498310e51fa1ff37891d435eb7506008cb1cbb8702c567e5d05e14a1603ee2";
        let v = Vault::from_hex(Some(&"ab".repeat(32))).unwrap();
        assert_eq!(v.decrypt(old).unwrap(), "JBSWY3DPEHPK3PXP");
        assert!(v.decrypt("0303:00").is_err(), "short nonce is refused");
    }
}
