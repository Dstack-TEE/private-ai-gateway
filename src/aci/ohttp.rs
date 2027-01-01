//! The OHTTP E2EE (E2EE v3) gateway key, from the shared `aci-ohttp` crate.

pub use aci_ohttp::{
    KeyDerivationError, OhttpGatewayKey, E2EE_VERSION_V3, OHTTP_ENC_LEN, OHTTP_KEY_ALGO,
    OHTTP_REQUEST_HEADER_LEN,
};

use super::keys::KeyError;

impl From<KeyDerivationError> for KeyError {
    fn from(error: KeyDerivationError) -> Self {
        Self::Crypto(error.0)
    }
}
