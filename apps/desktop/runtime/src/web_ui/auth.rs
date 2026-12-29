//! The sign-in password and browser sessions for the web UI.
//!
//! Signing in sets a random token in an `HttpOnly` cookie; the page never sees
//! it. The service keeps only a [`Verifier`] of the token and the password, in
//! memory and in `local-state.json`, so a session outlives a service restart
//! or upgrade but not the password it was opened with, as in code-server and
//! Jupyter Server. A session does not time out: it lasts until the browser
//! signs out, the password changes, or the service drops it (see
//! [`MAX_SESSIONS`]). A per-client rate limit bounds sign-in attempts and other
//! unauthenticated requests.

use std::sync::{Arc, Mutex};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, KeyInit, Mac};
use rand::{rngs::SysRng, TryRng};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use super::password::Secret;
use crate::local_state::LocalState;

/// Signing in beyond this many sessions ends the least recently used one.
const MAX_SESSIONS: usize = 16;

/// HMAC-SHA256 of the password, keyed by the session's 256-bit token. Without
/// the token it reveals neither, not even to an offline password guess.
type Verifier = [u8; 32];

pub struct Auth {
    /// Never held across file I/O, so requests are not kept waiting for it.
    state: Mutex<State>,
    saved: Arc<LocalState>,
}

#[derive(Default)]
struct State {
    /// What signs a browser in, when set.
    password: Option<Secret>,
    /// Least recently used first.
    sessions: Vec<Verifier>,
    /// How often [`Auth::revoke_all`] ran.
    revocations: u64,
}

impl Auth {
    pub fn new(saved: Arc<LocalState>) -> Self {
        Self {
            state: Mutex::default(),
            saved,
        }
    }

    /// Sets the password at startup and takes up the saved sessions. Those
    /// opened with another password no longer match.
    pub fn restore(&self, secret: Option<Secret>) {
        // A damaged file is reported at startup and leaves no sessions.
        let saved = self.saved.read().unwrap_or_default().web_ui_sessions;
        // Once each, by last use: signing out removes a single entry.
        let mut sessions = Vec::new();
        for session in saved.iter().rev().filter_map(|saved| decode(saved)) {
            if sessions.len() < MAX_SESSIONS && !sessions.contains(&session) {
                sessions.push(session);
            }
        }
        sessions.reverse();
        if let Ok(mut state) = self.state.lock() {
            state.password = secret;
            state.sessions = sessions;
        }
    }

    /// How often every session was revoked; a listener passes the count it
    /// started with to [`Auth::sign_in`].
    pub fn revocations(&self) -> u64 {
        self.state.lock().map_or(0, |state| state.revocations)
    }

    /// Checks the password and opens a session in place of `previous`, the
    /// browser's earlier one. Requests to a closed listener finish in the
    /// background: with `revocations` out of date, no session opens. Checking a
    /// hash from an earlier version is slow by design and the session is saved;
    /// run it off the async runtime.
    pub fn sign_in(
        &self,
        password: &str,
        previous: Option<&str>,
        revocations: u64,
    ) -> Option<String> {
        let secret = self.state.lock().ok()?.password.clone()?;
        if !secret.verify(password) {
            return None;
        }
        let token = random_token();
        {
            let mut state = self.state.lock().ok()?;
            // A password changed during verification must not open a session.
            if state.revocations != revocations || state.password.as_ref() != Some(&secret) {
                return None;
            }
            if let Some(index) = previous.and_then(|token| state.position(token)) {
                state.sessions.remove(index);
            }
            if state.sessions.len() >= MAX_SESSIONS {
                state.sessions.remove(0);
            }
            state.sessions.push(verifier(&token, &secret));
        }
        self.save();
        Some(token)
    }

    #[cfg(test)]
    pub fn sign_in_now(&self, password: &str) -> Option<String> {
        self.sign_in(password, None, self.revocations())
    }

