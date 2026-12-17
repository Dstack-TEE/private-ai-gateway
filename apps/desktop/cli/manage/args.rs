use std::{fmt, path::PathBuf};

use clap::{Args, Subcommand, ValueEnum};
use clap_complete::Shell;

#[derive(Subcommand)]
pub enum Action {
    /// Show background service and protection state. This does not start the background service.
    Status {
        /// Stream state changes: the current state, then each change. JSON is one snapshot per line.
        #[arg(long)]
        watch: bool,
    },
    /// Start protection and wait for a verified connection.
    #[command(
        long_about = "Start the local background service if needed, optionally select a profile, then start protection and wait for verification. This may change the active profile and starts network activity toward the configured service."
    )]
    Start {
        /// Select this saved profile before starting protection.
        #[arg(long)]
        profile: Option<String>,
        /// Maximum verification wait in seconds. The background service may continue verifying after timeout.
        #[arg(long, default_value_t = 90, value_parser = clap::value_parser!(u64).range(1..=300))]
        timeout: u64,
    },
    /// Stop protection and restore managed agent configurations. The background service keeps running;
    /// with --offline, no background service is needed.
    Stop {
        /// End the protection session and restore the agents while no background service is running,
        /// for example before uninstalling after an update that was never relaunched.
        /// Refused while the background service is running; use `stop` or `service stop` instead.
        #[arg(long)]
        offline: bool,
        /// Purge PAP-created provider entries as part of uninstall cleanup.
        #[arg(long, requires = "offline", hide = true)]
        for_uninstall: bool,
    },
    /// Manage the background service. Starting it may start protection when Protect on launch (`connect-on-launch`) is on.
    Service {
        #[command(subcommand)]
        command: Service,
    },
    /// Sign in, list, inspect, verify, import, export, select, or delete provider profiles.
    Profiles {
        #[command(subcommand)]
        command: Profiles,
    },
    /// Inspect or change supported coding-agent configurations.
    Agents {
        #[command(subcommand)]
        command: Agents,
    },
    /// Inspect models from the last verified catalog.
    Models {
        #[command(subcommand)]
        command: Models,
    },
    /// Query or export local usage records.
    Usage {
        #[command(subcommand)]
        command: Usage,
    },
    /// Inspect or change settings (config.toml; API keys and passwords are in credentials.toml).
    Settings {
        #[command(subcommand)]
        command: Settings,
    },
    /// Manage the Local API token and active profile credential.
    Token {
        #[command(subcommand)]
        command: Token,
    },
    /// Manage the browser UI hosted by the background service.
    #[command(name = "web-ui")]
    WebUi {
        #[command(subcommand)]
        command: WebUi,
    },
    /// Manage installation of the private-ai-proxy command.
    Cli {
        #[command(subcommand)]
        command: Registration,
    },
    /// Open the installed desktop app. Its background service may start protection when Protect on launch (`connect-on-launch`) is on.
    App {
        #[command(subcommand)]
        command: App,
    },
    /// Report independent local installation and background service diagnostics without starting services.
    Doctor,
    /// Install the newer release of the saved update channel, if there is one. The background service restarts and resumes protection.
    Update,
    /// Export a redacted diagnostics report to a new file.
    Diagnostics {
        /// New destination path. Existing files are never overwritten.
        #[arg(long)]
        output: PathBuf,
    },
    /// Generate shell completions from the current command definition.
    Completions {
        /// Shell whose completion script should be written to stdout.
        #[arg(value_enum)]
        shell: Shell,
    },
}

