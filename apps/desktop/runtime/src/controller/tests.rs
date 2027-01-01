use super::*;
use desktop_core::contracts::{AppState, UsageSummary};

impl DesktopRuntime {
    fn set_profile_key(&self, id: &str, key: &str) -> Result<(), Error> {
        let profile = &self.settings.config()?.profiles[id];
        self.set_profile_credential(
            id,
            Some(crate::settings::ProfileCredential::bound(
                key.into(),
                profile,
            )),
        )
    }

    fn queue_cleanup(&self, profile: &str, action: &str, key: &str) {
        self.queue_retired(RetiredCredential {
            profile_id: profile.into(),
            action: action.into(),
            provider: ServiceProvider::Redpill,
            key: key.into(),
            revoke: false,
            extra: Default::default(),
        })
        .unwrap();
    }
}

fn available_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

const WORK_PROFILE: &str = r#"[profiles.work]
name = "Work"
provider = "custom"
remote-url = "https://new.invalid"
"#;

fn work_profile(url: &str) -> ConfidentialProfileInput {
    ConfidentialProfileInput {
        id: "work".into(),
        name: "Work".into(),
        provider: ServiceProvider::Custom,
        remote_url: url.into(),
    }
}

struct NoVerifier;
impl VerifierLauncher for NoVerifier {
    fn spawn(
        &self,
        _: crate::verifier_session::VerifierConfig,
        _: crate::verifier_session::VerifierEventSink,
        _: tokio::sync::mpsc::Sender<ProxyEvent>,
    ) -> Result<Box<dyn crate::verifier_session::VerifierTask>, String> {
        Err("No verifier in this listener test".to_string())
    }
}

fn run_child(test: &str, flag: &str, value: &str, home: &std::path::Path) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("controller::tests::{test}"),
            "--nocapture",
        ])
        .env(flag, value)
        .env(desktop_core::paths::HOME_OVERRIDE_ENV, home)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("running 1 test"),
        "{test}: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Isolate both the test home and any listeners inherited across a fork.
fn in_isolated_process(test: &str) -> bool {
    const CHILD: &str = "PAP_TEST_CONTROLLER_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(test) {
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    run_child(test, CHILD, test, home.path());
    false
}

#[test]
fn launch_requires_instance_ownership_before_initialization() {
    const CASE_ENV: &str = "PAP_TEST_INSTANCE_OWNERSHIP";
    if let Ok(case) = std::env::var(CASE_ENV) {
        let executor = tokio::runtime::Runtime::new().unwrap();
        let result = DesktopRuntime::launch(RuntimeOptions {
            launcher: Arc::new(NoVerifier),
            helper_path: app_data_dir().unwrap().join("helper"),
            #[cfg(not(all(target_os = "macos", feature = "mac-app-store")))]
            staged_helper: None,
            task_runtime: executor.handle().clone(),
            agent_configuration: true,
            agent_access_error: None,
            #[cfg(all(target_os = "macos", feature = "mac-app-store"))]
            agent_home: Some(app_data_dir().unwrap()),
        });
        let error = result
            .err()
            .expect("Launch must refuse an unavailable lock");
        match case.as_str() {
            "held" => assert_eq!(error, LaunchError::AlreadyRunning),
            "invalid" => assert!(error
                .to_string()
                .starts_with("Cannot take the instance lock:")),
            _ => panic!("Unknown instance ownership test case"),
        }
        return;
    }

    for case in ["held", "invalid"] {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join(".private-ai-proxy");
        std::fs::create_dir(&data).unwrap();
        let _owner = if case == "held" {
            Some(lock::instance(&data).unwrap().unwrap())
        } else {
            std::fs::create_dir(data.join("instance.lock")).unwrap();
            None
        };
        run_child(
            "launch_requires_instance_ownership_before_initialization",
            CASE_ENV,
            case,
            home.path(),
        );
        let entries: Vec<_> = std::fs::read_dir(&data)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("instance.lock")]);
    }
}

fn test_runtime(
    executor: &tokio::runtime::Runtime,
    directory: &std::path::Path,
) -> Arc<DesktopRuntime> {
    test_runtime_with(executor, directory, Arc::new(NoVerifier))
}

fn test_runtime_with(
    executor: &tokio::runtime::Runtime,
    directory: &std::path::Path,
    launcher: Arc<dyn VerifierLauncher>,
) -> Arc<DesktopRuntime> {
    let (events, receiver) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let usage = Arc::new(UsageStore::memory().unwrap());
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        usage.clone(),
        launcher,
        executor.handle().clone(),
        AppState::default(),
    ));
    let local_state = Arc::new(LocalState::open(directory));
    Arc::new(DesktopRuntime {
        usage_writer: UsageWriter::start(executor.handle(), &manager, receiver),
        manager,
        proxy,
        usage,
        settings: Arc::new(Settings::open(directory.join("settings")).0),
        settings_watcher: Mutex::new(None),
        local_state: local_state.clone(),
        data_dir: directory.to_path_buf(),
        credentials: ClientCredentials::from_files(TokenFiles::new(directory)),
        account_login: tokio::sync::Mutex::new(None),
        account_save: Mutex::new(None),
        balances: crate::balance_cache::BalanceCache::default(),
        endpoint: EndpointRuntime::new(executor.handle().clone()),
        agent_policy: Mutex::new(()),
        reported_agents: Mutex::new(Vec::new()),
        verified_catalog: Mutex::new(None),
        lifecycle: tokio::sync::Mutex::new(()),
        exiting: AtomicBool::new(false),
        helper_path: directory.join("helper"),
        #[cfg(not(all(target_os = "macos", feature = "mac-app-store")))]
        staged_helper: Some(directory.join("helper")),
        agent_configuration: true,
        agent_access_error: None,
        #[cfg(all(target_os = "macos", feature = "mac-app-store"))]
        agent_home: Some(directory.to_path_buf()),
        recovery: crate::recovery::Recovery::default(),
        instance: None,
        web_ui: crate::web_ui::WebUi::new(executor.handle().clone(), local_state),
        admission: Arc::default(),
    })
}

