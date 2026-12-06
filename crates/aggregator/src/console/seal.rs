//! Seals secrets at rest (OAuth tokens) with `APP_SECRET_KEY`:
//! ChaCha20-Poly1305, a random 96-bit nonce prefixed to the ciphertext.

use anyhow::{Result, anyhow};
use chacha20poly1305::aead::Aead;
use chacha20poly1305::{ChaCha20Poly1305, Key, KeyInit, Nonce};

pub struct Sealer(ChaCha20Poly1305);

impl Sealer {
    pub fn new(key: &[u8; 32]) -> Self {
        Self(ChaCha20Poly1305::new(&Key::from(*key)))
    }

    pub fn seal(&self, plain: &str) -> Result<Vec<u8>> {
        let nonce: [u8; 12] = rand::random();
        let mut out = nonce.to_vec();
        out.extend(self.0.encrypt(&Nonce::from(nonce), plain.as_bytes()).map_err(|_| anyhow!("seal failed"))?);
        Ok(out)
    }

    pub fn open(&self, sealed: &[u8]) -> Result<String> {
        if sealed.len() < 12 {
            return Err(anyhow!("sealed value too short"));
        }
        let (nonce, ct) = sealed.split_at(12);
        let nonce: [u8; 12] = nonce.try_into().expect("12 bytes");
        let plain =
            self.0.decrypt(&Nonce::from(nonce), ct).map_err(|_| anyhow!("unseal failed (wrong APP_SECRET_KEY?)"))?;
        Ok(String::from_utf8(plain)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tamper() {
        let s = Sealer::new(&[7; 32]);
        let a = s.seal("token").unwrap();
        assert_ne!(a, s.seal("token").unwrap(), "fresh nonce each time");
        assert_eq!(s.open(&a).unwrap(), "token");
        let mut bad = a.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(s.open(&bad).is_err());
        assert!(Sealer::new(&[8; 32]).open(&a).is_err());
    }
}