#[derive(Subcommand)]
pub enum Service {
    /// Start the local background service. Protect on launch (`connect-on-launch`) may start protection afterward.
    Start,
    /// Stop the background service and restore managed agent configurations.
    Stop,
    /// Restart the background service. Protection resumes and agents stay connected.
    Restart,
    #[command(hide = true)]
    InstallerRestart {
        #[arg(long)]
        install_dir: Option<PathBuf>,
        #[arg(long, hide = true, conflicts_with = "install_dir")]
        resume_marker: Option<PathBuf>,
    },
    /// Start the background service under the service manager now, at login, and after a crash, using the service manager's environment (Linux and macOS).
    Enable,
    /// Stop the background service, restore agent configurations and turn off login supervision.
    Disable {
        /// Package removal clears the registration while preserving the user's preference.
        #[arg(long, hide = true)]
        for_uninstall: bool,
    },
    /// Run the background service in the foreground, as the login service does.
    #[command(hide = true)]
    Run,
    /// Show background service and protection state without starting the background service.
    Status,
}

#[derive(Subcommand)]
pub enum App {
    /// Open the installed desktop UI; its background service may start protection when Protect on launch (`connect-on-launch`) is on.
    /// Without a desktop app or graphical session, or with --web, open or print the
    /// service-hosted web UI address (offering to enable it).
    Open {
        /// Open or print the web UI address instead of opening the desktop app.
        #[arg(long)]
        web: bool,
    },
}

