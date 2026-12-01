//! Signed update manifests.
//!
//! Each release carries `latest.json` and `latest.json.sig`: the manifest lists the
//! version and, per platform, the file to install with its size and SHA-256. The
//! signature is Ed25519 over the manifest's exact bytes, made with a key that never
//! leaves the release computer; the app only knows the public key. Without a valid
//! signature nothing is downloaded, a file whose size or hash differs is thrown away,
//! and only a version newer than the running one is offered (an old signed manifest
//! cannot bring an older, vulnerable version back).

use std::collections::BTreeMap;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Public key of the 2moon releases (hex), made with `cargo run -p moon-proto --example update-sign -- keygen`.
pub const RELEASE_PUBLIC_KEY: &str = "0340c73f9e8cf7b5bfe432e42ee075b72ead5e3d49d1f3a856f11b9808bb1e55";

/// Largest manifest accepted.
pub const MAX_MANIFEST: usize = 64 * 1024;
/// Largest update file accepted.
pub const MAX_FILE: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// "1.0.2"
    pub version: String,
    /// Release page, shown to the user.
    pub notes_url: String,
    /// Platform ("macos-arm64", "windows-x86_64", "linux-aarch64"...) -> file.
    #[serde(default)]
    pub files: BTreeMap<String, File>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct File {
    /// File name in the release (no path).
    pub name: String,
    pub size: u64,
    /// Lowercase hex.
    pub sha256: String,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum UpdateError {
    #[error("signature de la mise à jour invalide")]
    BadSignature,
    #[error("manifeste de mise à jour illisible")]
    BadManifest,
    #[error("fichier de mise à jour corrompu (taille ou empreinte différente)")]
    BadFile,
}

fn public_key(hex_key: &str) -> Result<VerifyingKey, UpdateError> {
    let b: [u8; 32] = hex::decode(hex_key).ok().and_then(|v| v.try_into().ok()).ok_or(UpdateError::BadSignature)?;
    VerifyingKey::from_bytes(&b).map_err(|_| UpdateError::BadSignature)
}

/// Checks `sig_hex` (the `.sig` file) over `manifest` with `key_hex`, then parses it.
/// Nothing in the manifest is trusted before this.
pub fn verify_manifest(manifest: &[u8], sig_hex: &str, key_hex: &str) -> Result<Manifest, UpdateError> {
    if manifest.len() > MAX_MANIFEST {
        return Err(UpdateError::BadManifest);
    }
    let sig: [u8; 64] = hex::decode(sig_hex.trim()).ok().and_then(|v| v.try_into().ok()).ok_or(UpdateError::BadSignature)?;
    public_key(key_hex)?.verify_strict(manifest, &Signature::from_bytes(&sig)).map_err(|_| UpdateError::BadSignature)?;
    let m: Manifest = serde_json::from_slice(manifest).map_err(|_| UpdateError::BadManifest)?;
    if parse_version(&m.version).is_none() || m.files.values().any(|f| !safe_name(&f.name) || f.size > MAX_FILE || f.sha256.len() != 64) {
        return Err(UpdateError::BadManifest);
    }
    Ok(m)
}

/// A plain file name: no path, nothing hidden.
fn safe_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 200 && !n.starts_with('.') && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
}

/// Checks a downloaded file against its manifest entry.
pub fn verify_file(entry: &File, data: &[u8]) -> Result<(), UpdateError> {
    let hash = hex::encode(Sha256::digest(data));
    if data.len() as u64 != entry.size || !hash.eq_ignore_ascii_case(&entry.sha256) {
        return Err(UpdateError::BadFile);
    }
    Ok(())
}

/// "1.2.3" -> (1, 2, 3).
pub fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.trim().trim_start_matches('v').split('.');
    let r = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    it.next().is_none().then_some(r)
}

/// `candidate` is strictly newer than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    matches!((parse_version(candidate), parse_version(current)), (Some(a), Some(b)) if a > b)
}

// ------------------------------------------------------------ release side

/// A new signing key: (secret hex, public hex).
pub fn generate_key() -> (String, String) {
    let secret: [u8; 32] = rand::random();
    let k = SigningKey::from_bytes(&secret);
    (hex::encode(secret), hex::encode(k.verifying_key().to_bytes()))
}

