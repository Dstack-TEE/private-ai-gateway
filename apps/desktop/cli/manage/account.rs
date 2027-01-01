//! CLI account authorization uses the same runtime session as the desktop UI.
use super::{
    args::{AccountLoginOptions, FundingChoice},
    graphical_session, open_browser,
};
use crate::Global;
use desktop_core::{
    client::{CallError, Client},
    contracts::*,
    protocol::rpc,
};
use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

struct Pending<'a> {
    client: &'a Client,
    id: Option<String>,
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            if self.client.call(rpc::CancelAccountLogin { id }).is_err() {
                // `eprintln!` panics when stderr is gone; a destructor must not.
                let _ = writeln!(
                    io::stderr(),
                    "Account cleanup could not complete; unused authorization expires automatically."
                );
            }
        }
    }
}

pub(super) fn login(
    client: &Client,
    global: &Global,
    options: &AccountLoginOptions,
) -> Result<AppStateWire, CallError> {
    Client::ensure_service()?;
    let state = client.state()?;
    let existing = state
        .profiles
        .iter()
        .find(|profile| profile.id == options.id);
    let provider = options
        .provider
        .map(Into::into)
        .or_else(|| existing.map(|p| p.provider))
        .unwrap_or(ServiceProvider::Redpill);
    if provider == ServiceProvider::Custom {
        return Err(
            "Account login supports Phala and RedPill. Use profiles add for a custom provider."
                .into(),
        );
    }
    if provider == ServiceProvider::Phala
        && (options.funding.is_some() || options.balance_use().is_some())
    {
        return Err(
            "For Phala, choose the billing method and balance use on the Phala Cloud approval page."
                .into(),
        );
    }
    let label = provider.label();
    let remote_url = provider
        .preset_url()
        .ok_or("Account login requires a provider preset")?;
    let profile = ConfidentialProfileInput {
        id: options.id.clone(),
        name: options
            .name
            .clone()
            .or_else(|| existing.map(|p| p.name.clone()))
            .unwrap_or_else(|| label.into()),
        provider,
        remote_url: remote_url.into(),
    };
    let login: desktop_core::account::LoginPresentation = client.call(rpc::BeginAccountLogin {
        profile: profile.clone(),
    })?;
    let mut pending = Pending {
        client,
        id: Some(login.id.clone()),
    };
    eprintln!("Open this URL to sign in:\n{}", login.url);
    if let Some(code) = &login.user_code {
        eprintln!("Confirm device code: {code}");
    }
    if !options.no_browser && graphical_session() && open_browser(&login.url).is_err() {
        eprintln!("Browser did not open. Open the URL above manually.");
    }
    let started = Instant::now();
    let deadline = started + Duration::from_secs(options.timeout);
    let mut hinted = false;
    let details: AccountLoginDetails = loop {
        if Instant::now() >= deadline {
            return Err("Account login timed out; retry profiles login.".into());
        }
        if let Some(details) = client.call(rpc::PollAccountLogin {
            id: login.id.clone(),
        })? {
            break details;
        }
        if let Some(hint) = waiting_hint(provider, started.elapsed()).filter(|_| !hinted) {
            eprintln!("{hint}");
            hinted = true;
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    let workspace_id = workspace(&details, options.workspace, global)?;
    if provider == ServiceProvider::Phala {
        show_phala_billing(&details.auth);
    }
    let funding = if provider == ServiceProvider::Redpill {
        choose_funding(
            client,
            global,
            &login.id,
            requested_funding(options.funding, existing),
        )?
    } else {
        None
    };
    let overflow_to_credits = choose_balance_use(
        global,
        funding,
        requested_balance_use(options.balance_use(), existing),
        options.balance_use().is_some(),
    )?;
    let operation_id = uuid::Uuid::new_v4().to_string();
    let initial = client.call(rpc::BeginAccountSave {
        operation_id: operation_id.clone(),
        id: login.id,
        profile,
        workspace_id,
        funding,
        overflow_to_credits,
    });
    // Once submitted, an uncertain response must be reconciled by operation ID.
    pending.id = None;
    let mut result = match initial {
        Ok(result) => result,
        Err(_) => client.call(rpc::AccountSaveResult {
            operation_id: operation_id.clone(),
        })?,
    };

    loop {
        match result {
            AccountSaveResult::Complete { state } => return Ok(*state),
            AccountSaveResult::Failed { error } => return Err(error.into()),
            AccountSaveResult::Running => {
                std::thread::sleep(Duration::from_millis(500));
                result = client.call(rpc::AccountSaveResult {
                    operation_id: operation_id.clone(),
                })?;
            }
        }
    }
}

/// A Phala sign-in still waiting after 30 seconds may already be approved, with
/// Phala Cloud not done yet.
fn waiting_hint(provider: ServiceProvider, waited: Duration) -> Option<&'static str> {
    (provider == ServiceProvider::Phala && waited >= Duration::from_secs(30)).then_some(
        "Already approved? Phala Cloud can take a few minutes to finish. Keep waiting, or press Ctrl+C and sign in again.",
    )
}

/// The saved billing a RedPill sign-in may default to. Another provider's
/// billing was never chosen for RedPill, so it is asked for again.
fn redpill_auth(existing: Option<&ConfidentialProfile>) -> Option<&ProfileAuth> {
    existing
        .filter(|profile| profile.provider == ServiceProvider::Redpill)
        .map(|profile| &profile.auth)
}

fn requested_funding(
    explicit: Option<FundingChoice>,
    existing: Option<&ConfidentialProfile>,
) -> Option<AccountFunding> {
    explicit
        .map(Into::into)
        .or_else(|| match redpill_auth(existing)? {
            ProfileAuth::OAuth { funding, .. } => *funding,
            ProfileAuth::ApiKey => None,
        })
}

fn choose_funding(
    client: &Client,
    global: &Global,
    login_id: &str,
    requested: Option<AccountFunding>,
) -> Result<Option<AccountFunding>, String> {
    let Some((balance, used)) = client
        .call(rpc::GetAccountBalance {
            target: AccountBalanceTarget::Login {
                id: login_id.into(),
            },
        })
        .ok()
        .flatten()
        .and_then(|balance| balance.used_percent.map(|used| (balance, used)))
    else {
        return Ok(requested);
    };
    eprintln!("{}", weekly_usage_line(balance.plan_name.as_deref(), used));
    if let Some(reset) = balance.resets_at.as_deref() {
        eprintln!("Resets at {}.", crate::safe(reset));
    }
    if requested.is_some() || !global.interactive() {
        return Ok(requested);
    }
    eprint!("Billing method [Subscription / Balance] (Subscription): ");
    io::stderr()
        .flush()
        .map_err(|_| "Cannot show billing method prompt")?;
    let mut input = String::new();
    if io::stdin()
        .read_line(&mut input)
        .map_err(|_| "Cannot read billing method")?
        == 0
    {
        return Err("Choose a billing method with --funding and retry login.".into());
    }
    match input.trim().to_ascii_lowercase().as_str() {
        "" | "subscription" => Ok(Some(AccountFunding::Subscription)),
        "balance" => Ok(Some(AccountFunding::Credits)),
        _ => Err("Choose Subscription or Balance with --funding and retry login.".into()),
    }
}

/// Phala's approval page chose the key's billing; the CLI only reports it, from
/// what the sign-in already read.
fn show_phala_billing(auth: &ProfileAuth) {
    if let ProfileAuth::OAuth {
        funding: Some(funding),
        overflow_to_credits,
        ..
    } = auth
    {
        eprintln!(
            "{} Sign in again to change it.",
            billing_method_line(*funding, *overflow_to_credits)
        );
    }
}

pub(super) fn billing_method_line(funding: AccountFunding, overflow: Option<bool>) -> String {
    match (funding, overflow) {
        (AccountFunding::Credits, _) => "Billing method · Balance.".into(),
        (AccountFunding::Subscription, Some(true)) => {
            "Billing method · Subscription · Balance use on.".into()
        }
        (AccountFunding::Subscription, Some(false)) => {
            "Billing method · Subscription · Balance use off.".into()
        }
        (AccountFunding::Subscription, None) => "Billing method · Subscription.".into(),
    }
}

pub(super) fn weekly_usage_line(plan_name: Option<&str>, used: u8) -> String {
    let plan = plan_name
        .map(crate::safe)
        .filter(|plan| !plan.is_empty())
        .map(|plan| format!("{plan} · "))
        .unwrap_or_default();
    format!("{plan}Weekly subscription usage · {used}% used")
}

/// The explicit flag, or the saved choice of a RedPill subscription profile.
fn requested_balance_use(
    explicit: Option<bool>,
    existing: Option<&ConfidentialProfile>,
) -> Option<bool> {
    explicit.or_else(|| match redpill_auth(existing)? {
        ProfileAuth::OAuth {
            funding: Some(AccountFunding::Subscription),
            overflow_to_credits,
            ..
        } => *overflow_to_credits,
        _ => None,
    })
}

/// Balance use applies only to Subscription billing and defaults to off.
fn choose_balance_use(
    global: &Global,
    funding: Option<AccountFunding>,
    requested: Option<bool>,
    explicit: bool,
) -> Result<Option<bool>, String> {
    if funding != Some(AccountFunding::Subscription) {
        if explicit {
            return Err("--balance-use is only available with Subscription billing.".into());
        }
        return Ok(None);
    }
    if requested.is_some() || !global.interactive() {
        return Ok(Some(requested.unwrap_or(false)));
    }
    eprint!("Use balance beyond the plan? [y/N]: ");
    io::stderr()
        .flush()
        .map_err(|_| "Cannot show balance use prompt")?;
    let mut input = String::new();
    if io::stdin()
        .read_line(&mut input)
        .map_err(|_| "Cannot read balance use")?
        == 0
    {
        return Err("Choose --balance-use or --no-balance-use and retry login.".into());
    }
    match input.trim().to_ascii_lowercase().as_str() {
        "" | "n" | "no" => Ok(Some(false)),
        "y" | "yes" => Ok(Some(true)),
        _ => Err("Choose --balance-use or --no-balance-use and retry login.".into()),
    }
}

/// The account workspace to save: the requested one, the only one, or one
/// the user picks from the listed workspaces.
fn workspace(
    details: &AccountLoginDetails,
    requested: Option<i64>,
    global: &Global,
) -> Result<Option<i64>, String> {
    let listed = |id| {
        details
            .workspaces
            .iter()
            .any(|workspace| workspace.id == id)
    };
    match (requested, details.workspaces.as_slice()) {
        (_, []) => return Ok(None),
        (Some(id), _) if !listed(id) => {
            return Err("The requested workspace is not available to this account.".into())
        }
        (Some(id), _) => return Ok(Some(id)),
        (None, [only]) => return Ok(Some(only.id)),
        (None, workspaces) => {
            for workspace in workspaces {
                eprintln!("{}: {}", workspace.id, workspace.name.escape_default());
            }
        }
    }
    if !global.interactive() {
        return Err("Choose a workspace with --workspace <id> and retry login.".into());
    }
    eprint!("Workspace ID: ");
    io::stderr()
        .flush()
        .map_err(|_| "Cannot show workspace prompt")?;
    let mut input = String::new();
    io::stdin()
        .read_line(&mut input)
        .map_err(|_| "Cannot read workspace selection")?;
    let id = input
        .trim()
        .parse::<i64>()
        .map_err(|_| "Invalid workspace ID")?;
    if listed(id) {
        Ok(Some(id))
    } else {
        Err("Choose a listed workspace.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn weekly_usage_line_includes_plan_only_when_present() {
        assert_eq!(
            weekly_usage_line(Some("Pro"), 20),
            "Pro · Weekly subscription usage · 20% used"
        );
        assert_eq!(
            weekly_usage_line(None, 20),
            "Weekly subscription usage · 20% used"
        );
    }

    #[test]
    fn relogin_keeps_saved_balance_without_a_funding_flag() {
        let profile: ConfidentialProfile = serde_json::from_value(serde_json::json!({
            "id": "work",
            "name": "Work",
            "provider": "redpill",
            "remoteUrl": "https://rapid.api.redpill.ai",
            "auth": {"kind": "oauth", "accountId": "test", "funding": "credits"},
            "credentialSaved": true
        }))
        .unwrap();
        assert_eq!(
            requested_funding(None, Some(&profile)),
            Some(AccountFunding::Credits)
        );
        assert_eq!(
            requested_funding(Some(FundingChoice::Subscription), Some(&profile)),
            Some(AccountFunding::Subscription)
        );
        assert_eq!(requested_funding(None, None), None);
    }

    #[test]
    fn relogin_keeps_saved_balance_use_only_for_subscription() {
        let profile = |funding: &str| -> ConfidentialProfile {
            serde_json::from_value(serde_json::json!({
                "id": "work",
                "name": "Work",
                "provider": "redpill",
                "remoteUrl": "https://rapid.api.redpill.ai",
                "auth": {"kind": "oauth", "accountId": "test", "funding": funding, "overflowToCredits": true},
                "credentialSaved": true
            }))
            .unwrap()
        };
        let subscription = profile("subscription");
        assert_eq!(requested_balance_use(None, Some(&subscription)), Some(true));
        assert_eq!(
            requested_balance_use(Some(false), Some(&subscription)),
            Some(false)
        );
        assert_eq!(requested_balance_use(None, Some(&profile("credits"))), None);
    }

    #[test]
    fn only_a_slow_phala_login_mentions_waiting_for_phala_cloud() {
        let after = Duration::from_secs;
        assert!(waiting_hint(ServiceProvider::Phala, after(29)).is_none());
        assert!(waiting_hint(ServiceProvider::Phala, after(30))
            .unwrap()
            .contains("Phala Cloud can take a few minutes"));
        assert!(waiting_hint(ServiceProvider::Redpill, after(600)).is_none());
    }

    #[test]
    fn switching_a_phala_profile_to_redpill_does_not_reuse_its_billing() {
        let phala: ConfidentialProfile = serde_json::from_value(serde_json::json!({
            "id": "work",
            "name": "Work",
            "provider": "phala",
            "remoteUrl": "https://rapid.inference.phala.com",
            "auth": {"kind": "oauth", "accountId": "test", "funding": "subscription", "overflowToCredits": true},
            "credentialSaved": true
        }))
        .unwrap();
        assert_eq!(requested_funding(None, Some(&phala)), None);
        assert_eq!(requested_balance_use(None, Some(&phala)), None);
        assert_eq!(requested_balance_use(Some(true), Some(&phala)), Some(true));
    }

    #[test]
    fn oauth_login_supports_headless_device_code() {
        let parsed = crate::Cli::try_parse_from([
            "private-ai-proxy",
            "--yes",
            "profiles",
            "login",
            "work",
            "--provider",
            "redpill",
            "--workspace",
            "123",
            "--funding",
            "balance",
            "--balance-use",
            "--no-balance-use",
            "--no-browser",
        ])
        .unwrap();
        let crate::Command::Manage(super::super::Action::Profiles {
            command: super::super::Profiles::Login(options),
        }) = parsed.command
        else {
            panic!("Expected login")
        };
        assert_eq!(options.id, "work");
        assert_eq!(options.workspace, Some(123));
        assert_eq!(
            options.funding.map(Into::into),
            Some(super::AccountFunding::Credits)
        );
        assert_eq!(options.balance_use(), Some(false));
        assert!(options.no_browser);
        assert!(crate::Cli::try_parse_from([
            "private-ai-proxy",
            "profiles",
            "login",
            "work",
            "--callback-stdin",
        ])
        .is_err());
    }
}