#[derive(Subcommand)]
pub enum Registration {
    /// Show whether private-ai-proxy is registered on PATH.
    Status,
    /// Register private-ai-proxy in a user-writable directory.
    Install {
        /// Installation directory; omit to use the platform default.
        #[arg(long)]
        directory: Option<PathBuf>,
    },
    /// Remove a private-ai-proxy registration previously installed by this app.
    Uninstall {
        /// Registration directory; omit to use the platform default.
        #[arg(long)]
        directory: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
pub enum Token {
    /// Rotate the Local API token, immediately revoking the previous token.
    Rotate,
    /// Print the Local API token to stdout. Treat output as a secret.
    Show,
    /// Remove the active profile's stored provider credential.
    ClearCredential,
}

#[derive(Subcommand)]
pub enum WebUi {
    /// Show or rotate the sign-in password. Set your own with `settings set web-ui.password`.
    Password {
        #[command(subcommand)]
        command: WebUiPassword,
    },
}

#[derive(Subcommand)]
pub enum WebUiPassword {
    /// Print the web UI password to stdout. Treat output as a secret.
    Show,
    /// Replace the web UI password with a generated one, signing out every browser.
    Rotate,
}

#[derive(Subcommand)]
pub enum Models {
    /// List models from the verified catalog.
    List {
        /// Re-fetch the catalog from the verified service before listing it.
        #[arg(long)]
        refresh: bool,
        /// Restrict the list to one model kind.
        #[arg(long, value_enum)]
        kind: Option<ModelKindFilter>,
        /// Match model names or ids, case-insensitively.
        #[arg(long)]
        search: Option<String>,
    },
    /// Show one model from the verified catalog.
    Show {
        /// Model id.
        id: String,
    },
}

/// A model kind, by the catalog's id; the app labels `chat` "Text" and `image` "Images".
#[derive(Clone, Copy, ValueEnum)]
pub enum ModelKindFilter {
    Chat,
    Embeddings,
    Decisions,
    Image,
    Transcription,
    Speech,
    Rerank,
}

impl From<ModelKindFilter> for desktop_core::contracts::ModelKind {
    fn from(kind: ModelKindFilter) -> Self {
        match kind {
            ModelKindFilter::Chat => Self::Chat,
            ModelKindFilter::Embeddings => Self::Embeddings,
            ModelKindFilter::Decisions => Self::Decisions,
            ModelKindFilter::Image => Self::Image,
            ModelKindFilter::Transcription => Self::Transcription,
            ModelKindFilter::Speech => Self::Speech,
            ModelKindFilter::Rerank => Self::Rerank,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Provider {
    Phala,
    Redpill,
    Custom,
}

impl From<Provider> for desktop_core::contracts::ServiceProvider {
    fn from(provider: Provider) -> Self {
        match provider {
            Provider::Phala => Self::Phala,
            Provider::Redpill => Self::Redpill,
            Provider::Custom => Self::Custom,
        }
    }
}

fn add_url_help() -> String {
    use desktop_core::contracts::ServiceProvider;
    let preset = |provider: ServiceProvider| provider.preset_url().unwrap_or_default();
    format!(
        "Endpoint URL of an ACI service; required for --provider custom. RedPill uses {} and Phala uses {}",
        preset(ServiceProvider::Redpill),
        preset(ServiceProvider::Phala),
    )
}

#[derive(Args)]
pub struct AccountLoginOptions {
    /// Existing or new profile ID.
    pub id: String,
    /// Provider for a new profile (defaults to RedPill).
    #[arg(long, value_enum)]
    pub provider: Option<Provider>,
    /// Display name for the account profile
    #[arg(long)]
    pub name: Option<String>,
    /// Workspace ID; required if the organization has several workspaces.
    #[arg(long)]
    pub workspace: Option<i64>,
    /// RedPill billing method. Defaults to the account's available subscription or balance. For Phala, choose it on the Phala Cloud approval page.
    #[arg(long, value_enum)]
    pub funding: Option<FundingChoice>,
    /// With Subscription billing, bill the account balance for other models and use beyond the weekly limit.
    #[arg(long, overrides_with = "no_balance_use")]
    pub balance_use: bool,
    /// With Subscription billing, stop at the plan's limits (the default).
    #[arg(long, overrides_with = "balance_use")]
    pub no_balance_use: bool,
    /// Print the authorization URL without launching a browser.
    #[arg(long)]
    pub no_browser: bool,
    /// Maximum sign-in wait in seconds
    #[arg(long, default_value_t = 900, value_parser = clap::value_parser!(u64).range(1..=900))]
    pub timeout: u64,
}

impl AccountLoginOptions {
    /// The balance use flag, if either form was given.
    pub fn balance_use(&self) -> Option<bool> {
        (self.balance_use || self.no_balance_use).then_some(self.balance_use)
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum FundingChoice {
    Subscription,
    Balance,
}

impl From<FundingChoice> for desktop_core::contracts::AccountFunding {
    fn from(choice: FundingChoice) -> Self {
        match choice {
            FundingChoice::Subscription => Self::Subscription,
            FundingChoice::Balance => Self::Credits,
        }
    }
}

#[derive(Subcommand)]
pub enum Profiles {
    /// List saved profile metadata. Credentials are never returned.
    List,
    /// Show one saved profile. Credentials are never returned.
    Show {
        /// Saved profile ID.
        id: String,
    },
    /// Import unverified profile metadata without credentials.
    Import {
        /// Versioned profile backup JSON file.
        file: PathBuf,
    },
    /// Export profile metadata without credentials or verification evidence.
    Export {
        /// New destination path. Existing files are never overwritten.
        #[arg(long)]
        output: PathBuf,
    },
    /// Sign in to Phala or RedPill and save an account profile. Protection starts separately.
    Login(AccountLoginOptions),
    /// Verify a new profile's service, then save it with its credential and select it. Nothing is saved when verification fails.
    Add {
        #[arg(long, help = "Unique profile ID")]
        id: String,
        #[arg(long, help = "Display name")]
        name: String,
        #[arg(long, help = add_url_help())]
        url: Option<String>,
        /// Service provider. Defaults to custom with --url, or redpill without it.
        #[arg(long, value_enum)]
        provider: Option<Provider>,
        /// Read the credential from stdin instead of a hidden terminal prompt.
        #[arg(long)]
        key_stdin: bool,
    },
    /// Validate and save a profile, optionally replacing its credential.
    Verify {
        /// Saved profile ID.
        id: String,
        /// Read a replacement credential from stdin.
        #[arg(long)]
        key_stdin: bool,
        /// Replace the saved credential, entered at a hidden prompt.
        #[arg(long, conflicts_with = "key_stdin")]
        replace_key: bool,
    },
    /// Edit and save an existing profile.
    #[command(
        long_about = "Edit and save an existing profile. Protection verifies the configuration when started. Changing provider or endpoint requires a new credential via --key-stdin or a hidden terminal prompt; the old credential is never sent to a new target."
    )]
    Edit {
        /// Saved profile ID.
        id: String,
        /// New display name.
        #[arg(long)]
        name: Option<String>,
        /// New endpoint URL. Omit to use the selected preset URL or keep
        /// the saved custom URL. Required when switching from a preset to custom.
        #[arg(long)]
        url: Option<String>,
        /// New provider.
        #[arg(long, value_enum)]
        provider: Option<Provider>,
        /// Read a replacement credential from stdin.
        #[arg(long)]
        key_stdin: bool,
    },
    /// Make a saved profile active.
    #[command(
        long_about = "Make a saved profile active. While protection is on, it restarts on that profile: the command exits 0 once the switch is applied and prints the resulting status, which may still be reconnecting or show why protection could not start or verify. A profile without a credential is refused while protection is on, and nothing changes."
    )]
    Use {
        /// Saved profile ID.
        id: String,
    },
    /// Delete a profile and its stored credential.
    Remove {
        /// Saved profile ID
        id: String,
    },
}

#[derive(Subcommand)]
pub enum Agents {
    /// List supported agents and their actual configuration state.
    List,
    /// Connect an agent to the Local API.
    Connect {
        /// Agent ID reported by `pap agents list`.
        id: String,
        /// Optional default model from the verified catalog.
        #[arg(long)]
        model: Option<String>,
        /// Preview changes and return a revision without applying them.
        #[arg(long, conflicts_with = "revision")]
        dry_run: bool,
        /// Apply exactly this previously previewed revision without previewing again.
        #[arg(long)]
        revision: Option<String>,
    },
    /// Disconnect an agent and restore its managed configuration.
    Disconnect {
        /// Agent ID reported by `pap agents list`.
        id: String,
        /// Preview changes and return a revision without applying them.
        #[arg(long, conflicts_with = "revision")]
        dry_run: bool,
        /// Apply exactly this previously previewed revision without previewing again.
        #[arg(long)]
        revision: Option<String>,
    },
    /// Disconnect all managed agents and restore their configurations.
    DisconnectAll,
}

/// Unix seconds, or that many minutes, hours or days before now.
fn time_filter(value: &str) -> Result<u64, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "the system clock is before 1970")?
        .as_secs();
    time_before(value, now)
}

fn time_before(value: &str, now: u64) -> Result<u64, String> {
    if let Ok(seconds) = value.parse() {
        return Ok(seconds);
    }
    let invalid = || "expected Unix seconds or a duration such as 30m, 24h or 7d".to_string();
    let unit = match value.chars().last() {
        Some('m') => 60,
        Some('h') => 60 * 60,
        Some('d') => 24 * 60 * 60,
        _ => return Err(invalid()),
    };
    let amount: u64 = value[..value.len() - 1].parse().map_err(|_| invalid())?;
    Ok(now.saturating_sub(amount.saturating_mul(unit)))
}

#[derive(Args)]
pub struct UsageFilter {
    /// Match an agent ID.
    #[arg(long)]
    pub agent: Option<String>,
    /// Match a model ID.
    #[arg(long)]
    pub model: Option<String>,
    /// Match a session ID.
    #[arg(long)]
    pub session: Option<String>,
    /// Include records at or after this time: Unix seconds, or a duration before now such as 30m, 24h or 7d.
    #[arg(long, value_parser = time_filter)]
    pub since: Option<u64>,
    /// Include records at or before this time: Unix seconds, or a duration before now such as 30m, 24h or 7d.
    #[arg(long, value_parser = time_filter)]
    pub until: Option<u64>,
}

#[derive(Args)]
pub struct Pagination {
    /// Continue after a nextCursor returned by an earlier list response.
    #[arg(long)]
    pub cursor: Option<String>,
    /// Maximum records to return.
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u64).range(1..=100))]
    pub limit: u64,
}