#[test]
fn completed_authorization_is_staged_until_explicit_save_and_bound_to_its_provider() {
    use crate::account_login::{Authorization, Credential, PendingLogin};
    use desktop_core::account::LoginPresentation;
    use desktop_core::contracts::{ProfileAuth, ServiceProvider};
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    executor.block_on(async {
        let profile = ConfidentialProfileInput {
            id: "profile-test".into(),
            name: "Phala".into(),
            provider: ServiceProvider::Phala,
            remote_url: "https://rapid.inference.phala.com".into(),
        };
        let auth = ProfileAuth::OAuth {
            account_id: "account-test".into(),
            account_name: Some("Personal".into()),
            images: None,
            scope: None,
            funding: None,
            overflow_to_credits: None,
        };
        let expected = auth.clone();
        let worker = tokio::spawn(async move {
            Ok(Authorization::Inference(Credential {
                key: "secret-not-for-the-renderer".into(),
                auth,
            }))
        });
        *runtime.account_login.lock().await = Some(PendingLogin::new(
            LoginPresentation {
                id: "login-test".into(),
                url: "https://cloud.phala.com/cli/verify".into(),
                user_code: None,
            },
            profile.clone(),
            worker,
        ));
        let completed = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if let Some(auth) = runtime
                    .poll_account_login("login-test".into())
                    .await
                    .unwrap()
                {
                    break auth;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(completed.auth, expected);
        assert!(!serde_json::to_string(&completed)
            .unwrap()
            .contains("secret-not-for-the-renderer"));
        assert_eq!(
            runtime
                .poll_account_login("login-test".into())
                .await
                .unwrap()
                .map(|details| details.auth),
            Some(expected)
        );
        assert!(runtime.state().profiles.is_empty());
        let different_provider = ConfidentialProfileInput {
            provider: ServiceProvider::Redpill,
            remote_url: "https://rapid.api.redpill.ai".into(),
            ..profile
        };
        assert_eq!(
            runtime
                .save_account_login("login-test".into(), different_provider, None, None, None)
                .await
                .unwrap_err()
                .to_string(),
            "Sign in to the selected provider again."
        );
        // A different editor must not replace the active authorization.
        let other = ConfidentialProfileInput {
            id: "another-profile".into(),
            name: "Other".into(),
            provider: ServiceProvider::Custom,
            remote_url: "https://example.com".into(),
        };
        assert!(runtime
            .begin_account_login(other.clone())
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("other window"));
        // Simulate a saved authorization left behind by a closed window.
        runtime
            .account_login
            .lock()
            .await
            .as_mut()
            .unwrap()
            .mark_saved();
        let reopened = ConfidentialProfileInput {
            id: "profile-test".into(),
            ..other
        };
        assert_eq!(
            runtime
                .begin_account_login(reopened)
                .await
                .err()
                .unwrap()
                .to_string(),
            "Account sign-in is only available for Phala and RedPill."
        );
        assert!(runtime.state().profiles.is_empty());
        assert!(runtime.account_login.lock().await.is_none());
        assert!(!directory.path().join("settings/credentials.toml").exists());
    });
}

/// The key is issued, but Cloud cannot say what it is for: waiting ends with a
/// message the app and the CLI can show, or at once when the user cancels.
#[test]
fn an_approved_phala_sign_in_that_cannot_finish_expires_clearly_and_can_be_cancelled() {
    use crate::account_login::tests::{expire, phala_pending};
    use axum::{http::StatusCode, routing::get};
    use desktop_core::protocol::{Command, ErrorCode};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let poll = || {
        crate::dispatch::dispatch(
            &runtime,
            Command::PollAccountLogin {
                id: "login-test".into(),
            },
        )
    };
    executor.block_on(async {
        // The authorization's own expiry, the whole sign-in's, and Cancel.
        for case in ["authorization", "sign-in", "cancel"] {
            let reads = Arc::new(AtomicUsize::new(0));
            let counted = reads.clone();
            let unavailable = get(move || async move {
                counted.fetch_add(1, Ordering::SeqCst);
                StatusCode::BAD_GATEWAY
            });
            let expires = if case == "authorization" { 4 } else { 60 };
            let (pending, _, mints, _server) = phala_pending(&[], unavailable, expires).await;
            *runtime.account_login.lock().await = Some(pending);
            tokio::time::timeout(Duration::from_secs(10), async {
                while reads.load(Ordering::SeqCst) < 2 {
                    assert!(poll().await.unwrap().is_null());
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            match case {
                "cancel" => {
                    crate::dispatch::dispatch(
                        &runtime,
                        Command::CancelAccountLogin {
                            id: "login-test".into(),
                        },
                    )
                    .await
                    .unwrap();
                    assert!(runtime.account_login.lock().await.is_none());
                }
                _ => {
                    if case == "sign-in" {
                        expire(runtime.account_login.lock().await.as_mut().unwrap());
                    }
                    let error = tokio::time::timeout(Duration::from_secs(10), async {
                        loop {
                            match poll().await {
                                Ok(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                                Err(error) => break error,
                            }
                        }
                    })
                    .await
                    .unwrap();
                    assert_eq!(error.code, ErrorCode::AccountError, "{case}");
                    assert_eq!(
                        error.message,
                        "Account: The sign-in expired before it finished. Sign in again."
                    );
                }
            }
            if case != "sign-in" {
                // The worker is gone: nothing asks Cloud again.
                tokio::time::sleep(Duration::from_millis(100)).await;
                let stopped = reads.load(Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(1500)).await;
                assert_eq!(reads.load(Ordering::SeqCst), stopped, "{case}");
            }
            assert_eq!(mints.load(Ordering::SeqCst), 1, "{case}");
        }
    });
}

/// The desktop's automatic save can fail after the key is issued, for example
/// while writing credentials; Retry must save the same key. Phala's approval
/// page chose its billing, so neither attempt sends one.
#[test]
fn phala_save_retry_reuses_the_issued_key_for_either_billing() {
    use crate::account_login::tests::{phala_pending, phala_self, phala_self_route};
    use desktop_core::contracts::{AccountFunding, ProfileAuth};
    use serde_json::json;
    for (name, funding) in [
        ("credits", AccountFunding::Credits),
        ("subscription", AccountFunding::Subscription),
    ] {
        let executor = tokio::runtime::Runtime::new().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let runtime = test_runtime(&executor, directory.path());
        let credentials = directory.path().join("settings/credentials.toml");
        executor.block_on(async {
            let (pending, profile, mints, _server) = phala_pending(
                &[],
                phala_self_route(phala_self(json!({"funding": name}))),
                60,
            )
            .await;
            *runtime.account_login.lock().await = Some(pending);
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while runtime
                    .poll_account_login("login-test".into())
                    .await
                    .unwrap()
                    .is_none()
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let save = |funding| {
                runtime.save_account_login(
                    "login-test".into(),
                    profile.clone(),
                    None,
                    funding,
                    None,
                )
            };
            // A directory in its place makes writing the credential fail.
            std::fs::create_dir_all(&credentials).unwrap();
            save(None).await.unwrap_err();
            assert!(runtime.account_login.lock().await.is_some(), "{name}");
            std::fs::remove_dir(&credentials).unwrap();
            // A save carrying a billing choice is refused, and the sign-in stays.
            let refused = save(Some(AccountFunding::Credits)).await.unwrap_err();
            assert!(refused.to_string().contains("Phala Cloud approval page"));

            let saved = save(None).await.unwrap();
            assert!(matches!(
                saved.profiles[0].auth,
                ProfileAuth::OAuth { funding: Some(saved), .. } if saved == funding
            ));
            assert_eq!(
                runtime.load_profile_key("profile-test").unwrap().as_deref(),
                Some("sk-test-credential")
            );
            assert_eq!(mints.load(std::sync::atomic::Ordering::SeqCst), 1, "{name}");
        });
    }
}

#[test]
fn offline_removal_queues_cleanup_and_uncommitted_retirement_preserves_active_key() {
    use desktop_core::contracts::{ProfileAuth, ServiceProvider};
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    runtime
        .update_config(|settings| {
            Ok(settings.upsert(
                "profile-test".into(),
                settings_config::Profile {
                    name: "Test".into(),
                    provider: ServiceProvider::Redpill,
                    remote_url: "https://rapid.api.redpill.ai".into(),
                    auth: ProfileAuth::OAuth {
                        account_id: "user_test".into(),
                        account_name: None,
                        images: None,
                        scope: None,
                        funding: None,
                        overflow_to_credits: None,
                    },
                    verified_at: Some(1),
                },
            )?)
        })
        .unwrap();
    runtime
        .set_profile_key("profile-test", "old-secret")
        .unwrap();
    runtime.publish_service_configuration(false).unwrap();
    assert!(runtime.state().api_key_saved);
    executor.block_on(runtime.cleanup_retired()).unwrap();

    // A revocation of the key still in use is dropped without contacting the provider.
    let retired = |key: &str| RetiredCredential {
        profile_id: "profile-test".into(),
        action: "revoke".into(),
        provider: ServiceProvider::Redpill,
        key: key.into(),
        revoke: true,
        extra: Default::default(),
    };
    runtime.queue_retired(retired("old-secret")).unwrap();
    runtime.queue_retired(retired("old-secret")).unwrap();
    assert_eq!(runtime.local_state.read().unwrap().account_cleanup.len(), 1);
    executor.block_on(runtime.cleanup_retired()).unwrap();
    assert!(runtime
        .local_state
        .read()
        .unwrap()
        .account_cleanup
        .is_empty());
    assert_eq!(
        runtime.load_profile_key("profile-test").unwrap().as_deref(),
        Some("old-secret")
    );

    // Removing the profile offline deletes its key and queues the revocation.
    executor
        .block_on(runtime.delete_profile("profile-test".into()))
        .unwrap();
    assert!(runtime.state().profiles.is_empty());
    assert!(runtime.load_profile_key("profile-test").unwrap().is_none());
    let pending: Vec<_> = runtime
        .local_state
        .read()
        .unwrap()
        .account_cleanup
        .into_values()
        .collect();
    assert_eq!(pending, vec![retired("old-secret")]);
    // Device-local: kept with this machine's state, never in the syncable credentials.
    let state = std::fs::read_to_string(directory.path().join("local-state.json")).unwrap();
    assert!(state.contains("\"accountCleanup\""));
    let credentials =
        std::fs::read_to_string(directory.path().join("settings/credentials.toml")).unwrap();
    assert!(!credentials.contains("old-secret"));
}

#[test]
fn saving_an_offline_profile_does_not_launch_verification() {
    if !in_isolated_process("saving_an_offline_profile_does_not_launch_verification") {
        return;
    }
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = app_data_dir().unwrap();
    std::fs::create_dir_all(&directory).unwrap();
    let runtime = test_runtime(&executor, &directory);
    let profile = ConfidentialProfileInput {
        id: "offline".into(),
        name: "Offline".into(),
        provider: desktop_core::contracts::ServiceProvider::Custom,
        remote_url: "https://offline.invalid".into(),
    };
    let saved = executor
        .block_on(runtime.save_configuration(profile, Some("test-key".into())))
        .unwrap();
    assert_eq!(saved.active_profile_id, "offline");
    assert_eq!(saved.status, VerificationStatus::Stopped);
    assert!(saved.profiles[0].verified_at.is_none());
    assert!(saved.profiles[0].credential_saved);
    assert!(
        runtime.start(saved.config).is_err(),
        "Start must invoke the missing verifier"
    );
}

/// A switch that would restart protection on a profile without a credential
/// is refused before protection or the active profile changes. Once a switch
/// is applied, a failed start is its resulting status, not a failed switch.
#[test]
fn a_switch_is_refused_only_before_anything_changes() {
    use desktop_core::contracts::ServiceProvider;
    use desktop_core::maintenance::{ProfileBackup, ProfileConfiguration};
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    for id in ["other", "ready"] {
        let profile = ConfidentialProfileInput {
            id: id.into(),
            name: id.into(),
            provider: ServiceProvider::Custom,
            remote_url: format!("https://{id}.invalid"),
        };
        executor
            .block_on(runtime.save_configuration(profile, Some("test-key".into())))
            .unwrap();
    }
    runtime
        .import_profiles(ProfileBackup {
            version: 1,
            profiles: vec![ProfileConfiguration {
                name: "Imported".into(),
                provider: ServiceProvider::Custom,
                remote_url: "https://imported.invalid".into(),
            }],
        })
        .unwrap();
    let state = runtime.state();
    let imported = state
        .profiles
        .iter()
        .find(|profile| !profile.credential_saved)
        .unwrap()
        .id
        .clone();
    runtime.manager.restore_snapshot(AppState {
        status: VerificationStatus::Verified,
        session_active: true,
        ..state.clone()
    });
    let error = runtime.activate_profile(imported.clone()).unwrap_err();
    assert_eq!(
        error.code(),
        desktop_core::protocol::ErrorCode::InvalidState
    );
    let unchanged = runtime.state();
    assert_eq!(unchanged.active_profile_id, "ready");
    assert_eq!(unchanged.status, VerificationStatus::Verified);
    assert!(unchanged.session_active);
    assert_eq!(runtime.settings.config().unwrap().active_profile, "ready");
    // The test verifier cannot start: the switch still applies, and the
    // session it leaves can be stopped.
    let switched = runtime.activate_profile("other".into()).unwrap();
    assert_eq!(switched.active_profile_id, "other");
    assert!(switched.error.is_some());
    assert_eq!(
        switched.protection().action.operation,
        desktop_core::protection::ProtectionOperation::Stop
    );
    // With protection off, the switch only selects what the next start uses.
    runtime.manager.restore_snapshot(state);
    assert_eq!(
        runtime
            .activate_profile(imported.clone())
            .unwrap()
            .active_profile_id,
        imported
    );
}

/// While protection is still starting, a profile change is refused with a
/// reason the caller can act on, and nothing changes.
#[test]
fn a_change_during_a_start_says_which_profile_is_starting() {
    use desktop_core::protocol::ErrorCode;
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let profile = |id: &str, name: &str| ConfidentialProfileInput {
        id: id.into(),
        name: name.into(),
        provider: desktop_core::contracts::ServiceProvider::Custom,
        remote_url: format!("https://{id}.invalid"),
    };
    for (id, name) in [("other", "Other"), ("ready", "Ready")] {
        executor
            .block_on(runtime.save_configuration(profile(id, name), Some("test-key".into())))
            .unwrap();
    }
    let starting = AppState {
        status: VerificationStatus::Verifying,
        session_active: true,
        ..runtime.state()
    };
    runtime.manager.restore_snapshot(starting.clone());

    let refused =
        desktop_core::protocol::Error::from(runtime.activate_profile("other".into()).unwrap_err());
    assert_eq!(refused.code, ErrorCode::Busy);
    assert_eq!(
        refused.message,
        "Protection is starting on Ready; try again when it finishes."
    );
    let refused = executor
        .block_on(runtime.save_configuration(profile("new", "New"), Some("key".into())))
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::Busy);
    assert_eq!(runtime.state().active_profile_id, "ready");
    assert_eq!(runtime.settings.config().unwrap().active_profile, "ready");

    runtime.manager.restore_snapshot(AppState {
        configuration_verification: true,
        ..starting
    });
    assert_eq!(
        runtime
            .activate_profile("other".into())
            .unwrap_err()
            .to_string(),
        "A profile is being verified; try again when it finishes."
    );
}

#[test]
fn account_save_rejects_concurrent_work_and_recovers_after_interruption() {
    use desktop_core::contracts::AccountSaveResult;
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let (sender, receiver) = watch::channel(AccountSaveResult::Running);
    let first = uuid::Uuid::new_v4().to_string();
    let next = uuid::Uuid::new_v4().to_string();
    *runtime.account_save.lock().unwrap() = Some((first.clone(), receiver));
    let begin = |id: &str| {
        runtime
            .begin_account_save(
                id.into(),
                "login-test".into(),
                work_profile("https://work.invalid"),
                None,
                None,
                None,
            )
            .unwrap()
    };
    assert!(matches!(begin(&first), AccountSaveResult::Running));
    assert!(
        matches!(begin(&next), AccountSaveResult::Failed { error } if error.contains("Another save"))
    );
    drop(sender);
    for result in [runtime.account_save_result(&first).unwrap(), begin(&first)] {
        assert!(
            matches!(result, AccountSaveResult::Failed { error } if error.contains("interrupted"))
        );
    }
    let _entered = executor.enter();
    assert!(matches!(begin(&next), AccountSaveResult::Running));
}

/// Answers and published states derive `protection` from the state they
/// carry, so a response never presents a stale one.
#[test]
fn returned_and_published_states_present_their_own_protection() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let published = runtime.subscribe();
    let presents_itself = |value: serde_json::Value| {
        let state: AppState = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            value["protection"],
            serde_json::to_value(state.protection()).unwrap()
        );
    };
    let admission = runtime.admission();
    for command in [
        desktop_core::protocol::Command::Stop {},
        desktop_core::protocol::Command::GetState {},
    ] {
        presents_itself(
            crate::server::execute(&runtime, &admission, executor.handle(), command).unwrap(),
        );
    }
    presents_itself(desktop_core::ui_api::state_event(&published.borrow()).payload);
}

#[test]
fn shutdown_blocks_later_configuration_changes() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    executor
        .block_on(runtime.shutdown(
            desktop_core::protocol::ShutdownMode::Quit,
            true,
            Instant::now() + crate::server::LOCAL_API_DRAIN_BUDGET,
        ))
        .unwrap();
    let state = runtime.state();
    assert_eq!(state.status, VerificationStatus::Stopped);
    assert_eq!(
        runtime.start(state.config).unwrap_err(),
        crate::Error::closing()
    );
    assert!(matches!(
        runtime
            .apply_agent(
                "codex".into(),
                true,
                "revision".into(),
                ConnectOptions::default()
            )
            .unwrap_err(),
        error if error == crate::Error::closing()
    ));
}

#[test]
fn shutdown_stops_waiting_for_a_stuck_command_after_its_bound() {
    use crate::server::DRAIN_TIMEOUT;
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let admission = runtime.admission();
    executor.block_on(async {
        // A command waiting on the network (an account request) keeps its admission.
        let (admitted, running) = tokio::sync::oneshot::channel();
        let stuck = admission.clone();
        tokio::spawn(async move {
            let _command = stuck.mutations.read().await;
            let _ = admitted.send(());
            std::future::pending::<()>().await
        });
        running.await.unwrap();
        let started = tokio::time::Instant::now();
        crate::server::drain_and_stop(
            &runtime,
            &admission,
            desktop_core::protocol::ShutdownMode::Quit,
            true,
            started + crate::server::LOCAL_API_DRAIN_BUDGET,
        )
        .await
        .unwrap();
        let waited = started.elapsed();
        assert!(
            waited >= DRAIN_TIMEOUT && waited < DRAIN_TIMEOUT * 2,
            "{waited:?}"
        );
    });
    assert_eq!(
        runtime.start(runtime.state().config).unwrap_err(),
        crate::Error::closing()
    );
}

#[test]
fn update_restart_preserves_only_an_active_protection_session() {
    for (mode, active, preserved) in [
        (desktop_core::protocol::ShutdownMode::Quit, true, false),
        (
            desktop_core::protocol::ShutdownMode::UpdateRestart,
            true,
            true,
        ),
        (
            desktop_core::protocol::ShutdownMode::UpdateRestart,
            false,
            false,
        ),
    ] {
        let executor = tokio::runtime::Runtime::new().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let runtime = test_runtime(&executor, directory.path());
        if active {
            runtime
                .usage
                .save_active_session("update-session", 123)
                .unwrap();
            runtime.manager.restore_snapshot(AppState {
                status: VerificationStatus::Verified,
                session_id: Some("update-session".into()),
                session_active: true,
                protected_since: Some(123),
                ..Default::default()
            });
        }

        executor.block_on(async {
            let sender = runtime.proxy.event_sender();
            let final_usage = sender.clone().try_reserve_owned().unwrap();
            let deadline = Instant::now() + crate::server::LOCAL_API_DRAIN_BUDGET;
            // An audit can finish after the listener and the verifier have stopped.
            let finish = async {
                sender.closed().await;
                final_usage.send(ProxyEvent {
                    request_id: "in-flight".into(),
                    session_id: "update-session".into(),
                    path: "/v1/responses".into(),
                    input_tokens: Some(31),
                    ..ProxyEvent::default()
                });
            };
            let (result, ()) = tokio::time::timeout_at(deadline, async {
                tokio::join!(runtime.shutdown(mode, true, deadline), finish)
            })
            .await
            .unwrap();
            result.unwrap();
        });
        let resumed = SessionManager::new(
            runtime.proxy.clone(),
            runtime.usage.clone(),
            Arc::new(NoVerifier),
            executor.handle().clone(),
            AppState::default(),
        );
        assert_eq!(
            resumed.snapshot().session_usage.input_tokens,
            if preserved { 31 } else { 0 }
        );
        let state = runtime.state();
        assert_eq!(state.status, VerificationStatus::Stopped);
        assert_eq!(state.reconnecting, preserved);
        assert_eq!(state.session_active, preserved);
        assert_eq!(state.protected_since, preserved.then_some(123));
        assert_eq!(runtime.usage.active_session().unwrap().is_some(), preserved);
    }
}

#[test]
fn local_api_drains_streams_and_releases_its_port_on_shutdown() {
    // Other tests in this binary spawn child processes. On macOS std marks a
    // new socket close-on-exec in a second call after creating it
    // (rust-lang/rust#24237), so a child spawned in between inherits the
    // listener and keeps its port bound after `stop` closed ours. The rebind
    // assertions therefore run in a process of their own.
    if !in_isolated_process("local_api_drains_streams_and_releases_its_port_on_shutdown") {
        return;
    }
    assert_local_api_drain(true, false);
    assert_local_api_drain(false, false);
}

#[test]
fn local_api_stop_releases_port_and_drains_in_flight_stream() {
    assert_local_api_drain(true, true);
}

#[test]
fn local_api_shutdown_closes_idle_keep_alive_connections_promptly() {
    use desktop_core::protocol::ShutdownMode;
    use std::time::Duration;

    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    executor.block_on(async {
        let listener = proxy::bind_std("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = listener.local_addr().unwrap();
        runtime
            .endpoint
            .start(
                runtime.manager.clone(),
                runtime.proxy.clone(),
                listener,
                ListenConfig::default(),
            )
            .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client
            .get(format!("http://{address}/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        response.text().await.unwrap();

        let deadline = Instant::now() + crate::server::LOCAL_API_DRAIN_BUDGET;
        let started = std::time::Instant::now();
        runtime
            .shutdown(ShutdownMode::Quit, true, deadline)
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(proxy::bind_std(address).is_ok());
    });
}

fn assert_local_api_drain(finish_in_time: bool, stop_endpoint: bool) {
    use axum::{
        body::{Body, Bytes},
        http::Request,
        response::Response,
    };
    use desktop_core::protocol::ShutdownMode;
    use std::{convert::Infallible, time::Duration};
    use tokio::sync::oneshot;

    struct StreamingService(Mutex<Option<oneshot::Receiver<()>>>);
    impl proxy::VerifiedService for StreamingService {
        fn call(
            self: Arc<Self>,
            _: Request<Body>,
            _: Option<proxy::ForwardContext>,
        ) -> proxy::VerifiedResponse {
            let finish = self.0.lock().unwrap().take().unwrap();
            Box::pin(async move {
                Response::new(Body::from_stream(async_stream::stream! {
                    yield Ok::<_, Infallible>(Bytes::from_static(b"first"));
                    finish.await.unwrap();
                    yield Ok(Bytes::from_static(b"last"));
                }))
            })
        }
    }

    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    executor.block_on(async {
        let (finish, waiting) = oneshot::channel();
        let token = runtime.client_key().unwrap();
        let mut tokens = TokenSet::default();
        tokens.insert(token.clone(), LOCAL_TOOLS_AGENT.to_string());
        runtime.proxy.set_tokens(tokens);
        runtime.proxy.set_api_key(Some("provider-key".into()));
        runtime.proxy.publish(proxy::Session {
            service: Some(Arc::new(StreamingService(Mutex::new(Some(waiting))))),
            verified: true,
            catalog: Some(
                Catalog::from_remote(&serde_json::json!({"data": [{"id": "test/model"}]}), 1)
                    .unwrap(),
            ),
            ..Default::default()
        });
        let listener = proxy::bind_std("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = listener.local_addr().unwrap();
        runtime
            .endpoint
            .start(
                runtime.manager.clone(),
                runtime.proxy.clone(),
                listener,
                ListenConfig::default(),
            )
            .unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(25))
            .build()
            .unwrap();
        let mut response = client
            .get(format!("http://{address}/v1/usage"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(response.chunk().await.unwrap().unwrap(), "first");

        if stop_endpoint {
            runtime.endpoint.stop().await.unwrap();
            assert!(proxy::bind_std(address).is_ok());
            finish.send(()).unwrap();
            assert_eq!(response.chunk().await.unwrap().unwrap(), "last");
            assert!(response.chunk().await.unwrap().is_none());
            return;
        }

        // An outstanding audit must not extend the deadline on a forced drain.
        let _stalled_audit =
            (!finish_in_time).then(|| runtime.proxy.event_sender().try_reserve_owned().unwrap());
        let budget = crate::server::LOCAL_API_DRAIN_BUDGET;
        let deadline = Instant::now() + budget;
        let worker = runtime.clone();
        let mut shutdown =
            tokio::spawn(async move { worker.shutdown(ShutdownMode::Quit, true, deadline).await });
        let retry = tokio::time::timeout(Duration::from_secs(5), async {
            while !runtime.proxy.draining() {
                tokio::task::yield_now().await;
            }
            loop {
                match client
                    .get(format!("http://{address}/v1/usage"))
                    .bearer_auth(&token)
                    .send()
                    .await
                {
                    Ok(response) => break response,
                    Err(error) if error.is_connect() => tokio::task::yield_now().await,
                    Err(error) => panic!("request during drain failed: {error}"),
                }
            }
        })
        .await
        .expect("Local API did not respond during drain within 5 seconds");
        assert_eq!(retry.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry.headers()[reqwest::header::RETRY_AFTER], "1");
        assert_eq!(retry.headers()[reqwest::header::CONNECTION], "close");
        assert!(proxy::bind_std(address).is_err());
        assert!(!shutdown.is_finished());
        assert!(runtime.proxy.session().verified);
        if finish_in_time {
            finish.send(()).unwrap();
            assert_eq!(response.chunk().await.unwrap().unwrap(), "last");
            assert!(response.chunk().await.unwrap().is_none());
        } else {
            // A paused clock can auto-advance while waiting for loopback I/O.
            // Start one second before the original deadline after the request completes.
            let before_deadline = deadline - Duration::from_secs(1);
            tokio::time::pause();
            tokio::time::advance(before_deadline - Instant::now()).await;
            assert!(!shutdown.is_finished());
            assert!(runtime.proxy.session().verified);
            tokio::time::advance(Duration::from_secs(1)).await;
            tokio::time::timeout_at(deadline + Duration::from_millis(100), &mut shutdown)
                .await
                .expect("Local API exceeded its drain budget")
                .unwrap()
                .unwrap();
            assert!(finish.send(()).is_err());
            assert!(!runtime.proxy.session().verified);
            tokio::time::resume();
        }
        if finish_in_time {
            shutdown.await.unwrap().unwrap();
            assert!(!runtime.proxy.session().verified);
        }
        assert!(proxy::bind_std(address).is_ok());
    });
}

#[test]
fn recovery_keeps_agent_routes_and_tokens_but_pauses_their_requests() {
    if !in_isolated_process("recovery_keeps_agent_routes_and_tokens_but_pauses_their_requests") {
        return;
    }
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = app_data_dir().unwrap();
    std::fs::create_dir_all(&directory).unwrap();
    let home =
        std::path::PathBuf::from(std::env::var_os(desktop_core::paths::HOME_OVERRIDE_ENV).unwrap());
    let mut runtime = test_runtime(&executor, &directory);
    let runtime_options = Arc::get_mut(&mut runtime).unwrap();
    runtime_options.instance = lock::instance(&directory).unwrap();
    #[cfg(all(target_os = "macos", feature = "mac-app-store"))]
    {
        runtime_options.agent_home = Some(home.clone());
    }
    // Agents are detected by their configuration folders.
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(&runtime.helper_path, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&runtime.helper_path, std::fs::Permissions::from_mode(0o700))
            .unwrap();
    }
    let agent = Agent::ClaudeCode;
    let path = home.join(".claude/settings.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let original = r#"{"env":{"ANTHROPIC_BASE_URL":"https://api.anthropic.com"}}"#;
    std::fs::write(&path, original).unwrap();
    let catalog =
        Catalog::from_remote(&serde_json::json!({"data":[{"id":"test/model"}]}), 1).unwrap();
    let projector = runtime.current_projector().unwrap();
    let options = ConnectOptions {
        default_model: Some("test/model".into()),
        ..ConnectOptions::default()
    };
    let preview = projector
        .preview(agent, true, Some(&catalog), &options)
        .unwrap();
    projector
        .apply(agent, true, &preview.revision, Some(&catalog), &options)
        .unwrap();
    let projected = std::fs::read(&path).unwrap();
    let credential_directory = if cfg!(all(target_os = "macos", feature = "mac-app-store")) {
        home.join(format!(".{}-agents", desktop_core::brand::APP_IDENTIFIER))
    } else {
        directory.clone()
    };
    let files = TokenFiles::new(&credential_directory);
    let token = files.read(agent.id()).unwrap().unwrap();
    let verified = AppState {
        status: VerificationStatus::Verified,
        api_key_saved: true,
        session_active: true,
        config: StartConfig {
            remote_url: "https://rapid.inference.phala.com".into(),
        },
        ..Default::default()
    };
    runtime.manager.restore_snapshot(verified.clone());
    runtime.proxy.publish(proxy::Session {
        verified: true,
        catalog: Some(catalog.clone()),
        ..Default::default()
    });
    runtime
        .publish_agent_tokens(projector.scan(Some(&catalog)).unwrap().1)
        .unwrap();
    assert_eq!(runtime.proxy.tokens().agent_for(&token), Some(agent.id()));
    runtime.reconcile_agents().unwrap();
    assert!(!credential_directory
        .join("codex-model-catalog.json")
        .exists());
    let preview = runtime
        .preview_agent("codex".into(), true, options.clone())
        .unwrap();
    runtime
        .apply_agent("codex".into(), true, preview.revision, options)
        .unwrap();
    let codex_config = home.join(".codex/config.toml");
    let config = std::fs::read_to_string(&codex_config).unwrap();
    let doc =
        agent_bridge::config_doc::ConfigDoc::parse(agent_bridge::config_doc::Format::Toml, &config)
            .unwrap();
    let catalog_path = doc.get_str(&["model_catalog_json"]).unwrap();
    let expected = std::fs::read(&catalog_path).unwrap();
    let codex_token = files.read("codex").unwrap();
    // The remote revision stays unchanged while the generated local file is lost or damaged.
    for damaged in [None, Some(b"{".as_slice()), Some(b"\xff".as_slice())] {
        match damaged {
            None => std::fs::remove_file(&catalog_path).unwrap(),
            Some(bytes) => std::fs::write(&catalog_path, bytes).unwrap(),
        }
        runtime.reconcile_agents().unwrap();
        let statuses = runtime.list_agents().unwrap();
        let codex = statuses.iter().find(|status| status.id == "codex").unwrap();
        assert!(codex.authorized && codex.attention.is_none());
        assert_eq!(std::fs::read(&catalog_path).unwrap(), expected);
        assert_eq!(std::fs::read_to_string(&codex_config).unwrap(), config);
        assert_eq!(files.read("codex").unwrap(), codex_token);
    }
    // A failed Codex repair must not delay revoking a drifted Claude route.
    std::fs::remove_file(&catalog_path).unwrap();
    std::fs::create_dir(&catalog_path).unwrap();
    assert!(runtime.reconcile_agents().is_err());
    std::fs::remove_dir(&catalog_path).unwrap();
    assert_eq!(runtime.proxy.tokens().agent_for(&token), Some(agent.id()));
    std::fs::write(&path, original).unwrap();
    runtime.reconcile_agents().unwrap();
    assert_eq!(runtime.proxy.tokens().agent_for(&token), None);
    std::fs::write(&path, &projected).unwrap();
    runtime.recovery.agents_finished(false);
    runtime.reconcile_agents().unwrap();
    assert_eq!(std::fs::read(&catalog_path).unwrap(), expected);
    // The error type the Local API answers an agent presenting `token` with.
    let refusal = |token: &str| {
        use tower::ServiceExt;
        let request = axum::http::Request::post("/v1/messages")
            .header("x-api-key", token)
            .body(axum::body::Body::from(r#"{"model":"test/model"}"#))
            .unwrap();
        let response = executor
            .block_on(agent_bridge::proxy::router(runtime.proxy.clone()).oneshot(request))
            .unwrap();
        let body = executor
            .block_on(axum::body::to_bytes(response.into_body(), 64 * 1024))
            .unwrap();
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["error"]["type"]
            .as_str()
            .unwrap()
            .to_string()
    };
    runtime.recovery.available.store(false, Ordering::Release);
    runtime.recovery.request();
    runtime.recover_network().unwrap();
    let statuses = runtime.list_agents().unwrap();
    assert!(statuses.iter().all(|status| !status.authorized));
    // Its token stays recognized, so the agent learns that requests are
    // paused rather than that it must reconnect.
    assert_eq!(refusal(&token), "gateway_not_verified");
    assert_eq!(std::fs::read(&path).unwrap(), projected);
    // A verification failure or block keeps the agents pointed at the Local
    // API, which refuses them; the original provider never gets their requests.
    for status in [VerificationStatus::Error, VerificationStatus::Stopped] {
        runtime.manager.restore_snapshot(AppState {
            status,
            ..verified.clone()
        });
        runtime.reload_agent_tokens().unwrap();
        assert!(runtime
            .list_agents()
            .unwrap()
            .iter()
            .all(|status| !status.authorized));
        assert_eq!(refusal(&token), "gateway_not_verified");
        assert_eq!(std::fs::read(&path).unwrap(), projected);
    }
    let reverify = || {
        runtime.manager.restore_snapshot(verified.clone());
        runtime.proxy.publish(proxy::Session {
            verified: true,
            catalog: Some(catalog.clone()),
            ..Default::default()
        });
        runtime.reconcile_agents().unwrap();
        assert!(runtime
            .list_agents()
            .unwrap()
            .iter()
            .any(|status| status.id == agent.id() && status.authorized));
    };
    reverify();
    assert_eq!(
        files.read(agent.id()).unwrap().as_deref(),
        Some(token.as_str())
    );
    assert_eq!(std::fs::read(&path).unwrap(), projected);
    // So does a restart for a profile switch or a settings reload.
    runtime.stop_with_reconnect(true).unwrap();
    assert_eq!(refusal(&token), "gateway_not_verified");
    assert_eq!(std::fs::read(&path).unwrap(), projected);
    reverify();
    // Only the user ending the session restores the original configuration.
    runtime.stop().unwrap();
    assert!(files.read(agent.id()).unwrap().is_some());
    assert_eq!(refusal(&token), "unauthorized");
    let restored =
        || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        restored(),
        serde_json::from_str::<serde_json::Value>(original).unwrap()
    );
    // Verified again, the agent is projected again; an update restart keeps
    // it for the updated backend to resume.
    reverify();
    let token = files.read(agent.id()).unwrap().unwrap();
    let reprojected = std::fs::read(&path).unwrap();
    assert_ne!(
        restored(),
        serde_json::from_str::<serde_json::Value>(original).unwrap()
    );
    // A Local API address change while the session goes on offline rewrites
    // the projection to the new address rather than restoring it.
    let port = available_port();
    runtime.manager.restore_snapshot(AppState {
        status: VerificationStatus::Stopped,
        reconnecting: true,
        ..verified.clone()
    });
    runtime.recovery.available.store(false, Ordering::Release);
    // A profile selected in the same edit must keep the offline session
    // paused and retarget its agents without starting an unverified route.
    std::fs::write(
        directory.join("settings/config.toml"),
        format!("[local-api]\nport = {port}\n{WORK_PROFILE}"),
    )
    .unwrap();
    executor.block_on(runtime.apply_settings_files());
    let state = runtime.state();
    assert_eq!(state.active_profile_id, "work");
    assert!(state.session_active && state.reconnecting && runtime.recovery.pending());
    let moved = std::fs::read(&path).unwrap();
    assert_ne!(moved, reprojected);
    assert!(String::from_utf8_lossy(&moved).contains(&format!("127.0.0.1:{port}")));
    assert_eq!(refusal(&token), "gateway_not_verified");
    // Before this backend has verified a catalog there is nothing to rewrite
    // them from: they keep the address they have, never their own provider.
    *runtime.verified_catalog.lock().unwrap() = None;
    let port = available_port();
    executor
        .block_on(runtime.apply_local_api(
            ListenConfig {
                port,
                ..ListenConfig::default()
            },
            false,
        ))
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), moved);
    executor
        .block_on(runtime.shutdown(
            desktop_core::protocol::ShutdownMode::UpdateRestart,
            true,
            Instant::now() + crate::server::LOCAL_API_DRAIN_BUDGET,
        ))
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), moved);
}

/// A backend that stopped without restoring (an update never relaunched, a
/// crash, a sign-out) left agents projected; uninstalling restores them.
#[cfg(not(all(target_os = "macos", feature = "mac-app-store")))]
#[test]
fn offline_restore_follows_the_journal_only_while_no_backend_runs() {
    if !in_isolated_process("offline_restore_follows_the_journal_only_while_no_backend_runs") {
        return;
    }
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = app_data_dir().unwrap();
    std::fs::create_dir_all(&directory).unwrap();
    let home =
        std::path::PathBuf::from(std::env::var_os(desktop_core::paths::HOME_OVERRIDE_ENV).unwrap());
    let runtime = test_runtime(&executor, &directory);
    let helper = runtime.helper_path.clone();
    std::fs::write(&helper, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    let claude = home.join(".claude/settings.json");
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    // The key the connection takes over is parked in the journal.
    let original = r#"{"env":{"ANTHROPIC_API_KEY":"sk-original","ANTHROPIC_BASE_URL":"https://api.anthropic.com"}}"#;
    std::fs::write(&claude, original).unwrap();
    let catalog =
        Catalog::from_remote(&serde_json::json!({"data":[{"id":"test/model"}]}), 1).unwrap();
    let projector = runtime.current_projector().unwrap();
    let options = ConnectOptions {
        default_model: Some("test/model".into()),
        ..ConnectOptions::default()
    };
    for agent in [Agent::ClaudeCode, Agent::Codex] {
        let preview = projector
            .preview(agent, true, Some(&catalog), &options)
            .unwrap();
        projector
            .apply(agent, true, &preview.revision, Some(&catalog), &options)
            .unwrap();
    }
    drop(runtime);
    let projected = std::fs::read(&claude).unwrap();
    assert!(!String::from_utf8_lossy(&projected).contains("sk-original"));
    // Restore all was interrupted after Codex's tombstone was written.
    let store_path = directory.join("agent-connections.json");
    let mut store: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).unwrap()).unwrap();
    store["codex"]["disabled"] = true.into();
    store["codex"]["cleanup_pending"] = true.into();
    std::fs::write(&store_path, serde_json::to_vec(&store).unwrap()).unwrap();
    let files = TokenFiles::new(&directory);
    let codex_config = home.join(".codex/config.toml");
    let snapshot = || {
        [
            &claude,
            &codex_config,
            &store_path,
            &directory.join(crate::local_state::LOCAL_STATE_FILE),
        ]
        .map(|path| std::fs::read(path).unwrap())
    };

    // The backend saved its protection session before it stopped without
    // ending it; the next backend start resumes a saved session.
    let usage = directory.join(USAGE_DATABASE);
    UsageStore::open(usage.clone())
        .unwrap()
        .save_active_session("interrupted", 1)
        .unwrap();
    let resumes = || {
        let (events, _) = tokio::sync::mpsc::channel(8);
        SessionManager::new(
            ProxyState::new(events, std::time::Duration::ZERO).unwrap(),
            Arc::new(UsageStore::open(usage.clone()).unwrap()),
            Arc::new(NoVerifier),
            executor.handle().clone(),
            AppState::default(),
        )
        .snapshot()
        .reconnecting
    };
    assert!(resumes());

    // A running backend owns the agents; nothing is touched.
    let before = snapshot();
    let backend = lock::instance(&directory).unwrap().unwrap();
    assert_eq!(restore_agents_offline(helper.clone(), false), Ok(None));
    assert_eq!(snapshot(), before);
    assert!(files.read(Agent::ClaudeCode.id()).unwrap().is_some());
    assert!(resumes());
    drop(backend);

    let statuses = restore_agents_offline(helper.clone(), false)
        .unwrap()
        .unwrap();
    let restored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&claude).unwrap()).unwrap();
    assert_eq!(
        restored,
        serde_json::from_str::<serde_json::Value>(original).unwrap()
    );
    assert!(files.read(Agent::ClaudeCode.id()).unwrap().is_some());
    assert!(files.read(Agent::Codex.id()).unwrap().is_none());
    let codex = std::fs::read_to_string(&codex_config).unwrap();
    let doc =
        agent_bridge::config_doc::ConfigDoc::parse(agent_bridge::config_doc::Format::Toml, &codex)
            .unwrap();
    assert_eq!(doc.get_str(&["model_provider"]), None);
    let status = |id: &str| statuses.iter().find(|status| status.id == id).unwrap();
    // Claude Code is suspended as a stop suspends it; the interrupted
    // disconnect of Codex is completed.
    let suspended = status(Agent::ClaudeCode.id());
    assert!(suspended.recorded && !suspended.connected && !suspended.authorized);
    assert!(!status(Agent::Codex.id()).recorded);
    // The session ended as a stop ends it, so no start resumes it and
    // projects the agents again.
    assert!(!resumes());

    // Restoring again changes nothing.
    let after = snapshot();
    assert_eq!(
        restore_agents_offline(helper.clone(), false),
        Ok(Some(statuses))
    );
    assert_eq!(snapshot(), after);

    // The next protected session projects the suspended agent again.
    let runtime = test_runtime(&executor, &directory);
    assert!(runtime
        .current_projector()
        .unwrap()
        .reconcile(Some(&catalog))
        .unwrap()
        .is_empty());
    assert!(files.read(Agent::ClaudeCode.id()).unwrap().is_some());
    assert!(files.read(Agent::Codex.id()).unwrap().is_none());
}

