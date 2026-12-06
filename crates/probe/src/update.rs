//! Self-update.
//!
//! The aggregator only says where a newer release is; it cannot make a probe
//! run anything not signed with the release key compiled into the probe.
//! Hardened units mount the install directory read-only, so updates are
//! staged in a writable state directory (systemd `StateDirectory=`) and the
//! installed binary hands over to a staged one that is newer and verifies:
//!
//! ```text
//! /opt/bangumi-status/probe  ──exec──►  $STATE_DIRECTORY/bgs-probe  (if newer + signed)
//! ```
//!
//! A trusted comment of exactly `bgs-probe <version> <target>` is required,
//! so an old signed binary cannot be replayed under a newer version label.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use bgs_proto::v2::{Release, ReleaseAsset};
use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const STAGED: &str = "bgs-probe";
const STAGED_META: &str = "bgs-probe.json";
/// Set on the staged process, so it never hands over again.
const HANDED_OVER: &str = "BGS_PROBE_STAGED";
const MAX_SIZE: usize = 64 << 20;
const RETRY_AFTER: Duration = Duration::from_secs(3600);

/// The release public key (minisign, base64), embedded by release builds.
pub fn public_key() -> Option<PublicKey> {
    let b64 = option_env!("BGS_RELEASE_PUBKEY")?.trim();
    PublicKey::from_base64(b64).ok()
}

/// What was verified when an update was staged; re-verified before every
/// handover.
#[derive(Debug, Serialize, Deserialize)]
struct StagedMeta {
    version: String,
    target: String,
    sha256: String,
    minisig: String,
}

pub struct Updater {
    key: Option<PublicKey>,
    state_dir: Option<PathBuf>,
    /// Why updates are off, if they are.
    disabled: Option<&'static str>,
    client: reqwest::Client,
    tried: Option<(String, Instant)>,
    announced: Option<String>,
}

impl Updater {
    pub fn new(auto_update: bool) -> Result<Self> {
        let key = public_key();
        let disabled = if !auto_update {
            Some("AUTO_UPDATE is off")
        } else if key.is_none() {
            Some("this build has no release key")
        } else if in_container() {
            Some("running in a container (pull the new image instead)")
        } else {
            None
        };
        Ok(Self {
            key,
            state_dir: state_dir(),
            disabled,
            client: crate::http_client(Duration::from_secs(15), true)?,
            tried: None,
            announced: None,
        })
    }

    /// Execs a staged binary when it is newer than this one and verifies.
    /// Returns only if there is nothing to hand over to.
    pub fn hand_over(&self) {
        if self.disabled.is_some() || std::env::var_os(HANDED_OVER).is_some() {
            return;
        }
        let (Some(key), Some(dir)) = (&self.key, &self.state_dir) else { return };
        let staged = dir.join(STAGED);
        let Ok(raw) = std::fs::read(dir.join(STAGED_META)) else { return };
        let res = (|| -> Result<()> {
            let meta: StagedMeta = serde_json::from_slice(&raw)?;
            if !newer(&meta.version) || meta.target != crate::TARGET {
                return Ok(());
            }
            let bin = std::fs::read(&staged).context("read staged binary")?;
            verify(key, &bin, &meta.version, &meta.sha256, &meta.minisig)?;
            tracing::info!(from = crate::VERSION, to = meta.version, path = %staged.display(), "handing over to the staged release");
            exec(&staged)
        })();
        if let Err(err) = res {
            tracing::warn!(err = format!("{err:#}"), "ignoring staged release");
        }
    }