#[derive(Subcommand)]
pub enum Usage {
    /// List a page of usage records.
    List {
        #[command(flatten)]
        filter: UsageFilter,
        #[command(flatten)]
        page: Pagination,
    },
    /// Show one usage record by ID.
    Show {
        /// Usage record ID
        id: String,
        /// Print the signed receipt document its audit checked, exactly as the service returned it.
        #[arg(long)]
        receipt: bool,
    },
    /// Export every matching record to a new CSV file; pagination does not apply.
    Export {
        #[command(flatten)]
        filter: UsageFilter,
        /// New destination path. Existing files are never overwritten.
        #[arg(long)]
        output: PathBuf,
        /// Export file format
        #[arg(long, default_value = "csv", value_parser = ["csv"])]
        format: String,
    },
    /// Permanently delete all local usage history.
    Clear,
}

/// A `settings set` key: the dotted path of the setting in `config.toml`
/// (`git config` and `cargo config get` name keys the same way).
/// `web-ui.password` sets the password kept in `credentials.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SettingsKey {
    #[value(name = "auto-cli-registration")]
    AutoCliRegistration,
    #[value(name = "notifications.enabled")]
    NotificationsEnabled,
    #[value(name = "notifications.gateway")]
    NotificationsGateway,
    #[value(name = "notifications.local-api")]
    NotificationsLocalApi,
    #[value(name = "notifications.verification")]
    NotificationsVerification,
    #[value(name = "connect-on-launch")]
    ConnectOnLaunch,
    #[value(name = "appearance")]
    Appearance,
    #[value(name = "update-channel")]
    UpdateChannel,
    #[value(name = "local-api.listen-address")]
    ListenAddress,
    #[value(name = "local-api.allow-network-access")]
    AllowNetworkAccess,
    #[value(name = "local-api.port")]
    Port,
    #[value(name = "local-api.client-host")]
    ClientHost,
    #[value(name = "web-ui.enabled")]
    WebUi,
    #[value(name = "web-ui.port")]
    WebUiPort,
    #[value(name = "web-ui.listen-address")]
    WebUiListenAddress,
    #[value(name = "web-ui.allow-network-access")]
    WebUiAllowNetworkAccess,
    #[value(name = "web-ui.client-host")]
    WebUiClientHost,
    #[value(name = "web-ui.password")]
    WebUiPassword,
}