    pub fn has_password(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|state| state.password.is_some())
    }

    /// Replaces the password and ends every session, also in the saved state.
    pub fn set_password(&self, secret: Option<Secret>) {
        if let Ok(mut state) = self.state.lock() {
            state.password = secret;
            state.sessions.clear();
        }
        self.save();
    }

    /// Accepts a live session and records activity.
    pub fn authorize(&self, token: &str) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        match state.position(token) {
            Some(index) => {
                state.sessions[index..].rotate_left(1);
                true
            }
            None => false,
        }
    }

    /// Ends one session, as when its page signs out, also in the saved state;
    /// run it off the async runtime.
    pub fn revoke(&self, token: &str) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(index) = state.position(token) {
                state.sessions.remove(index);
            }
        }
        self.save();
    }

    /// Ends every session, also in the saved state, and refuses sign-ins to
    /// listeners started before; run it off the async runtime.
    pub fn revoke_all(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.revocations += 1;
            state.sessions.clear();
        }
        self.save();
    }

    /// Saves the sessions, in order of last use, when they changed. They are
    /// read under the file's lock, so the last of concurrent changes is what
    /// stays saved. On failure they live on in memory only.
    fn save(&self) {
        let result = self.saved.update(|saved| {
            let state = self
                .state
                .lock()
                .map_err(|_| "Web UI sessions are unavailable".to_string())?;
            saved.web_ui_sessions = state.sessions.iter().map(hex::encode).collect();
            Ok::<_, String>(())
        });
        if let Err(error) = result {
            tracing::warn!("Web UI session changes were not saved: {error}");
        }
    }
}

impl State {
    /// Compares every entry without early exit so timing does not reveal matches.
    fn position(&self, token: &str) -> Option<usize> {
        let wanted = verifier(token, self.password.as_ref()?);
        let mut found = None;
        for (index, session) in self.sessions.iter().enumerate() {
            if bool::from(session.ct_eq(&wanted)) {
                found = Some(index);
            }
        }
        found
    }
}

fn random_token() -> String {
    let mut bytes = [0_u8; 32];
    SysRng
        .try_fill_bytes(&mut bytes)
        .expect("the system random source failed");
    URL_SAFE_NO_PAD.encode(bytes)
}

fn verifier(token: &str, secret: &Secret) -> Verifier {
    let (domain, value) = match secret {
        Secret::Password(password) => ("pap web-ui session: password\0", password),
        Secret::Hash(hash) => ("pap web-ui session: hash\0", hash),
    };
    Hmac::<Sha256>::new_from_slice(token.as_bytes())
        .expect("HMAC takes a key of any length")
        .chain_update(domain)
        .chain_update(value)
        .finalize()
        .into_bytes()
        .into()
}

