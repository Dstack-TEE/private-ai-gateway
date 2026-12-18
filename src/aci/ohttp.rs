//! The OHTTP E2EE (E2EE v3) gateway key: one X-Wing key configuration with a
//! single HKDF-SHA256 / AES-256-GCM suite (`spec/ohttp-e2ee.md` §2.1).

use ohttp::hpke::{Aead, Kdf, Kem};
use ohttp::{KeyConfig, Server, SymmetricSuite};
use sha2::{Digest, Sha256};

use super::keys::KeyError;
use super::types::KeyedPublicKey;

/// The `supported_e2ee_versions` entry for OHTTP E2EE.
pub const E2EE_VERSION_V3: &str = "3";
/// Keyset `algo` of the gateway key.
pub const OHTTP_KEY_ALGO: &str = "ohttp-mlkem768-x25519-hkdf-sha256-aes-256-gcm";

const KEM: Kem = Kem::XWing;
const SUITE: SymmetricSuite = SymmetricSuite::new(Kdf::HkdfSha256, Aead::Aes256Gcm);
/// Key identifier, KEM, KDF and AEAD: the header every sealed request starts with.
pub const OHTTP_REQUEST_HEADER_LEN: usize = 7;

/// A gateway key derived from a 32-byte seed, with its keyset entry.
pub struct OhttpGatewayKey {
    key_id: String,
    ohttp_key_id: u8,
    server: Server,
    encoded_config: Vec<u8>,
}

impl OhttpGatewayKey {
    /// Derive the key pair from `seed` (X-Wing `DeriveKeyPair`).
    pub fn derive(key_id: impl Into<String>, seed: &[u8; 32]) -> Result<Self, KeyError> {
        let derive = |ohttp_key_id| {
            KeyConfig::derive(ohttp_key_id, KEM, vec![SUITE], seed)
                .map_err(|e| KeyError::Crypto(format!("OHTTP key derivation failed: {e}")))
        };
        // The OHTTP key identifier is the first byte of SHA-256 over the public key,
        // so a new key gets a new identifier (barring a 1-in-256 collision).
        let public_key = derive(0)?
            .encoded_public_key()
            .map_err(|e| KeyError::Crypto(format!("OHTTP key encoding failed: {e}")))?;
        let ohttp_key_id = Sha256::digest(&public_key)[0];
        let config = derive(ohttp_key_id)?;
        // `derive` drops suites the backend cannot run; the suite is the whole key.
        if config.symmetric() != [SUITE] {
            return Err(KeyError::Crypto(
                "OHTTP backend does not support HKDF-SHA256 / AES-256-GCM".to_string(),
            ));
        }
        let encoded_config = config
            .encode()
            .map_err(|e| KeyError::Crypto(format!("OHTTP key encoding failed: {e}")))?;
        let server = Server::new(config)
            .map_err(|e| KeyError::Crypto(format!("OHTTP gateway setup failed: {e}")))?;
        Ok(Self {
            key_id: key_id.into(),
            ohttp_key_id,
            server,
            encoded_config,
        })
    }

    /// The keyset entry: `public_key` is the hex RFC 9458 §3.1 key configuration.
    pub fn keyed_public_key(&self) -> KeyedPublicKey {
        KeyedPublicKey {
            key_id: self.key_id.clone(),
            algo: OHTTP_KEY_ALGO.to_string(),
            public_key_hex: hex::encode(&self.encoded_config),
        }
    }

    /// The RFC 9458 §3.1 key configuration.
    pub fn encoded_config(&self) -> &[u8] {
        &self.encoded_config
    }

    /// The header a request sealed to this key starts with.
    pub fn request_header(&self) -> [u8; OHTTP_REQUEST_HEADER_LEN] {
        let mut header = [0; OHTTP_REQUEST_HEADER_LEN];
        header[0] = self.ohttp_key_id;
        header[1..3].copy_from_slice(&u16::from(KEM).to_be_bytes());
        header[3..5].copy_from_slice(&u16::from(SUITE.kdf()).to_be_bytes());
        header[5..7].copy_from_slice(&u16::from(SUITE.aead()).to_be_bytes());
        header
    }

    /// Length of the HPKE encapsulated key (`enc`) that follows the header.
    pub fn enc_len(&self) -> usize {
        KEM.n_enc()
    }

    /// The decapsulating server for this key.
    pub fn server(&self) -> Server {
        self.server.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_configuration_matches_the_profile() {
        let key = OhttpGatewayKey::derive("k", &[7; 32]).unwrap();
        let config = key.encoded_config();
        // key id, KEM, 1216-byte X-Wing key, one suite.
        assert_eq!(config.len(), 1 + 2 + 1216 + 2 + 4);
        let id = Sha256::digest(&config[3..1219])[0];
        assert_eq!(config[..3], [id, 0x64, 0x7a]);
        assert_eq!(config[1219..], [0x00, 0x04, 0x00, 0x01, 0x00, 0x02]);
        assert_eq!(key.request_header(), [id, 0x64, 0x7a, 0, 1, 0, 2]);
        // A different key gets a different identifier.
        let other = OhttpGatewayKey::derive("k", &[8; 32]).unwrap();
        assert_ne!(other.encoded_config()[0], id);
        // Derivation is deterministic, so every replica serves the same key.
        let again = OhttpGatewayKey::derive("k", &[7; 32]).unwrap();
        assert_eq!(again.encoded_config(), config);
        assert_eq!(key.keyed_public_key().public_key_hex, hex::encode(config));
    }
}