    /// Downloads, verifies and stages `latest` when it is newer, then hands
    /// over to it. Failures are logged and retried at most hourly.
    pub async fn offer(&mut self, latest: &Release) {
        if !newer(&latest.version) {
            return;
        }
        if let Some(why) = self.disabled {
            if self.announced.as_deref() != Some(latest.version.as_str()) {
                tracing::info!(
                    current = crate::VERSION,
                    latest = latest.version,
                    why,
                    "a newer probe release is available"
                );
                self.announced = Some(latest.version.clone());
            }
            return;
        }
        if let Some((v, at)) = &self.tried
            && v == &latest.version
            && at.elapsed() < RETRY_AFTER
        {
            return;
        }
        self.tried = Some((latest.version.clone(), Instant::now()));
        match self.stage(latest).await {
            Ok(path) => {
                tracing::info!(from = crate::VERSION, to = latest.version, "update verified; restarting into it");
                if let Err(err) = exec(&path) {
                    tracing::error!(err = format!("{err:#}"), "could not start the staged release");
                }
            }
            Err(err) => tracing::warn!(version = latest.version, err = format!("{err:#}"), "self-update failed"),
        }
    }

    async fn stage(&self, latest: &Release) -> Result<PathBuf> {
        let key = self.key.as_ref().context("no release key")?;
        let dir =
            self.state_dir.as_ref().context("no writable state directory (set StateDirectory= or BGS_STATE_DIR)")?;
        let asset: &ReleaseAsset = latest
            .assets
            .iter()
            .find(|a| a.target == crate::TARGET)
            .with_context(|| format!("release {} has no {} build", latest.version, crate::TARGET))?;
        let mut res = self
            .client
            .get(&asset.url)
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .context("download")?
            .error_for_status()?;
        let mut bin = Vec::new();
        while let Some(chunk) = res.chunk().await.context("download")? {
            if bin.len() + chunk.len() > MAX_SIZE {
                bail!("release binary larger than {MAX_SIZE} bytes");
            }
            bin.extend_from_slice(&chunk);
        }
        verify(key, &bin, &latest.version, &asset.sha256, &asset.minisig)?;

        std::fs::create_dir_all(dir)?;
        let path = dir.join(STAGED);
        write_atomic(&path, &bin, 0o755)?;
        let meta = StagedMeta {
            version: latest.version.clone(),
            target: crate::TARGET.into(),
            sha256: asset.sha256.clone(),
            minisig: asset.minisig.clone(),
        };
        write_atomic(&dir.join(STAGED_META), &serde_json::to_vec_pretty(&meta)?, 0o644)?;
        Ok(path)
    }
}

/// Checks the digest, the signature and that the signed comment names this
/// version and target.
fn verify(key: &PublicKey, bin: &[u8], version: &str, sha256: &str, minisig: &str) -> Result<()> {
    let digest = hex::encode(Sha256::digest(bin));
    if !digest.eq_ignore_ascii_case(sha256.trim()) {
        bail!("sha256 mismatch: got {digest}, want {sha256}");
    }
    let sig = Signature::decode(minisig).map_err(|e| anyhow::anyhow!("bad signature file: {e}"))?;
    key.verify(bin, &sig, false).map_err(|e| anyhow::anyhow!("signature rejected: {e}"))?;
    let want = format!("bgs-probe {version} {}", crate::TARGET);
    if sig.trusted_comment().trim() != want {
        bail!("signed comment {:?} does not match {want:?}", sig.trusted_comment());
    }
    Ok(())
}

/// Whether `version` is newer than this build.
pub fn newer(version: &str) -> bool {
    match (semver::Version::parse(version), semver::Version::parse(crate::VERSION)) {
        (Ok(v), Ok(me)) => v > me,
        _ => false,
    }
}

fn state_dir() -> Option<PathBuf> {
    // systemd may pass several, colon-separated.
    let from_env = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.split(':').next().map(PathBuf::from))
            .filter(|p| !p.as_os_str().is_empty())
    };
    from_env("BGS_STATE_DIR")
        .or_else(|| from_env("STATE_DIRECTORY"))
        .or_else(|| std::env::current_exe().ok()?.parent().map(Path::to_path_buf))
}

fn in_container() -> bool {
    Path::new("/.dockerenv").exists() || std::env::var_os("BGS_IN_CONTAINER").is_some()
}

