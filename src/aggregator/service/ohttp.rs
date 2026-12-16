//! OHTTP E2EE (v3) checks that need the service clock and its replay record.

use super::AciService;
use crate::aci::ohttp::{OhttpGatewayKey, E2EE_VERSION_V3};

/// A sealed `Date` is accepted within this many seconds of the service clock.
pub const OHTTP_DATE_WINDOW_SECONDS: u64 = 300;

/// The sealed `Date` was missing, unreadable, or outside the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OhttpDateOutsideWindow {
    /// The service time, for the response's `Date`.
    pub now: u64,
}

impl AciService {
    /// The gateway key, while the service advertises E2EE v3.
    pub fn ohttp_gateway_key(&self) -> Option<&OhttpGatewayKey> {
        if !self
            .supported_e2ee_versions()
            .iter()
            .any(|version| version == E2EE_VERSION_V3)
        {
            return None;
        }
        self.keys.ohttp_gateway_key()
    }

    /// Check a sealed `Date` (Unix seconds) against the window. On success,
    /// returns when the request's replay record may be dropped.
    pub fn check_ohttp_date(&self, date: Option<u64>) -> Result<u64, OhttpDateOutsideWindow> {
        let now = self.clock.now_secs();
        match date {
            Some(date) if now.abs_diff(date) <= OHTTP_DATE_WINDOW_SECONDS => {
                Ok(date.saturating_add(OHTTP_DATE_WINDOW_SECONDS))
            }
            _ => Err(OhttpDateOutsideWindow { now }),
        }
    }

    /// Record `replay_id` in this process until `expires_at`. False when it is
    /// already recorded.
    pub fn claim_ohttp_replay(&self, replay_id: [u8; 32], expires_at: u64) -> bool {
        let now = self.clock.now_secs();
        let mut records = self
            .ohttp_replay
            .lock()
            .expect("OHTTP replay record poisoned");
        records.retain(|_, expiry| *expiry >= now);
        if records.contains_key(&replay_id) {
            return false;
        }
        records.insert(replay_id, expires_at);
        true
    }
}