#[test]
fn network_loss_revokes_session_and_manual_stop_cancels_recovery() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    runtime.manager.restore_snapshot(AppState {
        status: VerificationStatus::Verified,
        session_id: Some("network-session".into()),
        session_active: true,
        protected_since: Some(123),
        session_usage: UsageSummary {
            requests: 7,
            ..Default::default()
        },
        config: StartConfig {
            remote_url: "https://rapid.inference.phala.com".into(),
        },
        ..Default::default()
    });
    runtime.proxy.publish(proxy::Session {
        verified: true,
        ..Default::default()
    });
    runtime.recovery.available.store(false, Ordering::Release);
    runtime.system_resumed();
    let operation = runtime.lifecycle.try_lock().unwrap();
    runtime.recover_network().unwrap();
    assert!(runtime.recovery.needs_check());
    drop(operation);
    let mut verifying = runtime.state();
    verifying.status = VerificationStatus::Verifying;
    runtime.manager.restore_snapshot(verifying.clone());
    runtime.recovery.available.store(true, Ordering::Release);
    runtime.recover_network().unwrap();
    assert!(runtime.recovery.needs_check());
    runtime.recovery.available.store(false, Ordering::Release);
    runtime.manager.restore_snapshot(verifying);
    runtime.recover_network().unwrap();
    assert!(!runtime.recovery.needs_check());
    assert!(!runtime.proxy.session().verified);
    assert_eq!(runtime.state().status, VerificationStatus::Stopped);
    assert!(runtime.state().reconnecting);
    assert_eq!(
        runtime.state().session_id.as_deref(),
        Some("network-session")
    );
    assert_eq!(runtime.state().protected_since, Some(123));
    assert_eq!(runtime.state().session_usage.requests, 7);
    assert!(runtime.recovery.pending());
    runtime.stop().unwrap();
    assert!(!runtime.state().reconnecting);
    assert!(runtime.state().protected_since.is_none());
    assert!(!runtime.recovery.pending());
    runtime.recovery.available.store(true, Ordering::Release);
    runtime.recover_network().unwrap();
    assert_eq!(runtime.state().status, VerificationStatus::Stopped);
}