fn decode(saved: &str) -> Option<Verifier> {
    let mut verifier = Verifier::default();
    hex::decode_to_slice(saved, &mut verifier).ok()?;
    Some(verifier)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_state::LOCAL_STATE_FILE;
    use std::path::Path;

    const PASSWORD: &str = "correct horse battery";

    fn chosen(password: &str) -> Option<Secret> {
        Some(Secret::Password(password.into()))
    }

    /// The service starting on `dir` with `password` configured.
    fn started(dir: &Path, password: &str) -> Auth {
        let auth = Auth::new(Arc::new(LocalState::open(dir)));
        auth.restore(chosen(password));
        auth
    }

    #[test]
    fn only_the_password_opens_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::new(Arc::new(LocalState::open(dir.path())));
        assert!(!auth.has_password());
        assert_eq!(auth.sign_in_now(PASSWORD), None);
        auth.set_password(chosen(PASSWORD));
        assert!(auth.has_password());
        assert_eq!(auth.sign_in_now("wrong horse battery"), None);
        let token = auth.sign_in_now(PASSWORD).expect("password");
        assert!(auth.authorize(&token));
        assert!(!auth.authorize("guess"));
    }

    #[test]
    fn a_hash_from_an_earlier_version_still_signs_in() {
        let dir = tempfile::tempdir().unwrap();
        let hash = || Some(Secret::Hash(super::super::password::LEGACY_HASH.into()));
        let auth = Auth::new(Arc::new(LocalState::open(dir.path())));
        auth.set_password(hash());
        assert_eq!(auth.sign_in_now("wrong horse battery"), None);
        let token = auth.sign_in_now(PASSWORD).unwrap();
        let restarted = Auth::new(Arc::new(LocalState::open(dir.path())));
        restarted.restore(hash());
        assert!(restarted.authorize(&token));
    }

    #[test]
    fn sessions_survive_a_restart_without_saving_the_token_or_password() {
        let dir = tempfile::tempdir().unwrap();
        let token = started(dir.path(), PASSWORD).sign_in_now(PASSWORD).unwrap();
        let saved = std::fs::read_to_string(dir.path().join(LOCAL_STATE_FILE)).unwrap();
        assert!(!saved.contains(&token) && !saved.contains(PASSWORD));
        let restarted = started(dir.path(), PASSWORD);
        assert!(restarted.authorize(&token));
        assert!(!restarted.authorize("guess"));
        // What is saved is no token itself.
        let state = LocalState::open(dir.path()).read().unwrap();
        assert!(!restarted.authorize(&state.web_ui_sessions[0]));
    }

    #[test]
    fn a_password_changed_while_stopped_ends_saved_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let token = started(dir.path(), PASSWORD).sign_in_now(PASSWORD).unwrap();
        assert!(!started(dir.path(), "another long passphrase").authorize(&token));
    }

    #[test]
    fn changing_or_clearing_the_password_ends_every_session() {
        let dir = tempfile::tempdir().unwrap();
        let auth = started(dir.path(), PASSWORD);
        let first = auth.sign_in_now(PASSWORD).unwrap();
        auth.set_password(chosen("another long passphrase"));
        assert!(!auth.authorize(&first));
        assert_eq!(auth.sign_in_now(PASSWORD), None);
        let second = auth.sign_in_now("another long passphrase").unwrap();
        auth.set_password(None);
        assert!(!auth.authorize(&second));
        assert_eq!(auth.sign_in_now("another long passphrase"), None);
        // Not even the earlier password brings them back.
        assert!(!started(dir.path(), PASSWORD).authorize(&first));
        assert!(!started(dir.path(), "another long passphrase").authorize(&second));
    }

    #[test]
    fn the_least_recently_used_session_makes_room_also_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let auth = started(dir.path(), PASSWORD);
        let open = |auth: &Auth| auth.sign_in_now(PASSWORD).unwrap();
        let kept = open(&auth);
        let dropped = open(&auth);
        let next = open(&auth);
        assert!(auth.authorize(&kept));
        for _ in 3..MAX_SESSIONS {
            open(&auth);
        }
        let newest = open(&auth);
        assert!(!auth.authorize(&dropped));
        // The order of last use is saved with the sessions.
        let restarted = started(dir.path(), PASSWORD);
        open(&restarted);
        assert!(!restarted.authorize(&next));
        assert!(restarted.authorize(&kept) && restarted.authorize(&newest));
    }

    #[test]
    fn loading_keeps_only_the_most_recent_valid_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let state = LocalState::open(dir.path());
        let secret = chosen(PASSWORD).unwrap();
        let tokens: Vec<_> = (0..=MAX_SESSIONS).map(|index| index.to_string()).collect();
        state
            .update(|saved| {
                saved.web_ui_sessions = tokens
                    .iter()
                    .map(|token| hex::encode(verifier(token, &secret)))
                    .chain(["damaged".into()])
                    .collect();
                Ok::<_, String>(())
            })
            .unwrap();
        let auth = started(dir.path(), PASSWORD);
        assert!(!auth.authorize(&tokens[0]));
        assert!(tokens[1..].iter().all(|token| auth.authorize(token)));
    }

    #[test]
    fn signing_out_and_revoking_outlast_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let auth = started(dir.path(), PASSWORD);
        let first = auth.sign_in_now(PASSWORD).unwrap();
        let second = auth.sign_in_now(PASSWORD).unwrap();
        auth.revoke(&first);
        auth.revoke("unknown");
        for auth in [&auth, &started(dir.path(), PASSWORD)] {
            assert!(!auth.authorize(&first));
            assert!(auth.authorize(&second));
        }
        auth.revoke_all();
        for auth in [&auth, &started(dir.path(), PASSWORD)] {
            assert!(!auth.authorize(&second));
        }
    }

    #[test]
    fn signing_out_ends_a_session_saved_more_than_once() {
        let dir = tempfile::tempdir().unwrap();
        let auth = started(dir.path(), PASSWORD);
        let older = auth.sign_in_now(PASSWORD).unwrap();
        let newer = auth.sign_in_now(PASSWORD).unwrap();
        LocalState::open(dir.path())
            .update(|saved| {
                saved.web_ui_sessions.push(saved.web_ui_sessions[0].clone());
                Ok::<_, String>(())
            })
            .unwrap();
        let auth = started(dir.path(), PASSWORD);
        auth.revoke(&older);
        for auth in [&auth, &started(dir.path(), PASSWORD)] {
            assert!(!auth.authorize(&older));
            assert!(auth.authorize(&newer));
        }
    }

    #[test]
    fn a_damaged_file_is_left_alone_and_sign_in_still_works() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LOCAL_STATE_FILE);
        std::fs::write(&path, "{ damaged").unwrap();
        let auth = started(dir.path(), PASSWORD);
        let token = auth.sign_in_now(PASSWORD).unwrap();
        assert!(auth.authorize(&token));
        auth.revoke(&token);
        assert!(!auth.authorize(&token));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ damaged");
    }
}
