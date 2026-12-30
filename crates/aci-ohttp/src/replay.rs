//! The record that serves each sealed request once (`spec/ohttp-e2ee.md` §6).

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};

use sha2::{Digest, Sha256};

use crate::key::{OHTTP_ENC_LEN, OHTTP_REQUEST_HEADER_LEN};

/// Replay id: SHA-256 of the key identifier and the request's HPKE `enc`.
pub fn replay_id(sealed: &[u8]) -> [u8; 32] {
    let enc = &sealed[OHTTP_REQUEST_HEADER_LEN..OHTTP_REQUEST_HEADER_LEN + OHTTP_ENC_LEN];
    let mut hash = Sha256::new();
    hash.update([sealed[0]]);
    hash.update(enc);
    hash.finalize().into()
}

/// Replay ids with their expiry. Each claim drops only the records that have
/// expired, oldest first, so a claim costs the same however many are held.
#[derive(Default)]
pub struct OhttpReplayRecord {
    ids: HashSet<[u8; 32]>,
    expiries: BinaryHeap<Reverse<(u64, [u8; 32])>>,
}

impl OhttpReplayRecord {
    /// Record `replay_id` until `expires_at`. False when it is already recorded.
    pub fn claim(&mut self, replay_id: [u8; 32], expires_at: u64, now: u64) -> bool {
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