#[test]
fn failed_and_noop_imports_preserve_recovery_and_monitor_state() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    runtime.recovery.wait();
    runtime.system_resumed();
    assert!(runtime
        .import_profiles(desktop_core::maintenance::ProfileBackup {
            version: 99,
            profiles: vec![]
        })
        .is_err());
    assert!(runtime.recovery.pending());
    assert!(runtime.recovery.needs_check());
    assert_eq!(
        runtime
            .import_profiles(desktop_core::maintenance::ProfileBackup {
                version: 1,
                profiles: vec![]
            })
            .unwrap()
            .imported,
        0
    );
    assert!(runtime.recovery.pending());
    assert!(runtime.recovery.needs_check());
    let snapshot = runtime.state();
    assert!(runtime.set_wake_monitor_available(false));
    assert!(!runtime.set_wake_monitor_available(false));
    runtime.manager.restore_snapshot(snapshot);
    assert_eq!(runtime.state().wake_monitor_available, Some(false));
    runtime.stop().unwrap();
    assert!(!runtime.recovery.needs_check());
    assert_eq!(runtime.state().wake_monitor_available, Some(false));
    assert!(runtime.set_wake_monitor_available(true));
    assert_eq!(runtime.state().wake_monitor_available, Some(true));
}

#[test]
fn client_key_rotation_preserves_agent_tokens_and_fails_closed() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let original = runtime.client_key().unwrap();
    let mut tokens = TokenSet::default();
    tokens.insert(original.clone(), LOCAL_TOOLS_AGENT.to_string());
    tokens.insert("agent-token".to_string(), "codex".to_string());
    runtime.proxy.set_tokens(tokens);

    let rotated = runtime.rotate_client_key().unwrap();
    // Subscribers arriving after rotation must see the new non-secret revision.
    assert_eq!(runtime.subscribe().borrow().client_key_revision, 1);
    assert_eq!(
        runtime.subscribe().borrow().client_key_available,
        Some(true)
    );
    assert_ne!(rotated, original);
    assert_eq!(runtime.client_key().unwrap(), rotated);
    assert_eq!(runtime.proxy.tokens().agent_for(&original), None);
    assert_eq!(
        runtime.proxy.tokens().agent_for(&rotated),
        Some(LOCAL_TOOLS_AGENT)
    );
    assert_eq!(
        runtime.proxy.tokens().agent_for("agent-token"),
        Some("codex")
    );

    let token_path = TokenFiles::new(directory.path()).path(LOCAL_TOOLS_AGENT);
    std::fs::remove_file(&token_path).unwrap();
    std::fs::create_dir(&token_path).unwrap();
    assert!(runtime.rotate_client_key().is_err());
    assert_eq!(runtime.subscribe().borrow().client_key_revision, 2);
    assert_eq!(
        runtime.subscribe().borrow().client_key_available,
        Some(false)
    );
    assert_eq!(runtime.proxy.tokens().agent_for(&rotated), None);
    assert_eq!(
        runtime.proxy.tokens().agent_for("agent-token"),
        Some("codex")
    );
    // A readable leftover must not be admitted by a later scan or key read.
    std::fs::remove_dir(&token_path).unwrap();
    std::fs::write(&token_path, &rotated).unwrap();
    assert!(runtime.client_key().is_err());
    let active = runtime
        .credentials
        .with_token(runtime.proxy.tokens())
        .unwrap();
    assert_eq!(active.agent_for(&rotated), None);
    assert_eq!(active.agent_for("agent-token"), Some("codex"));
    let replacement = runtime.rotate_client_key().unwrap();
    assert_ne!(replacement, rotated);
    assert_eq!(runtime.client_key().unwrap(), replacement);
}