impl fmt::Display for SettingsKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = self.to_possible_value();
        formatter.write_str(value.as_ref().map_or("", |value| value.get_name()))
    }
}

#[derive(Subcommand)]
pub enum Settings {
    /// Stop protection and reset background service settings, preserving profiles, keys and usage.
    Reset,
    /// Show the settings in effect, the settings file paths and web UI status. Never shows secrets.
    Show,
    /// Print the JSON Schema of config.toml for editors and validators.
    Schema,
    /// Change one setting. This may restart the Local API or protection.
    Set {
        /// The setting's dotted path in config.toml, for example web-ui.enabled.
        #[arg(value_enum)]
        key: SettingsKey,
        /// Boolean keys use true/false; appearance uses system/light/dark; update-channel uses beta/stable.
        /// "" clears local-api.client-host or web-ui.client-host. web-ui.password uses --value-stdin
        /// or the hidden prompt and cannot be cleared.
        value: Option<String>,
        /// Read the web-ui.password value from stdin instead of a hidden terminal prompt.
        #[arg(long)]
        value_stdin: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_filters_take_unix_seconds_or_a_duration_before_now() {
        let now = 1_000_000;
        assert_eq!(time_before("1700000000", now), Ok(1_700_000_000));
        assert_eq!(time_before("30m", now), Ok(now - 30 * 60));
        assert_eq!(time_before("24h", now), Ok(now - 24 * 60 * 60));
        assert_eq!(time_before("7d", now), Ok(now - 7 * 24 * 60 * 60));
        assert_eq!(time_before("99999d", now), Ok(0));
        for invalid in ["", "d", "7w", "-1d", "1.5h", "7 d"] {
            assert!(time_before(invalid, now).is_err(), "{invalid}");
        }
    }
}
