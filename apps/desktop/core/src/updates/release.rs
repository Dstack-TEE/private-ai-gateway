use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    time::Duration,
};

use pgp::{
    composed::{Deserializable, DetachedSignature, SignedPublicKey},
    types::KeyDetails,
};
use sha2::{Digest, Sha256};

use super::RELEASE_SIGNING_FINGERPRINT;

pub(super) const PUBLIC_KEY: &str = include_str!("../../../packaging/linux-signing-key.asc");
const CHECKSUMS: &str = "SHA256SUMS";
const SIGNATURE: &str = "SHA256SUMS.asc";
const MAX_CHECKSUM_BYTES: usize = 128 * 1024;
const MAX_SIGNATURE_BYTES: usize = 16 * 1024;
const MAX_ASSET_BYTES: usize = 256 * 1024 * 1024;

/// Stage authenticated release files in a caller-owned private directory.
pub(super) async fn stage(
    root: &str,
    asset: &str,
    installer_archive: Option<&str>,
    directory: &Path,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| "Could not initialize the update downloader")?;
    let mut checksums = Vec::new();
    let mut signature = Vec::new();
    download(&client, root, CHECKSUMS, MAX_CHECKSUM_BYTES, &mut checksums).await?;
    download(
        &client,
        root,
        SIGNATURE,
        MAX_SIGNATURE_BYTES,
        &mut signature,
    )
    .await?;
    let verified = VerifiedChecksums::new(
        PUBLIC_KEY,
        RELEASE_SIGNING_FINGERPRINT,
        &checksums,
        &signature,
    )?;
    let expected = verified.digest(asset)?;
    if let Some(archive) = installer_archive {
        // Installer names are shared by every release. Require the signed
        // list to name the archive for this version before running the script.
        verified.digest(archive)?;
    }
    let mut output =
        File::create(directory.join(asset)).map_err(|_| format!("Could not stage {asset}"))?;
    let actual = download(&client, root, asset, MAX_ASSET_BYTES, &mut output).await?;
    check_digest(asset, expected, actual)?;
    fs::write(directory.join(CHECKSUMS), checksums)
        .map_err(|_| format!("Could not stage {CHECKSUMS}"))?;
    Ok(())
}

async fn download(
    client: &reqwest::Client,
    root: &str,
    asset: &str,
    limit: usize,
    output: &mut impl Write,
) -> Result<[u8; 32], String> {
    let url = crate::endpoint(root, &[asset])?;
    let failed = || format!("Could not download {asset} from the target release");
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|_| failed())?
        .error_for_status()
        .map_err(|_| failed())?;
    let mut digest = Sha256::new();
    let mut remaining = limit;
    while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
        remaining = remaining
            .checked_sub(chunk.len())
            .ok_or_else(|| format!("{asset} exceeds the update download limit"))?;
        digest.update(&chunk);
        output
            .write_all(&chunk)
            .map_err(|_| format!("Could not stage {asset}"))?;
    }
    Ok(digest.finalize().into())
}

fn read_signing_key(public_key: &str, fingerprint: &str) -> Result<SignedPublicKey, String> {
    let (key, _) = SignedPublicKey::from_armor_single(public_key.as_bytes())
        .map_err(|_| "Could not read the compiled release signing key")?;
    if !key
        .fingerprint()
        .to_string()
        .eq_ignore_ascii_case(fingerprint)
    {
        return Err("The release signing key has an unexpected fingerprint".into());
    }
    Ok(key)
}

#[cfg(target_os = "linux")]
pub(super) fn rpm_key_package() -> Result<String, String> {
    let key = read_signing_key(PUBLIC_KEY, RELEASE_SIGNING_FINGERPRINT)?;
    Ok(legacy_rpm_package(&key))
}

#[cfg(target_os = "linux")]
fn legacy_rpm_package(key: &SignedPublicKey) -> String {
    // RPM 4 registers a virtual package using the v4 primary key's low
    // 32 bits and creation timestamp, both encoded in lowercase hex.
    let id = key.legacy_key_id();
    let short_id = hex::encode(&id.as_ref()[4..]);
    let created = key.created_at().as_secs();
    format!("gpg-pubkey-{short_id}-{created:08x}")
}

struct VerifiedChecksums<'a>(&'a str);

impl<'a> VerifiedChecksums<'a> {
    fn new(
        public_key: &str,
        fingerprint: &str,
        checksums: &'a [u8],
        signature: &[u8],
    ) -> Result<Self, String> {
        let key = read_signing_key(public_key, fingerprint)?;
        let (signature, _) = DetachedSignature::from_armor_single(signature)
            .map_err(|_| "Could not read the release checksum signature")?;
        // The primary key is offline. Only a subkey with a verified binding
        // (including the signing subkey's back signature) can sign releases.
        let signed = key.public_subkeys.iter().any(|subkey| {
            subkey.verify_bindings(&key.primary_key).is_ok()
                && signature.verify(subkey, checksums).is_ok()
        });
        if !signed {
            return Err("SHA256SUMS was not signed by the Private AI Proxy release key".into());
        }
        Ok(Self(
            std::str::from_utf8(checksums).map_err(|_| "SHA256SUMS is not UTF-8")?,
        ))
    }