#[test]
fn occupied_listener_preserves_previous_endpoint_and_serializes_mutations() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    executor.block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let old_listener = proxy::bind_std("127.0.0.1:0".parse().unwrap()).unwrap();
        let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let config = ListenConfig {
            port: old_listener.local_addr().unwrap().port(),
            ..ListenConfig::default()
        };
        let original = settings_config::resolve_local_api(config.clone()).unwrap();
        let runtime = test_runtime(&executor, temp.path());
        runtime
            .manager
            .set_endpoint(config.clone(), Ok(original.endpoint.clone()));
        runtime
            .endpoint
            .start(
                runtime.manager.clone(),
                runtime.proxy.clone(),
                old_listener,
                config.clone(),
            )
            .unwrap();
        let gate = runtime.lifecycle.lock().await;
        assert_eq!(runtime.stop().unwrap_err(), crate::Error::busy());
        assert_eq!(
            runtime
                .save_local_api_config(config.clone())
                .await
                .unwrap_err(),
            crate::Error::busy()
        );
        drop(gate);
        let candidate = ListenConfig {
            port: occupied.local_addr().unwrap().port(),
            ..config.clone()
        };
        // A secondary instance cannot touch the listener or persisted config.
        assert!(runtime
            .save_local_api_config(candidate.clone())
            .await
            .unwrap_err()
            .to_string()
            .contains("primary"));
        assert!(std::net::TcpStream::connect(original.bind).is_ok());
        // A failed reservation keeps the existing listener alive.
        assert!(runtime
            .rebind_local_api(
                candidate.clone(),
                original.clone(),
                settings_config::resolve_local_api(candidate).unwrap()
            )
            .await
            .is_err());
        let state = runtime.state();
        assert_eq!(state.local_api, config);
        assert_eq!(state.proxy_url.as_deref(), Some(original.endpoint.as_str()));
        assert!(state.endpoint_error.is_none());
        assert!(std::net::TcpStream::connect(original.bind).is_ok());
        runtime.endpoint.stop().await.unwrap();
    });
}

#[test]
fn only_live_protection_allows_agent_projection() {
    let mut state = AppState {
        api_key_saved: true,
        ..AppState::default()
    };
    for status in [
        VerificationStatus::Stopped,
        VerificationStatus::Verifying,
        VerificationStatus::Error,
    ] {
        state.status = status;
        assert!(!state.is_protected());
    }
    state.status = VerificationStatus::Verified;
    assert!(state.is_protected());
    state.configuration_verification = true;
    assert!(!state.is_protected());
    state.configuration_verification = false;
    state.api_key_saved = false;
    assert!(!state.is_protected());
    state.api_key_saved = true;
    state.endpoint_error = Some("Listener unavailable".to_string());
    assert!(!state.is_protected());
}

#[test]
fn inactive_agent_integrations_reject_configuration_and_withdraw_tokens() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut runtime = test_runtime(&executor, directory.path());
    let runtime = Arc::get_mut(&mut runtime).unwrap();
    let local_token = runtime.credentials.token().unwrap();
    let mut tokens = TokenSet::default();
    tokens.insert("previous-agent-token".into(), "codex".into());
    tokens.insert(local_token.clone(), LOCAL_TOOLS_AGENT.into());
    runtime.proxy.set_tokens(tokens);
    runtime.agent_configuration = false;
    assert!(runtime.list_agents().unwrap().is_empty());
    runtime.reconcile_agents().unwrap();
    runtime.reload_agent_tokens().unwrap();
    assert!(runtime
        .preview_agent("codex".into(), true, ConnectOptions::default())
        .is_err());
    assert!(runtime
        .apply_agent(
            "codex".into(),
            true,
            String::new(),
            ConnectOptions::default()
        )
        .is_err());
    assert!(runtime
        .proxy
        .tokens()
        .agent_for("previous-agent-token")
        .is_none());
    assert_eq!(
        runtime.proxy.tokens().agent_for(&local_token),
        Some(LOCAL_TOOLS_AGENT)
    );
    let files = TokenFiles::new(directory.path());
    for agent in Agent::ALL {
        assert!(files.read(agent.id()).unwrap().is_none());
    }

    let mut runtime = test_runtime(&executor, directory.path());
    let runtime = Arc::get_mut(&mut runtime).unwrap();
    let local_token = runtime.credentials.token().unwrap();
    let mut tokens = TokenSet::default();
    tokens.insert("previous-agent-token".into(), "codex".into());
    tokens.insert(local_token.clone(), LOCAL_TOOLS_AGENT.into());
    runtime.proxy.set_tokens(tokens);
    runtime.agent_access_error = Some("bookmark cannot be resolved".into());

    let error = runtime.list_agents().unwrap_err().to_string();
    assert!(error.contains("bookmark cannot be resolved"));
    assert!(error.contains("Re-enable Agent integrations"));
    assert!(runtime
        .proxy
        .tokens()
        .agent_for("previous-agent-token")
        .is_none());
    assert_eq!(
        runtime.proxy.tokens().agent_for(&local_token),
        Some(LOCAL_TOOLS_AGENT)
    );
}