/// The `.sig` file of `manifest` (hex).
pub fn sign(manifest: &[u8], secret_hex: &str) -> Result<String, UpdateError> {
    let secret: [u8; 32] = hex::decode(secret_hex.trim()).ok().and_then(|v| v.try_into().ok()).ok_or(UpdateError::BadSignature)?;
    Ok(hex::encode(SigningKey::from_bytes(&secret).sign(manifest).to_bytes()))
}

/// Public key (hex) of a secret key (hex).
pub fn public_of(secret_hex: &str) -> Result<String, UpdateError> {
    let secret: [u8; 32] = hex::decode(secret_hex.trim()).ok().and_then(|v| v.try_into().ok()).ok_or(UpdateError::BadSignature)?;
    Ok(hex::encode(SigningKey::from_bytes(&secret).verifying_key().to_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(version: &str, data: &[u8]) -> Vec<u8> {
        let mut files = BTreeMap::new();
        files.insert("macos-arm64".to_string(), File { name: format!("2moon-v{version}-macos-arm64.dmg"), size: data.len() as u64, sha256: hex::encode(Sha256::digest(data)) });
        serde_json::to_vec(&Manifest { version: version.into(), notes_url: "https://github.com/RM4Y/2moon/releases".into(), files }).unwrap()
    }

    #[test]
    fn signed_manifest_and_file_are_accepted() {
        let (secret, public) = generate_key();
        let m = manifest("1.0.2", b"app");
        let sig = sign(&m, &secret).unwrap();
        let parsed = verify_manifest(&m, &sig, &public).unwrap();
        assert_eq!(parsed.version, "1.0.2");
        assert_eq!(verify_file(&parsed.files["macos-arm64"], b"app"), Ok(()));
    }

    #[test]
    fn anything_else_is_refused() {
        let (secret, public) = generate_key();
        let (_, other_public) = generate_key();
        let m = manifest("1.0.2", b"app");
        let sig = sign(&m, &secret).unwrap();
        // Another key, a changed manifest, a damaged or missing signature.
        assert_eq!(verify_manifest(&m, &sig, &other_public), Err(UpdateError::BadSignature));
        let mut tampered = m.clone();
        let i = tampered.iter().position(|&b| b == b'2').unwrap();
        tampered[i] = b'9';
        assert_eq!(verify_manifest(&tampered, &sig, &public), Err(UpdateError::BadSignature));
        assert_eq!(verify_manifest(&m, &sig[..120], &public), Err(UpdateError::BadSignature));
        assert_eq!(verify_manifest(&m, "", &public), Err(UpdateError::BadSignature));
        // A file that is not the signed one.
        let parsed = verify_manifest(&m, &sig, &public).unwrap();
        assert_eq!(verify_file(&parsed.files["macos-arm64"], b"evil"), Err(UpdateError::BadFile));
        assert_eq!(verify_file(&parsed.files["macos-arm64"], b"ap"), Err(UpdateError::BadFile));
    }

    #[test]
    fn signed_but_unsafe_names_are_refused() {
        let (secret, public) = generate_key();
        let mut files = BTreeMap::new();
        files.insert("macos-arm64".to_string(), File { name: "../../evil".into(), size: 1, sha256: "0".repeat(64) });
        let m = serde_json::to_vec(&Manifest { version: "1.0.2".into(), notes_url: String::new(), files }).unwrap();
        let sig = sign(&m, &secret).unwrap();
        assert_eq!(verify_manifest(&m, &sig, &public), Err(UpdateError::BadManifest));
    }

    #[test]
    fn only_newer_versions() {
        assert!(is_newer("1.0.2", "1.0.1"));
        assert!(is_newer("1.10.0", "1.9.9"));
        assert!(is_newer("v2.0.0", "1.9.9"));
        assert!(!is_newer("1.0.1", "1.0.1"));
        assert!(!is_newer("1.0.0", "1.0.1"), "no downgrade");
        assert!(!is_newer("1.0", "0.9.0"));
        assert!(!is_newer("1.0.2-beta", "1.0.1"));
    }

    #[test]
    fn the_embedded_key_is_valid() {
        assert!(public_key(RELEASE_PUBLIC_KEY).is_ok(), "set RELEASE_PUBLIC_KEY");
    }
}
