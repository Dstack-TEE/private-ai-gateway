use desktop_core::contracts::{
    AccountBalance, AccountBalanceTarget, AccountFunding, AccountLoginDetails, AccountSaveResult,
};
use tokio::sync::{MappedMutexGuard, MutexGuard as AsyncMutexGuard};

use super::*;
use crate::account_login::PendingLogin;

impl DesktopRuntime {
    /// The sign-in in progress.
    async fn pending_login(&self) -> Result<MappedMutexGuard<'_, PendingLogin>, Error> {
        AsyncMutexGuard::try_map(self.account_login.lock().await, Option::as_mut)
            .map_err(|_| "Account sign-in is no longer active.".into())
    }

    pub(super) async fn cancel_pending(&self, pending: &mut PendingLogin) -> Result<(), Error> {
        let key = self.load_profile_key(pending.profile_id())?;
        pending.protect_saved_key(key.as_deref()).await;
        pending.cancel().await
    }

    pub async fn begin_account_login(
        self: &Arc<Self>,
        profile: ConfidentialProfileInput,
    ) -> Result<desktop_core::account::LoginPresentation, Error> {
        let mut slot = self.account_login.try_lock().map_err(|_| {
            Error::account(
                "Account: An account operation is in progress. Finish it before signing in again.",
            )
        })?;
        if let Some(pending) = slot.as_mut() {
            if pending.is_active() && pending.profile_id() != profile.id {
                return Err(Error::account(
                    "Account: Another sign-in is open. Finish or cancel it in the other window.",
                ));
            }
            self.cancel_pending(pending).await?;
        }
        *slot = None;
        let pending = crate::account_login::begin(profile).await?;
        let presentation = pending.presentation.clone();
        *slot = Some(pending);
        Ok(presentation)
    }

    pub async fn poll_account_login(
        self: &Arc<Self>,
        id: String,
    ) -> Result<Option<AccountLoginDetails>, Error> {
        self.pending_login().await?.poll(&id).await
    }

    pub fn begin_account_save(
        self: &Arc<Self>,
        operation_id: String,
        id: String,
        profile: ConfidentialProfileInput,
        workspace_id: Option<i64>,
        funding: Option<AccountFunding>,
        overflow_to_credits: Option<bool>,
    ) -> Result<AccountSaveResult, Error> {
        uuid::Uuid::parse_str(&operation_id).map_err(|_| "Invalid save operation ID")?;
        let mut operation = self
            .account_save
            .lock()
            .map_err(|_| "Account save unavailable")?;
        if let Some((previous_id, result)) = operation.as_ref() {
            if previous_id == &operation_id {
                return Ok(result.borrow().clone());
            }
            if matches!(*result.borrow(), AccountSaveResult::Running) {
                return Ok(AccountSaveResult::Failed {
                    error: "Account: Another save is in progress. Wait for it to finish.".into(),
                });
            }
        }
        let (sender, receiver) = tokio::sync::watch::channel(AccountSaveResult::Running);
        *operation = Some((operation_id, receiver));
        let runtime = self.clone();
        // The operation belongs to the service, not to the lifetime of an IPC
        // request. A reconnect can read its final outcome without issuing again.
        tokio::spawn(async move {
            let result = match runtime
                .save_account_login(id, profile, workspace_id, funding, overflow_to_credits)
                .await
            {
                Ok(state) => AccountSaveResult::Complete {
                    state: Box::new(state.into()),
                },
                Err(error) => AccountSaveResult::Failed {
                    error: desktop_core::protocol::Error::from(error).message,
                },
            };
            sender.send_replace(result);
        });
        Ok(AccountSaveResult::Running)
    }

    pub fn account_save_result(&self, operation_id: &str) -> Result<AccountSaveResult, Error> {
        let operation = self
            .account_save
            .lock()
            .map_err(|_| "Account save unavailable")?;
        let (_, result) = operation
            .as_ref()
            .filter(|(id, _)| id == operation_id)
            .ok_or(Error::account(
                "Account: Save outcome is unavailable. Check the saved profile before retrying.",
            ))?;
        let outcome = result.borrow().clone();
        if matches!(outcome, AccountSaveResult::Running) && result.has_changed().is_err() {
            return Ok(AccountSaveResult::Failed {
                error: "Account: Save was interrupted. Check the saved profile before retrying."
                    .into(),
            });
        }
        Ok(outcome)
    }

    pub async fn save_account_login(
        self: &Arc<Self>,
        id: String,
        profile: ConfidentialProfileInput,
        workspace_id: Option<i64>,
        funding: Option<AccountFunding>,
        overflow_to_credits: Option<bool>,
    ) -> Result<AppState, Error> {
        let mut slot = self.account_login.lock().await;
        let credential = slot
            .as_mut()
            .ok_or("Account sign-in is no longer active.")?
            .credential(&id, &profile, workspace_id, funding, overflow_to_credits)
            .await?;
        let saved = self
            .persist_configuration(
                profile,
                Some(credential.key.clone()),
                Some(credential.auth),
                false,
            )
            .await?;
        if let Some(pending) = slot.as_mut() {
            pending.mark_saved();
        }
        *slot = None;
        self.finish_configuration(saved)
    }

    pub async fn account_details(&self, profile_id: String) -> Result<AccountLoginDetails, Error> {
        let state = self.state();
        let profile = find_profile(&state, &profile_id).ok_or("Profile not found")?;
        if !account_key(profile.provider, &profile.auth) {
            return Err("Connect RedPill to select a workspace".into());
        }
        let key = self
            .load_profile_key(&profile.id)?
            .ok_or("This profile has no saved credential")?;
        crate::account_login::account_details(&key).await
    }

    pub async fn account_balance(
        &self,
        target: AccountBalanceTarget,
    ) -> Result<Option<AccountBalance>, Error> {
        match target {
            AccountBalanceTarget::Login { id } => {
                self.balances
                    .get(format!("login:{id}"), async {
                        let (provider, secret) =
                            self.pending_login().await?.balance_credential(&id).await?;
                        crate::account_login::account_balance(&provider, &secret).await
                    })
                    .await
            }
            AccountBalanceTarget::Profile { profile_id } => {
                // Read the endpoint and its credential together during profile changes.
                let operation = self.lifecycle.lock().await;
                let state = self.state();
                let profile = find_profile(&state, &profile_id).ok_or("Profile not found")?;
                if !profile.credential_saved {
                    return Err("Connect the account to view its balance".into());
                }
                let credential = profile.credential_ref.as_deref().unwrap_or_default();
                let key = self
                    .load_profile_key(&profile_id)?
                    .ok_or("This profile has no saved credential")?;
                drop(operation);
                let gateway = profile
                    .auth
                    .is_api_key()
                    .then_some(profile.remote_url.as_str());
                let cache_key = match gateway {
                    Some(url) => format!("profile:{profile_id}:{credential}:{url}"),
                    None => format!("profile:{profile_id}:{credential}"),
                };
                self.balances
                    .get(cache_key, async {
                        if let Some(url) = gateway {
                            crate::account_login::key_usage(url, &key).await
                        } else {
                            crate::account_login::account_balance(&profile.provider, &key).await
                        }
                    })
                    .await
            }
        }
    }

    pub async fn cancel_account_login(&self, id: String) -> Result<(), Error> {
        let mut slot = self.account_login.lock().await;
        if let Some(pending) = slot
            .as_mut()
            .filter(|pending| pending.presentation.id == id)
        {
            self.cancel_pending(pending).await?;
            *slot = None;
        }
        Ok(())
    }
}