#[test]
fn only_codex_has_a_background_service_to_check_or_stop() {
    use desktop_core::protocol::ErrorCode;
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let others = Agent::ALL
        .into_iter()
        .filter(|agent| *agent != Agent::Codex)
        .map(Agent::id);
    for agent_id in others.chain(["", "unknown"]) {
        let running = executor.block_on(runtime.agent_service_running(agent_id));
        let stopped = executor.block_on(runtime.stop_agent_service(agent_id));
        assert_eq!(running.unwrap_err().code(), ErrorCode::InvalidRequest);
        assert_eq!(stopped.unwrap_err().code(), ErrorCode::InvalidRequest);
    }
}

#[test]
fn missing_usage_records_are_not_found_and_exports_need_absolute_paths() {
    use desktop_core::protocol::{self, Command, ErrorCode};
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    executor.block_on(async {
        for command in [
            Command::GetUsageRecord {
                record_id: "missing".into(),
            },
            Command::GetUsageReceipt {
                record_id: "missing".into(),
            },
        ] {
            let error = crate::dispatch::dispatch(&runtime, command)
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::NotFound);
            assert_eq!(error.message, "Usage record not found");
        }
        for command in [
            Command::GetUsageRecord {
                record_id: "bad\u{7}".into(),
            },
            Command::ExportUsage {
                query: Default::default(),
                path: "usage.csv".into(),
            },
            Command::ExportProfiles {
                path: "profiles.json".into(),
            },
        ] {
            let error = crate::dispatch::dispatch(&runtime, command)
                .await
                .unwrap_err();
            assert_eq!(error, protocol::Error::internal());
        }
        assert!(!directory.path().join("usage.csv").exists());
    });
}

/// Protection of a service on this device does not depend on the network, so
/// an address change leaves it running; any other service reconnects.
#[test]
fn an_address_change_reconnects_only_a_remote_service() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let verified = |remote_url: &str| AppState {
        status: VerificationStatus::Verified,
        session_id: Some("address-session".into()),
        session_active: true,
        config: StartConfig {
            remote_url: remote_url.into(),
        },
        ..Default::default()
    };
    for remote_url in [
        "http://localhost:4190",
        "http://LOCALHOST:4190",
        "http://127.0.0.1:4190",
        "http://[::1]:4190",
    ] {
        runtime.manager.restore_snapshot(verified(remote_url));
        runtime.system_resumed();
        runtime.recover_network().unwrap();
        assert!(!runtime.recovery.needs_check(), "{remote_url}");
        let state = runtime.subscribe().borrow().clone();
        assert_eq!(state.status, VerificationStatus::Verified, "{remote_url}");
        assert!(!state.reconnecting, "{remote_url}");
    }
    runtime
        .manager
        .restore_snapshot(verified("https://rapid.inference.phala.com"));
    runtime.system_resumed();
    assert!(runtime
        .recover_network()
        .unwrap_err()
        .to_string()
        .starts_with("Could not reconnect; retrying automatically: "));
    let state = runtime.subscribe().borrow().clone();
    assert_eq!(state.status, VerificationStatus::Stopped);
    assert!(state.reconnecting && state.session_active);
    assert!(runtime.recovery.pending());
}

#[test]
fn clearing_an_account_key_queues_its_revocation() {
    use desktop_core::contracts::{ProfileAuth, ServiceProvider};
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let profile = |provider, remote_url: &str, auth| settings_config::Profile {
        name: "Test".into(),
        provider,
        remote_url: remote_url.into(),
        auth,
        verified_at: None,
    };
    let account = ProfileAuth::OAuth {
        account_id: "user_test".into(),
        account_name: None,
        images: None,
        scope: None,
        funding: None,
        overflow_to_credits: None,
    };
    runtime
        .update_config(|settings| {
            settings.upsert(
                "account".into(),
                profile(
                    ServiceProvider::Redpill,
                    "https://rapid.api.redpill.ai",
                    account,
                ),
            )?;
            settings.upsert(
                "manual".into(),
                profile(
                    ServiceProvider::Phala,
                    "https://rapid.inference.phala.com",
                    ProfileAuth::ApiKey,
                ),
            )?;
            settings.active_profile = "account".into();
            Ok(())
        })
        .unwrap();
    runtime
        .set_profile_key("account", "account-secret")
        .unwrap();
    runtime.set_profile_key("manual", "manual-secret").unwrap();
    runtime.publish_service_configuration(false).unwrap();

    executor.block_on(runtime.clear_api_key()).unwrap();
    let state = runtime.subscribe().borrow().clone();
    assert!(!state.api_key_saved);
    assert_eq!(
        state
            .profiles
            .iter()
            .map(|profile| (profile.id.as_str(), profile.credential_saved))
            .collect::<Vec<_>>(),
        [("account", false), ("manual", true)]
    );
    assert!(runtime.load_profile_key("account").unwrap().is_none());
    let pending: Vec<_> = runtime
        .local_state
        .read()
        .unwrap()
        .account_cleanup
        .into_values()
        .collect();
    assert_eq!(
        pending,
        [RetiredCredential {
            profile_id: "account".into(),
            action: "revoke".into(),
            provider: ServiceProvider::Redpill,
            key: "account-secret".into(),
            revoke: true,
            extra: Default::default(),
        }]
    );

    // A manually entered key is only removed.
    runtime.activate_profile("manual".into()).unwrap();
    executor.block_on(runtime.clear_api_key()).unwrap();
    assert!(runtime.load_profile_key("manual").unwrap().is_none());
    assert_eq!(runtime.local_state.read().unwrap().account_cleanup.len(), 1);
}

/// A save that fails after the new listener was bound, when the previous
/// listener cannot come back either, answers with both reasons and shows the
/// Local API as unavailable.
#[test]
fn a_failed_rebind_that_cannot_restore_names_both_failures() {
    use desktop_core::protocol::ErrorCode;
    // Binds and rebinds ports; see `finished_local_listener_can_restart_at_the_same_address`.
    if !in_isolated_process("a_failed_rebind_that_cannot_restore_names_both_failures") {
        return;
    }
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    // Saving the new address fails: config.toml does not parse.
    std::fs::write(
        directory.path().join("settings/config.toml"),
        "local-api = [",
    )
    .unwrap();
    let resolved = |port| {
        settings_config::resolve_local_api(ListenConfig {
            port,
            ..Default::default()
        })
        .unwrap()
    };
    let free = || {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    };
    let save_failure = "Fix config.toml before changing settings.";
    executor.block_on(async {
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let current = resolved(held.local_addr().unwrap().port());
        let new = resolved(free());
        let error = runtime
            .rebind_local_api(new.config.clone(), current.clone(), new)
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::OperationFailed);
        let message = error.to_string();
        let (save, restore) = message.split_once("; ").unwrap();
        assert!(save.ends_with(save_failure), "{message}");
        assert!(
            restore.starts_with(&format!(
                "The new Local API settings failed and the previous listener could not be restored: Cannot listen on {}: ",
                current.bind
            )),
            "{message}"
        );
        let state = runtime.subscribe().borrow().clone();
        assert_eq!(state.endpoint_error.as_deref(), Some(restore));
        assert!(state.proxy_url.is_none());
        assert_eq!(state.local_api, current.config);
    });
}

/// A verifier that reports a failure as soon as it starts.
struct UnreachableVerifier;

impl VerifierLauncher for UnreachableVerifier {
    fn spawn(
        &self,
        _: crate::verifier_session::VerifierConfig,
        events: crate::verifier_session::VerifierEventSink,
        _: tokio::sync::mpsc::Sender<ProxyEvent>,
    ) -> Result<Box<dyn crate::verifier_session::VerifierTask>, String> {
        events(crate::verifier_session::VerifierEvent::Fatal {
            error: desktop_core::protocol::Error::new(
                desktop_core::protocol::ErrorCode::ServiceConnectionFailed,
                "Cannot reach tee.invalid.",
            )
            .into(),
            verification: None,
        });
        Ok(Box::new(IdleTask))
    }
}

struct IdleTask;

impl crate::verifier_session::VerifierTask for IdleTask {
    fn stop(&mut self) -> Result<(), String> {
        Ok(())
    }
}

const ANSWERS: u8 = 0;
const UNREACHABLE: u8 = 1;
const HANGS: u8 = 2;

/// A verifier whose service lists one model while it `ANSWERS`.
struct AnsweringVerifier {
    answers: Arc<std::sync::atomic::AtomicU8>,
}

struct AnsweringService {
    answers: Arc<std::sync::atomic::AtomicU8>,
}

/// Fresh attestations asked of a running `AnsweringService`.
static VERIFIED_AGAIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl proxy::VerifiedService for AnsweringService {
    fn verify_again(
        self: Arc<Self>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>> {
        Box::pin(async move {
            VERIFIED_AGAIN.fetch_add(1, Ordering::SeqCst);
            if self.answers.load(Ordering::SeqCst) == ANSWERS {
                Ok(())
            } else {
                Err("the report did not verify".to_string())
            }
        })
    }

    fn call(
        self: Arc<Self>,
        request: axum::http::Request<axum::body::Body>,
        _: Option<proxy::ForwardContext>,
    ) -> proxy::VerifiedResponse {
        use axum::response::IntoResponse;
        Box::pin(async move {
            let answers = self.answers.load(Ordering::SeqCst);
            if answers == HANGS {
                std::future::pending::<()>().await;
            }
            if answers == ANSWERS {
                if request.uri().path() == "/v1/usage" {
                    assert_eq!(
                        request.headers()["authorization"],
                        "Bearer sk-test-key-0123456789"
                    );
                    return axum::Json(serde_json::json!({"unit": "USD", "remaining": 5}))
                        .into_response();
                }
                axum::Json(serde_json::json!({"data": [{"id": "model"}]})).into_response()
            } else {
                let mut refused = axum::http::StatusCode::BAD_GATEWAY.into_response();
                refused
                    .extensions_mut()
                    .insert(proxy::VerifierRefusal::Unreachable);
                refused
            }
        })
    }
}

impl VerifierLauncher for AnsweringVerifier {
    fn spawn(
        &self,
        config: crate::verifier_session::VerifierConfig,
        events: crate::verifier_session::VerifierEventSink,
        _: tokio::sync::mpsc::Sender<ProxyEvent>,
    ) -> Result<Box<dyn crate::verifier_session::VerifierTask>, String> {
        let identity = serde_json::from_value(serde_json::json!({
            "tee_type": "tdx",
            "trust_level": "hardware_verified",
            "keyset_digest": "sha256:keyset",
            "keyset_not_after": 2_000_000_000_u64,
            "tls_spki": null,
            "source_provenance": {},
            "service_capabilities": {"serving": "aggregator", "supported_e2ee_versions": []},
            "verification": {"checks": []},
        }))
        .unwrap();
        let service = Arc::new(AnsweringService {
            answers: self.answers.clone(),
        });
        // The manager accepts events once `spawn` has returned its task.
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            events(crate::verifier_session::VerifierEvent::Ready {
                identity,
                remote_url: config.remote_url,
                service,
            });
        });
        Ok(Box::new(IdleTask))
    }
}

