//! Release signing for probe self-update, compatible with minisign
//! (prehashed Ed25519, `ED`), so `minisign -V` verifies what this signs.
//!
//! The secret is a hex string of the 8-byte key id followed by the 32-byte
//! Ed25519 seed, kept only in CI secrets. The public key goes into probe
//! builds as `BGS_RELEASE_PUBKEY`.

use std::path::Path;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use bgs_proto::v2::{Release, ReleaseAsset};
use blake2::Digest as _;
use ed25519_dalek::{Signer, SigningKey};
use sha2::Sha256;

pub struct Key {
    id: [u8; 8],
    sk: SigningKey,
}

impl Key {
    pub fn generate() -> Self {
        let id: [u8; 8] = rand::random();
        let seed: [u8; 32] = rand::random();
        Self { id, sk: SigningKey::from_bytes(&seed) }
    }

    pub fn from_secret(hex_secret: &str) -> Result<Self> {
        let raw = hex::decode(hex_secret.trim()).context("secret must be hex")?;
        if raw.len() != 40 {
            bail!("secret must be 40 bytes (8-byte key id + 32-byte seed), got {}", raw.len());
        }
        let id: [u8; 8] = raw[..8].try_into().expect("8 bytes");
        let seed: [u8; 32] = raw[8..].try_into().expect("32 bytes");
        Ok(Self { id, sk: SigningKey::from_bytes(&seed) })
    }

    pub fn secret(&self) -> String {
        let mut raw = self.id.to_vec();
        raw.extend_from_slice(self.sk.as_bytes());
        hex::encode(raw)
    }

    /// The minisign public key, base64 (the second line of a `.pub` file).
    pub fn public(&self) -> String {
        let mut raw = b"Ed".to_vec();
        raw.extend_from_slice(&self.id);
        raw.extend_from_slice(self.sk.verifying_key().as_bytes());
        B64.encode(raw)
    }

    /// A `.minisig` file's contents.
    pub fn sign(&self, data: &[u8], trusted_comment: &str) -> String {
        let sig = self.sk.sign(&blake2::Blake2b512::digest(data)).to_bytes();
        let mut line = b"ED".to_vec();
        line.extend_from_slice(&self.id);
        line.extend_from_slice(&sig);
        let mut global = sig.to_vec();
        global.extend_from_slice(trusted_comment.as_bytes());
        let global = self.sk.sign(&global).to_bytes();
        format!(
            "untrusted comment: signature from bgs-tools\n{}\ntrusted comment: {trusted_comment}\n{}\n",
            B64.encode(line),
            B64.encode(global)
        )
    }
}

/// Signs each `(target, file)` and returns the release manifest the
/// aggregator serves to probes. Asset URLs are `<base_url>/<file name>`.
pub fn manifest(key: &Key, version: &str, base_url: &str, files: &[(String, &Path)]) -> Result<Release> {
    let mut assets = Vec::new();
    for (target, path) in files {
        let bin = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        let name = path.file_name().and_then(|n| n.to_str()).context("file name")?;
        let minisig = key.sign(&bin, &format!("bgs-probe {version} {target}"));
        std::fs::write(path.with_extension("minisig"), &minisig)?;
        assets.push(ReleaseAsset {
            target: target.clone(),
            url: format!("{}/{name}", base_url.trim_end_matches('/')),
            sha256: hex::encode(Sha256::digest(&bin)),
            minisig,
        });
    }
    Ok(Release { version: version.into(), assets })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minisign_compatible_round_trip() {
        let key = Key::generate();
        let again = Key::from_secret(&key.secret()).unwrap();
        assert_eq!(again.public(), key.public());
        let sig = key.sign(b"binary", "bgs-probe 2.1.0 x86_64-unknown-linux-musl");
        let pk = minisign_verify::PublicKey::from_base64(&key.public()).unwrap();
        let s = minisign_verify::Signature::decode(&sig).unwrap();
        pk.verify(b"binary", &s, false).unwrap();
        assert_eq!(s.trusted_comment(), "bgs-probe 2.1.0 x86_64-unknown-linux-musl");
        assert!(pk.verify(b"other", &s, false).is_err());
        assert!(Key::from_secret("abcd").is_err());
    }
}