fn write_atomic(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(mode);
    let mut f = opts.open(&tmp).with_context(|| format!("write {}", tmp.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("install {}", path.display()))?;
    Ok(())
}

/// Replaces this process with `path`, keeping arguments and environment.
fn exec(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(path).args(std::env::args_os().skip(1)).env(HANDED_OVER, "1").exec();
        // systemd mounts a DynamicUser= unit's StateDirectory noexec; the
        // unit needs ExecPaths= for it (setup-probe.sh writes that).
        let hint = if err.kind() == std::io::ErrorKind::PermissionDenied {
            "; the directory is probably mounted noexec: add ExecPaths=<that directory> to the unit, \
             or rerun setup-probe.sh, which does"
        } else {
            ""
        };
        Err(err).with_context(|| format!("exec {}{hint}", path.display()))
    }
    #[cfg(not(unix))]
    {
        bail!("self-update is only supported on unix ({})", path.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as B64;
    use ed25519_dalek::Signer;

    // minisign-verify's own test vector (prehashed signature over "test").
    const PK: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";

    /// A minisign key pair and signer (prehashed "ED" signatures), as
    /// `bgs-tools sign-release` produces them.
    struct Key {
        id: [u8; 8],
        sk: ed25519_dalek::SigningKey,
    }

    impl Key {
        fn new(seed: u8) -> Self {
            Self { id: [seed; 8], sk: ed25519_dalek::SigningKey::from_bytes(&[seed; 32]) }
        }

        fn public(&self) -> PublicKey {
            let mut raw = b"Ed".to_vec();
            raw.extend_from_slice(&self.id);
            raw.extend_from_slice(self.sk.verifying_key().as_bytes());
            PublicKey::from_base64(&B64.encode(raw)).unwrap()
        }

        fn sign(&self, data: &[u8], trusted: &str) -> String {
            use blake2::Digest as _;
            let sig = self.sk.sign(&blake2::Blake2b512::digest(data)).to_bytes();
            let mut line1 = b"ED".to_vec();
            line1.extend_from_slice(&self.id);
            line1.extend_from_slice(&sig);
            let mut global = sig.to_vec();
            global.extend_from_slice(trusted.as_bytes());
            let global = self.sk.sign(&global).to_bytes();
            format!(
                "untrusted comment: test\n{}\ntrusted comment: {trusted}\n{}\n",
                B64.encode(line1),
                B64.encode(global)
            )
        }
    }

    #[test]
    fn accepts_only_a_signature_for_this_version_and_target() {
        let key = Key::new(7);
        let bin = b"#!new probe binary";
        let digest = hex::encode(Sha256::digest(bin));
        let comment = format!("bgs-probe 2.9.0 {}", crate::TARGET);
        let good = key.sign(bin, &comment);
        verify(&key.public(), bin, "2.9.0", &digest, &good).unwrap();

        // An old signed binary relabelled as a newer version.
        let err = verify(&key.public(), bin, "3.0.0", &digest, &good).unwrap_err();
        assert!(err.to_string().contains("does not match"), "{err}");
        // A build for another platform.
        let other = key.sign(bin, "bgs-probe 2.9.0 riscv64gc-unknown-linux-musl");
        assert!(verify(&key.public(), bin, "2.9.0", &digest, &other).is_err());
        // A key the probe does not trust.
        let err = verify(&Key::new(9).public(), bin, "2.9.0", &digest, &good).unwrap_err();
        assert!(err.to_string().contains("signature rejected"), "{err}");
        // A tampered binary with a matching digest claim cannot exist, but a
        // tampered one with the original digest is caught first.
        assert!(verify(&key.public(), b"#!evil", "2.9.0", &digest, &good).is_err());
    }

    #[test]
    fn version_comparison() {
        assert!(newer("99.0.0"));
        assert!(!newer(crate::VERSION));
        assert!(!newer("0.0.1"));
        assert!(!newer("garbage"));
    }

    #[test]
    fn rejects_digest_and_signature_mismatches() {
        let key = PublicKey::from_base64(PK).unwrap();
        let err = verify(&key, b"test", "2.0.1", "00", "x").unwrap_err();
        assert!(err.to_string().contains("sha256 mismatch"));
        let digest = hex::encode(Sha256::digest(b"test"));
        let err = verify(&key, b"test", "2.0.1", &digest, "not a signature").unwrap_err();
        assert!(err.to_string().contains("bad signature file"), "{err}");
    }
}
