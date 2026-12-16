//! OHTTP E2EE (v3) checks that need the service clock and its replay record.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};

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
        self.ohttp_replay
            .lock()
            .expect("OHTTP replay record poisoned")
            .claim(replay_id, expires_at, now)
    }
}

/// Replay ids with their expiry. Each claim drops only the records that have
/// expired, oldest first, so a claim costs the same however many are held.
#[derive(Default)]
pub(super) struct OhttpReplayRecord {
    ids: HashSet<[u8; 32]>,
    expiries: BinaryHeap<Reverse<(u64, [u8; 32])>>,
}

impl OhttpReplayRecord {
    fn claim(&mut self, replay_id: [u8; 32], expires_at: u64, now: u64) -> bool {
        while let Some(Reverse((expiry, id))) = self.expiries.peek().copied() {
            if expiry >= now {
                break;
            }
            self.expiries.pop();
            self.ids.remove(&id);
        }
        if !self.ids.insert(replay_id) {
            return false;
        }
        self.expiries.push(Reverse((expires_at, replay_id)));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::OhttpReplayRecord;

    #[test]
    fn a_replay_id_is_refused_until_it_expires() {
        let mut record = OhttpReplayRecord::default();
        assert!(record.claim([1; 32], 100, 0));
        assert!(!record.claim([1; 32], 100, 50));
        assert!(!record.claim([1; 32], 100, 100));
        assert!(record.claim([2; 32], 400, 101));
        assert!(record.claim([1; 32], 500, 101));
    }
}