#[test]
fn key_usage_requires_the_protected_gateway_even_when_cached() {
    use desktop_core::contracts::AccountBalanceTarget;

    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let launcher = Arc::new(AnsweringVerifier {
        answers: Arc::new(std::sync::atomic::AtomicU8::new(ANSWERS)),
    });
    let runtime = test_runtime_with(&executor, directory.path(), launcher);
    let input = ConfidentialProfileInput {
        id: "work".into(),
        name: "Work".into(),
        provider: ServiceProvider::Custom,
        remote_url: "https://tee.invalid".into(),
    };
    let balance = || {
        executor
            .block_on(runtime.account_balance(AccountBalanceTarget::Profile {
                profile_id: "work".into(),
            }))
            .unwrap()
    };
    executor
        .block_on(runtime.save_configuration(input, Some("sk-test-key-0123456789".into())))
        .unwrap();
    assert!(balance().is_none());

    let started = runtime.start(runtime.state().config).unwrap();
    executor
        .block_on(runtime.manager.wait_for_verification(
            started.session_id.as_deref().unwrap(),
            std::time::Duration::from_secs(5),
        ))
        .unwrap();
    assert_eq!(balance().unwrap().balance_usd.as_deref(), Some("5"));

    // Simulate a settings change before the new gateway reaches the verifier.
    for url in ["https://other.invalid", "https://tee.invalid"] {
        runtime
            .update_config(|config| {
                config.profiles.get_mut("work").unwrap().remote_url = url.into();
                Ok(())
            })
            .unwrap();
        assert_eq!(balance().is_some(), url == "https://tee.invalid");
    }
    runtime.stop().unwrap();
    assert!(balance().is_none());
}

/// After an update the new backend resumes protection while the updater also
/// asks it to start. The refused start unloaded the key of the running session,
/// so every Local API request failed until protection was restarted.
#[test]
fn a_start_while_protection_runs_leaves_the_session_and_its_key() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let launcher = Arc::new(AnsweringVerifier {
        answers: Arc::new(std::sync::atomic::AtomicU8::new(ANSWERS)),
    });
    let runtime = test_runtime_with(&executor, directory.path(), launcher);
    executor
        .block_on(runtime.save_configuration(
            work_profile("https://tee.invalid"),
            Some("sk-test-key-0123456789".into()),
        ))
        .unwrap();
    let token = runtime.client_key().unwrap();
    let mut tokens = TokenSet::default();
    tokens.insert(token.clone(), LOCAL_TOOLS_AGENT.to_string());
    runtime.proxy.set_tokens(tokens);
    let listener = proxy::bind_std("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = listener.local_addr().unwrap();
    runtime
        .endpoint
        .start(
            runtime.manager.clone(),
            runtime.proxy.clone(),
            listener,
            ListenConfig::default(),
        )
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    // The service itself asserts that the request carries the saved key.
    let usage_status = || {
        executor.block_on(async {
            client
                .get(format!("http://{address}/v1/usage"))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap()
                .status()
        })
    };

    runtime.start_on_launch().unwrap();
    let session_id = runtime.state().session_id.unwrap();
    executor
        .block_on(
            runtime
                .manager
                .wait_for_verification(&session_id, std::time::Duration::from_secs(5)),
        )
        .unwrap();
    assert_eq!(usage_status(), reqwest::StatusCode::OK);
    let generation = runtime.proxy.session().generation;
    runtime.recovery.request();

    let error = runtime.start(runtime.state().config).unwrap_err();
    assert_eq!(
        error.to_string(),
        crate::error::Error::already_running(&runtime.state()).to_string()
    );
    assert_eq!(usage_status(), reqwest::StatusCode::OK);
    assert!(runtime.state().is_protected());
    assert_eq!(runtime.proxy.session().generation, generation);
    // A network change still waiting to be checked is not forgotten either.
    assert!(runtime.recovery.needs_check());
    runtime.stop().unwrap();
}

/// Containers, VPNs and temporary addresses change the address list all the
/// time. A verified session whose service still answers is left alone: a
/// restart would end every request in flight.
#[test]
fn an_address_change_restarts_only_a_session_whose_service_stopped_answering() {
    // A connection the change left dead gives no answer at all.
    for gone in [UNREACHABLE, HANGS] {
        let executor = tokio::runtime::Runtime::new().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let answers = Arc::new(std::sync::atomic::AtomicU8::new(ANSWERS));
        let launcher = Arc::new(AnsweringVerifier {
            answers: answers.clone(),
        });
        let runtime = test_runtime_with(&executor, directory.path(), launcher);
        let started = runtime
            .manager
            .start(StartConfig {
                remote_url: "https://rapid.inference.phala.com".into(),
            })
            .unwrap();
        executor
            .block_on(runtime.manager.wait_for_verification(
                started.session_id.as_deref().unwrap(),
                std::time::Duration::from_secs(5),
            ))
            .unwrap();
        let generation = runtime.proxy.session().generation;

        runtime.recovery.request();
        runtime.recover_network().unwrap();
        assert!(!runtime.recovery.needs_check());
        assert_eq!(runtime.proxy.session().generation, generation);
        assert!(runtime.proxy.session().verified);

        answers.store(gone, Ordering::SeqCst);
        runtime.recovery.request();
        // The restart itself fails here: this runtime has no profile to start.
        let _ = runtime.recover_network();
        assert_ne!(runtime.proxy.session().generation, generation, "{gone}");
        assert!(!runtime.proxy.session().verified);
    }
}

/// Verifying the profile that is protecting attests its service where it
/// runs. Stopping the session to verify it cut every request in flight.
#[test]
fn verifying_the_protecting_profile_does_not_interrupt_it() {
    use desktop_core::contracts::ServiceProvider;
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let answers = Arc::new(std::sync::atomic::AtomicU8::new(ANSWERS));
    let launcher = Arc::new(AnsweringVerifier {
        answers: answers.clone(),
    });
    let runtime = test_runtime_with(&executor, directory.path(), launcher);
    let input = || ConfidentialProfileInput {
        id: "work".into(),
        name: "Work".into(),
        provider: ServiceProvider::Custom,
        remote_url: "https://rapid.inference.phala.com".into(),
    };
    executor
        .block_on(runtime.save_configuration(input(), Some("sk-test-key-0123456789".into())))
        .unwrap();
    let started = runtime.start(runtime.state().config).unwrap();
    executor
        .block_on(runtime.manager.wait_for_verification(
            started.session_id.as_deref().unwrap(),
            std::time::Duration::from_secs(5),
        ))
        .unwrap();
    let session = runtime.proxy.session();
    let asked = VERIFIED_AGAIN.load(Ordering::SeqCst);

    let state = executor
        .block_on(runtime.verify_configuration(input(), None))
        .unwrap();
    assert!(state.is_protected());
    // The session's evidence is the verifier's; saving the profile leaves it.
    assert!(state.identity.is_some() && state.catalog.is_some());
    assert!(state.profiles[0].verified_at.is_some());
    assert_eq!(VERIFIED_AGAIN.load(Ordering::SeqCst), asked + 1);
    let after = runtime.proxy.session();
    assert_eq!(
        (after.generation, after.epoch, after.verified),
        (session.generation, session.epoch, true)
    );

    // A service that does not verify again is reported, not verified a
    // second time behind a stopped session, and its time is not recorded.
    let verified_at = state.profiles[0].verified_at;
    answers.store(UNREACHABLE, Ordering::SeqCst);
    let error = executor
        .block_on(runtime.verify_configuration(input(), None))
        .unwrap_err();
    assert!(error.to_string().contains("did not verify again"));
    assert_eq!(runtime.state().profiles[0].verified_at, verified_at);
    assert_eq!(runtime.proxy.session().generation, session.generation);
    runtime.stop().unwrap();
}

#[test]
fn web_settings_apply_even_if_rebinding_or_restarting_protection_fails() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let settings = directory.path().join("settings");
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port();
    let web_port = available_port();
    let config =
        format!("[local-api]\nport = {port}\n[web-ui]\nport = {web_port}\nenabled = true\n");
    std::fs::write(settings.join("config.toml"), &config).unwrap();
    std::fs::write(
        settings.join("credentials.toml"),
        "[web-ui]\npassword = \"new browser password\"\n",
    )
    .unwrap();
    executor.block_on(runtime.apply_settings_files());
    assert!(runtime.state().error.is_some());
    assert!(runtime.web_ui.has_password());
    assert_eq!(
        runtime.web_ui_password().unwrap().as_deref(),
        Some("new browser password")
    );
    assert!(runtime.state().web_ui.enabled);

    // A missing profile key prevents a restart, but disabling the browser
    // listener must still take effect in this reload.
    runtime.manager.restore_snapshot(AppState {
        session_active: true,
        ..runtime.state()
    });
    let disabled = config.replace("true", "false");
    std::fs::write(
        settings.join("config.toml"),
        format!("{disabled}{WORK_PROFILE}"),
    )
    .unwrap();
    executor.block_on(runtime.apply_settings_files());
    let state = runtime.state();
    assert!(state.error.unwrap().contains("Add a credential"));
    assert!(!state.web_ui.enabled && state.web_ui.url.is_none());
}

#[test]
fn web_sessions_outlast_a_shutdown_but_not_a_moved_or_closed_listener() {
    use crate::web_ui::password::Secret;
    const PASSWORD: &str = "correct horse battery";
    let executor = tokio::runtime::Runtime::new().unwrap();
    let port = available_port();
    let config = format!("[web-ui]\nenabled = true\nport = {port}\n");
    for change in [
        config.replace("true", "false"),
        config.replace(&port.to_string(), &available_port().to_string()),
        format!("{config}client-host = \"studio.lan\"\n"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("settings");
        let runtime = test_runtime(&executor, directory.path());
        std::fs::write(settings.join("config.toml"), &config).unwrap();
        std::fs::write(
            settings.join("credentials.toml"),
            format!("[web-ui]\npassword = \"{PASSWORD}\"\n"),
        )
        .unwrap();
        executor.block_on(runtime.apply_settings_files());
        let token = runtime.web_ui.auth().sign_in_now(PASSWORD).unwrap();
        executor
            .block_on(runtime.shutdown(
                desktop_core::protocol::ShutdownMode::UpdateRestart,
                true,
                Instant::now() + crate::server::LOCAL_API_DRAIN_BUDGET,
            ))
            .unwrap();

        let runtime = test_runtime(&executor, directory.path());
        runtime
            .web_ui
            .restore(Some(Secret::Password(PASSWORD.into())));
        assert!(runtime.web_ui.auth().authorize(&token));
        std::fs::write(settings.join("config.toml"), &change).unwrap();
        executor.block_on(runtime.apply_settings_files());
        assert!(!runtime.web_ui.auth().authorize(&token), "{change}");
        let saved = LocalState::open(directory.path()).read().unwrap();
        assert!(saved.web_ui_sessions.is_empty(), "{change}");
    }
}

#[test]
fn combined_reload_restarts_once_on_the_new_profile_in_the_same_session() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let launcher = Arc::new(AnsweringVerifier {
        answers: Arc::new(std::sync::atomic::AtomicU8::new(ANSWERS)),
    });
    let runtime = test_runtime_with(&executor, directory.path(), launcher);
    for id in ["new", "old"] {
        let mut profile = work_profile(&format!("https://{id}.invalid"));
        profile.id = id.into();
        executor
            .block_on(runtime.save_configuration(profile, Some(format!("key-{id}"))))
            .unwrap();
    }
    let started = runtime.start(runtime.state().config).unwrap();
    let wait = || {
        executor
            .block_on(runtime.manager.wait_for_verification(
                started.session_id.as_deref().unwrap(),
                std::time::Duration::from_secs(5),
            ))
            .unwrap()
    };
    wait();
    let generation = runtime.proxy.session().generation;
    let port = available_port();
    let path = directory.path().join("settings/config.toml");
    let config = std::fs::read_to_string(&path)
        .unwrap()
        .replace("active-profile = \"old\"", "active-profile = \"new\"");
    std::fs::write(path, format!("{config}\n[local-api]\nport = {port}\n")).unwrap();
    executor.block_on(runtime.apply_settings_files());
    wait();
    let state = runtime.state();
    assert_eq!(state.local_api.port, port);
    assert_eq!(state.config.remote_url, "https://new.invalid");
    assert_eq!(state.session_id, started.session_id);
    assert!(state.is_protected() && state.error.is_none());
    // One stop and one start each advance the verifier generation once.
    assert_eq!(runtime.proxy.session().generation, generation + 2);
    runtime.stop().unwrap();
    executor.block_on(runtime.endpoint.stop()).unwrap();
}