    fn digest(&self, asset: &str) -> Result<[u8; 32], String> {
        let mut entries = self.0.lines().filter_map(|line| {
            let (hash, name) = line.split_once("  ")?;
            (name == asset).then_some(hash)
        });
        let invalid = || format!("SHA256SUMS must contain exactly one valid entry for {asset}");
        let mut digest = [0; 32];
        let hash = entries.next().ok_or_else(invalid)?;
        if entries.next().is_some() || hex::decode_to_slice(hash, &mut digest).is_err() {
            return Err(invalid());
        }
        Ok(digest)
    }
}

fn check_digest(asset: &str, expected: [u8; 32], actual: [u8; 32]) -> Result<(), String> {
    if actual != expected {
        return Err(format!("Checksum mismatch for {asset}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEY: &str = include_str!("fixtures/release-key.asc");
    const TEST_FINGERPRINT: &str = "BBFE7320C8F6B0B2B713E35AA9F79F57A579BEE7";
    const TEST_CHECKSUMS: &[u8] = include_bytes!("fixtures/SHA256SUMS");
    const TEST_SIGNATURE: &[u8] = include_bytes!("fixtures/SHA256SUMS.asc");
    const TEST_INSTALLER: &str = "install-private-ai-proxy.sh";
    const INSTALLER_BYTES: &[u8] = b"#!/bin/sh\nexit 0\n";

    #[cfg(target_os = "linux")]
    #[test]
    fn derives_the_rpm4_package_id_from_the_certificates_primary_key() {
        let key = read_signing_key(TEST_KEY, TEST_FINGERPRINT).unwrap();
        assert_eq!(legacy_rpm_package(&key), "gpg-pubkey-a579bee7-6b0b4a02");
    }

    #[test]
    fn verifies_the_release_signing_subkey() {
        let checksums =
            VerifiedChecksums::new(TEST_KEY, TEST_FINGERPRINT, TEST_CHECKSUMS, TEST_SIGNATURE)
                .unwrap();
        let expected = checksums.digest(TEST_INSTALLER).unwrap();
        check_digest(
            TEST_INSTALLER,
            expected,
            Sha256::digest(INSTALLER_BYTES).into(),
        )
        .unwrap();
    }

    #[test]
    fn rejects_untrusted_signatures_and_modified_checksum_lists() {
        let wrong_signature = include_bytes!("fixtures/wrong-key.asc");
        assert!(VerifiedChecksums::new(
            TEST_KEY,
            TEST_FINGERPRINT,
            TEST_CHECKSUMS,
            wrong_signature
        )
        .is_err());

        let mut modified = TEST_CHECKSUMS.to_vec();
        modified[0] ^= 1;
        assert!(
            VerifiedChecksums::new(TEST_KEY, TEST_FINGERPRINT, &modified, TEST_SIGNATURE).is_err()
        );
        assert!(VerifiedChecksums::new(
            TEST_KEY,
            RELEASE_SIGNING_FINGERPRINT,
            TEST_CHECKSUMS,
            TEST_SIGNATURE
        )
        .is_err());
    }

    #[test]
    fn rejects_modified_installers_and_missing_entries() {
        let checksums =
            VerifiedChecksums::new(TEST_KEY, TEST_FINGERPRINT, TEST_CHECKSUMS, TEST_SIGNATURE)
                .unwrap();
        let expected = checksums.digest(TEST_INSTALLER).unwrap();
        assert_eq!(
            check_digest(
                TEST_INSTALLER,
                expected,
                Sha256::digest(b"#!/bin/sh\nexit 1\n").into()
            )
            .unwrap_err(),
            "Checksum mismatch for install-private-ai-proxy.sh"
        );
        assert!(checksums.digest("install-private-ai-proxy.ps1").is_err());
    }

    #[test]
    fn compiled_certificate_matches_the_release_primary_and_has_a_bound_subkey() {
        let (key, _) = SignedPublicKey::from_armor_single(PUBLIC_KEY.as_bytes()).unwrap();
        assert!(key
            .fingerprint()
            .to_string()
            .eq_ignore_ascii_case(RELEASE_SIGNING_FINGERPRINT));
        assert!(key
            .public_subkeys
            .iter()
            .any(|subkey| subkey.verify_bindings(&key.primary_key).is_ok()));
    }
}