#[test]
fn interrupted_profile_switch_withholds_the_new_key_on_restart_and_reload() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let config = directory.path().join("settings/config.toml");
    let credentials = directory.path().join("settings/credentials.toml");
    let legacy = "[profiles.work]\napi-key = \"legacy-key\" # keep me\n";
    std::fs::write(&credentials, legacy).unwrap();
    executor.block_on(runtime.apply_settings_files());
    executor
        .block_on(
            runtime.save_configuration(work_profile("https://old.invalid"), Some("old-key".into())),
        )
        .unwrap();
    let original = std::fs::read_to_string(&config).unwrap();
    let state = executor
        .block_on(runtime.save_configuration(
            work_profile("https://NEW.invalid/v1/"),
            Some("new-key".into()),
        ))
        .unwrap();
    assert!(state.api_key_saved);
    assert_eq!(state.config.remote_url, "https://new.invalid/v1");
    assert!(std::fs::read_to_string(&credentials)
        .unwrap()
        .contains("# keep me"));
    let complete = std::fs::read_to_string(&config).unwrap();

    // Reproduce the exact file pair after only credentials.toml was replaced.
    std::fs::write(&config, original).unwrap();
    executor.block_on(runtime.apply_settings_files());
    let restarted = test_runtime(&executor, directory.path());
    restarted.publish_service_configuration(false).unwrap();
    for service in [&runtime, &restarted] {
        let state = service.state();
        assert!(!state.api_key_saved);
        assert!(!state.profiles[0].credential_saved);
        assert!(state.profiles[0].credential_ref.is_none());
        assert!(service.load_profile_key("work").unwrap().is_none());
        assert!(service
            .start(state.config)
            .unwrap_err()
            .to_string()
            .contains("Add a credential"));
        let error = service.settings.files().error.unwrap();
        assert!(error.contains("work") && error.contains("re-enter"));
        assert!(!error.contains("new-key"));
    }
    assert!(runtime.state().config_files.error.is_some());
    assert!(executor
        .block_on(runtime.save_configuration(work_profile("https://old.invalid"), None))
        .is_err());
    std::fs::write(config, complete).unwrap();
    executor.block_on(runtime.apply_settings_files());
    assert_eq!(
        runtime.load_profile_key("work").unwrap().as_deref(),
        Some("new-key")
    );
    assert!(runtime.state().config_files.error.is_none());
}

#[test]
fn rotating_a_key_refuses_to_patch_an_externally_removed_target() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let input = || work_profile("https://old.invalid");
    executor
        .block_on(runtime.save_configuration(input(), Some("first-key".into())))
        .unwrap();
    let path = directory.path().join("settings/credentials.toml");
    let legacy = "[profiles.work]\napi-key = \"legacy-key\" # keep me\n";
    std::fs::write(&path, legacy).unwrap();
    let error = executor
        .block_on(runtime.save_configuration(input(), Some("second-key".into())))
        .unwrap_err();
    assert!(error.to_string().contains("changed on disk"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), legacy);
    executor.block_on(runtime.apply_settings_files());
    assert_eq!(
        runtime.load_profile_key("work").unwrap().as_deref(),
        Some("legacy-key")
    );

    // A failed upgrade must restore the original unbound entry.
    std::fs::write(
        directory.path().join("settings/config.toml"),
        "active-profile = [",
    )
    .unwrap();
    let mut edited = input();
    edited.remote_url = "https://new.invalid".into();
    assert!(executor
        .block_on(runtime.save_configuration(edited, Some("second-key".into())))
        .is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap(), legacy);
}

#[test]
fn interrupted_switch_defers_only_affected_cleanup_before_the_batch_limit() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let path = directory.path().join("settings/config.toml");
    let profiles = r#"[profiles.a]
name = "A"
provider = "custom"
remote-url = "https://new.invalid"
[profiles.b]
name = "B"
provider = "redpill"
remote-url = "https://rapid.api.redpill.ai"
"#;
    std::fs::write(&path, profiles).unwrap();
    executor.block_on(runtime.apply_settings_files());
    runtime.set_profile_key("a", "new-a").unwrap();
    runtime.set_profile_key("b", "current-b").unwrap();
    for key in ["new-a", "pending-1", "pending-2", "pending-3"] {
        runtime.queue_cleanup("a", "activate", key);
    }
    runtime.queue_cleanup("a", "revoke", "old-a");
    runtime.queue_cleanup("b", "revoke", "new-a");
    runtime.queue_cleanup("b", "activate", "current-b");
    runtime.queue_cleanup("b", "revoke", "old-b");
    let cleanup = || {
        executor.block_on(runtime.cleanup_retired()).unwrap();
        runtime.local_state.read().unwrap().account_cleanup
    };

    // Pending disk edits and unreadable settings still defer the entire queue.
    std::fs::write(&path, "active-profile = [").unwrap();
    assert_eq!(cleanup().len(), 8);
    executor.block_on(runtime.apply_settings_files());
    assert_eq!(cleanup().len(), 8);

    std::fs::write(&path, profiles.replace("new.invalid", "old.invalid")).unwrap();
    executor.block_on(runtime.apply_settings_files());
    assert!(runtime.settings.files().error.is_some());
    let remaining = cleanup();
    assert_eq!(remaining.len(), 6);
    assert!(remaining
        .values()
        .all(|record| record.profile_id == "a" || record.key == "new-a"));
}

#[test]
fn crash_before_first_profile_write_leaves_a_silent_unusable_orphan() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime(&executor, directory.path());
    let profile = settings_config::Profile {
        name: "Work".into(),
        provider: ServiceProvider::Custom,
        remote_url: "https://new.invalid".into(),
        auth: ProfileAuth::ApiKey,
        verified_at: None,
    };
    runtime
        .set_profile_credential(
            "work",
            Some(crate::settings::ProfileCredential::bound(
                "orphan-key".into(),
                &profile,
            )),
        )
        .unwrap();
    drop(runtime);

    let restarted = test_runtime(&executor, directory.path());
    assert!(restarted.settings.files().error.is_none());
    assert!(restarted.load_profile_key("work").unwrap().is_none());
    restarted.queue_cleanup("other", "revoke", "retired-key");
    executor.block_on(restarted.cleanup_retired()).unwrap();
    assert!(restarted
        .local_state
        .read()
        .unwrap()
        .account_cleanup
        .is_empty());
}

#[test]
fn account_change_at_the_same_url_stops_protection_and_defers_cleanup() {
    use desktop_core::contracts::AccountBalanceTarget;
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let launcher = Arc::new(AnsweringVerifier {
        answers: Arc::new(std::sync::atomic::AtomicU8::new(ANSWERS)),
    });
    let runtime = test_runtime_with(&executor, directory.path(), launcher);
    let path = directory.path().join("settings/config.toml");
    let profile = r#"[profiles.work]
name = "Work"
provider = "redpill"
remote-url = "https://rapid.api.redpill.ai"
auth = { kind = "oauth", account-id = "first", scope = { organization-id = "org", workspace-id = 7 } }
"#;
    std::fs::write(&path, profile).unwrap();
    executor.block_on(runtime.apply_settings_files());
    runtime.set_profile_key("work", "account-key").unwrap();
    runtime.publish_profiles().unwrap();
    let started = runtime.start(runtime.state().config).unwrap();
    executor
        .block_on(runtime.manager.wait_for_verification(
            started.session_id.as_deref().unwrap(),
            std::time::Duration::from_secs(5),
        ))
        .unwrap();
    runtime.queue_cleanup("work", "revoke", "account-key");
    for changed in [
        profile.replace("first", "second"),
        profile.replace("7", "8"),
    ] {
        std::fs::write(&path, changed).unwrap();
        executor.block_on(runtime.apply_settings_files());
        assert!(!runtime.proxy.session().verified);
        assert!(!runtime.state().api_key_saved);
        assert!(executor
            .block_on(runtime.account_details("work".into()))
            .unwrap_err()
            .to_string()
            .contains("no saved credential"));
        assert!(executor
            .block_on(runtime.account_balance(AccountBalanceTarget::Profile {
                profile_id: "work".into()
            }))
            .unwrap_err()
            .to_string()
            .contains("Connect the account"));
        executor.block_on(runtime.cleanup_retired()).unwrap();
        assert_eq!(runtime.local_state.read().unwrap().account_cleanup.len(), 1);
    }
    runtime.stop().unwrap();
    std::fs::write(path, profile).unwrap();
    executor.block_on(runtime.apply_settings_files());
    executor.block_on(runtime.cleanup_retired()).unwrap();
    assert!(runtime.state().api_key_saved);
    assert!(runtime
        .local_state
        .read()
        .unwrap()
        .account_cleanup
        .is_empty());
}

/// A profile save that fails leaves the state, the settings and the saved
/// key as they were, whether verification or saving the file failed.
#[test]
fn a_failed_profile_save_changes_nothing() {
    use desktop_core::contracts::ServiceProvider;
    use desktop_core::protocol::ErrorCode;
    let executor = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let runtime = test_runtime_with(&executor, directory.path(), Arc::new(UnreachableVerifier));
    let input = |id: &str| ConfidentialProfileInput {
        id: id.into(),
        name: "Service".into(),
        provider: ServiceProvider::Custom,
        remote_url: "https://tee.invalid".into(),
    };
    // The state as published, but for its sequence.
    let state = || {
        let mut state = runtime.subscribe().borrow().clone();
        state.sequence = 0;
        serde_json::to_value(state).unwrap()
    };

    // Verification fails: its own error answers, and nothing is saved.
    let before = state();
    let error = executor
        .block_on(runtime.verify_configuration(input("new"), Some("new-key".into())))
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ServiceConnectionFailed);
    assert_eq!(error.to_string(), "Cannot reach tee.invalid.");
    assert_eq!(state(), before);
    assert!(runtime.settings.config().unwrap().profiles.is_empty());
    assert!(runtime.load_profile_key("new").unwrap().is_none());

    // A saved profile whose key is replaced.
    executor
        .block_on(runtime.save_configuration(input("saved"), Some("old-key".into())))
        .unwrap();
    let before = state();

    let credentials_path = directory.path().join("settings/credentials.toml");
    let original = std::fs::read_to_string(&credentials_path).unwrap();
    assert!(original.contains("[profiles.saved.target]"));
    // config.toml cannot be saved: the previous key and target are put back.
    std::fs::write(
        directory.path().join("settings/config.toml"),
        "active-profile = [",
    )
    .unwrap();
    let mut edited = input("saved");
    edited.remote_url = "https://replacement.invalid".into();
    let error = executor
        .block_on(runtime.save_configuration(edited, Some("new-key".into())))
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidState);
    assert!(error
        .to_string()
        .ends_with("Fix config.toml before changing settings."));
    assert_eq!(state(), before);
    assert_eq!(
        runtime.load_profile_key("saved").unwrap().as_deref(),
        Some("old-key")
    );
    let credentials =
        std::fs::read_to_string(directory.path().join("settings/credentials.toml")).unwrap();
    assert_eq!(credentials, original);
    // The replaced key stays queued; cleanup drops it while it is in use.
    let queued: Vec<_> = runtime
        .local_state
        .read()
        .unwrap()
        .account_cleanup
        .into_values()
        .map(|record| (record.action, record.key, record.revoke))
        .collect();
    assert_eq!(
        queued,
        [("revoke".to_string(), "old-key".to_string(), false)]
    );
}
