use super::*;
use std::sync::Arc;

use axum::{
    http::HeaderMap,
    routing::{get, post},
    Json, Router,
};
use tokio::net::TcpListener;
use tokio_util::task::AbortOnDropHandle;

#[test]
fn account_presentation_uses_clerk_identity_and_restricts_avatar_sources() {
    let data = json!({
        "user_id": "user_alice", "user_name": "Alice Example",
        "user_image_url": "https://img.clerk.com/alice",
        "organization_id": "org_test", "organization_slug": "research-team", "organization_name": "Research", "organization_image_url": "https://images.clerk.dev/research",
        "workspaces": [{"id": 1, "name": "Default", "is_default": true}]
    });
    let details = redpill_details(&data).unwrap();
    let ProfileAuth::OAuth {
        account_id,
        account_name,
        images,
        scope,
        ..
    } = details.auth
    else {
        panic!("Expected OAuth identity")
    };
    assert_eq!(account_id, "user_alice");
    assert_eq!(account_name.as_deref(), Some("Alice Example"));
    assert_eq!(
        images.unwrap().organization.as_deref(),
        Some("https://images.clerk.dev/research")
    );
    assert_eq!(scope.unwrap().organization.as_deref(), Some("Research"));
    for url in [
        "http://img.clerk.com/a",
        "https://example.com/a",
        "https://img.clerk.com.evil.test/a",
        "https://user:secret@img.clerk.com/a",
    ] {
        assert!(avatar_url(&json!({"image":url}), "image").is_none());
    }
}

#[test]
fn billing_permissions_hide_denied_balances_and_bind_links_to_the_organization() {
    let denied = json!({"detail":{"error":"billing_permission_required"}});
    assert!(parse_account_balance(
        &ServiceProvider::Redpill,
        StatusCode::UNAUTHORIZED,
        &json!({})
    )
    .unwrap()
    .is_none());
    assert!(
        parse_account_balance(&ServiceProvider::Redpill, StatusCode::FORBIDDEN, &denied)
            .unwrap()
            .is_none()
    );
    assert!(parse_account_balance(
        &ServiceProvider::Redpill,
        StatusCode::SERVICE_UNAVAILABLE,
        &json!({})
    )
    .is_err());
    let data = json!({"balance_usd":"0", "organization_id":"org_test", "organization_slug":"research-team", "organization_name":"Research", "can_top_up":false});
    let balance = parse_account_balance(&ServiceProvider::Redpill, StatusCode::OK, &data)
        .unwrap()
        .unwrap();
    assert_eq!(balance.balance_usd.as_deref(), Some("0"));
    assert_eq!(balance.used_percent, None);
    assert_eq!(balance.resets_at, None);
    let phala = parse_account_balance(&ServiceProvider::Phala, StatusCode::OK,
        &json!({"workspace":{"name":"Research","slug":"phala-research"},"credits":{"balance":"2","granted_balance":"0"}})
    ).unwrap().unwrap();
    assert_eq!(
        top_up_url(
            &ServiceProvider::Phala,
            phala.scope.workspace_slug.as_deref()
        )
        .unwrap(),
        "https://cloud.phala.com/phala-research/billing"
    );
    assert!(!balance.can_top_up);
    assert_eq!(
        organization_url(Some("research-team")).unwrap(),
        "https://redpill.ai/orgs/research-team"
    );
    for field in ["organization_id", "organization_slug", "can_top_up"] {
        let mut incomplete = data.clone();
        incomplete.as_object_mut().unwrap().remove(field);
        assert!(
            parse_account_balance(&ServiceProvider::Redpill, StatusCode::OK, &incomplete).is_err()
        );
    }
    assert_eq!(
        top_up_url(
            &ServiceProvider::Redpill,
            balance.scope.organization_slug.as_deref()
        )
        .unwrap(),
        "https://redpill.ai/orgs/research-team/credits"
    );
    for id in [
        None,
        Some(""),
        Some("org_"),
        Some("org_../other"),
        Some("org_test?other"),
    ] {
        assert!(top_up_url(&ServiceProvider::Redpill, id).is_err());
        assert!(top_up_url(&ServiceProvider::Phala, id).is_err());
        assert!(organization_url(id).is_err());
    }
}

#[test]
fn redpill_balance_keeps_credit_balance_and_only_accepts_valid_subscription_usage() {
    let mut data = json!({
        "balance_usd": "12.50", "can_top_up": true, "organization_id": "org_test",
        "organization_slug": "research-team", "organization_name": "Research",
        "used_percent": 0, "resets_at": "2026-11-27T09:00:00Z"
    });
    let parse = |data: &Value| {
        parse_account_balance(&ServiceProvider::Redpill, StatusCode::OK, data)
            .unwrap()
            .unwrap()
    };
    let active = parse(&data);
    assert_eq!(active.balance_usd.as_deref(), Some("12.50"));
    assert_eq!(active.used_percent, Some(0));
    assert_eq!(active.resets_at.as_deref(), Some("2026-11-27T09:00:00Z"));
    assert_eq!(active.plan_name, None);
    data["plan_name"] = json!("Pro");
    assert_eq!(parse(&data).plan_name.as_deref(), Some("Pro"));
    data["used_percent"] = Value::Null;
    data["resets_at"] = Value::Null;
    let inactive = parse(&data);
    assert_eq!(inactive.used_percent, None);
    assert_eq!(inactive.resets_at, None);
    data["used_percent"] = json!(101);
    data["resets_at"] = json!("tomorrow");
    let malformed = parse(&data);
    assert_eq!(malformed.used_percent, None);
    assert_eq!(malformed.resets_at, None);
    assert_eq!(malformed.balance_usd.as_deref(), Some("12.50"));
}

#[test]
fn key_subscription_usage_reads_plan_percent_and_weekly_reset() {
    let reset = "2026-12-07T08:00:00.000Z";
    let balance = parse_key_usage(&json!({
        "mode": "quota_limited", "isValid": true, "status": "active", "planName": "Pro",
        "quota": {"limit": 100, "used": 20, "remaining": 80, "unit": "%"},
        "rate_limits": [{"window": "7d", "limit": 100, "used": 20, "remaining": 80, "reset_at": reset}]
    }))
    .unwrap();
    assert_eq!(balance.used_percent, Some(20));
    assert_eq!(balance.resets_at.as_deref(), Some(reset));
    assert_eq!(balance.plan_name.as_deref(), Some("Pro"));
    assert_eq!(balance.balance_usd, None);
    assert_eq!(balance.scope, AccountScope::default());
    assert_eq!(balance.subscription_inactive, Some(false));
}

#[test]
fn key_balance_uses_top_level_usd_and_never_allows_top_up() {
    let balance = parse_key_usage(&json!({
        "mode": "quota_limited", "isValid": true, "status": "active", "planName": "Balance",
        "unit": "USD", "remaining": 12.25,
        "quota": {"limit": 30, "used": 4.1, "remaining": 25.9, "unit": "USD"}
    }))
    .unwrap();
    assert_eq!(balance.balance_usd.as_deref(), Some("12.25"));
    assert_eq!(balance.plan_name, None);
    assert_eq!(balance.used_percent, None);
    assert_eq!(balance.scope, AccountScope::default());
    assert!(!balance.can_top_up);

    assert!(parse_key_usage(&json!({
        "mode": "unrestricted", "isValid": true, "status": "active", "planName": "Balance",
        "unit": "USD"
    }))
    .is_none());
}

#[test]
fn lapsed_key_subscription_has_no_usage_or_balance() {
    let balance = parse_key_usage(&json!({
        "isValid": false, "status": "subscription_inactive",
        "expires_at": "2026-11-30T08:00:00.000Z"
    }))
    .unwrap();
    assert_eq!(balance.subscription_inactive, Some(true));
    assert_eq!(balance.used_percent, None);
    assert_eq!(balance.balance_usd, None);
}

#[tokio::test(start_paused = true)]
async fn key_usage_distinguishes_absent_usage_from_failed_refreshes() {
    use agent_bridge::proxy::{ForwardContext, VerifiedResponse, VerifiedService, VerifierRefusal};
    use axum::{body::Body, http::Request, response::IntoResponse, Extension};

    enum UsageBody {
        Text(&'static str),
        VerifierUnavailable,
        Oversized,
        Interrupted,
        Pending,
    }

    struct UsageService(StatusCode, UsageBody);
    impl VerifiedService for UsageService {
        fn call(
            self: Arc<Self>,
            request: Request<Body>,
            context: Option<ForwardContext>,
        ) -> VerifiedResponse {
            assert!(context.is_none());
            assert_eq!(request.method(), "GET");
            assert_eq!(request.uri(), "/v1/usage");
            assert_eq!(request.headers()["authorization"], "Bearer test-key");
            assert!(request.headers()["authorization"].is_sensitive());
            Box::pin(async move {
                let body = match self.1 {
                    UsageBody::Text(text) => Body::from(text),
                    UsageBody::VerifierUnavailable => {
                        return (
                            self.0,
                            Extension(VerifierRefusal::NotSent),
                            "Verification changed before the request was sent",
                        )
                            .into_response();
                    }
                    UsageBody::Oversized => Body::from(format!(
                        r#"{{"unit":"USD","remaining":5,"padding":"{}"}}"#,
                        "x".repeat(65_536)
                    )),
                    UsageBody::Interrupted => Body::from_stream(futures_util::stream::iter([
                        Ok(r#"{"unit":"USD","remaining":5}"#),
                        Err(std::io::Error::other("interrupted")),
                    ])),
                    UsageBody::Pending => Body::from_stream(futures_util::stream::pending::<
                        Result<&'static str, std::io::Error>,
                    >()),
                };
                (self.0, body).into_response()
            })
        }
    }

    use UsageBody::*;
    for (case, status, body) in [
        ("denied key", StatusCode::UNAUTHORIZED, Text("Unavailable")),
        ("forbidden key", StatusCode::FORBIDDEN, Text("Unavailable")),
        ("missing route", StatusCode::NOT_FOUND, Text("Unavailable")),
        ("non-JSON body", StatusCode::OK, Text("Unavailable")),
        ("unknown shape", StatusCode::OK, Text(r#"{"usage":[]}"#)),
        (
            "missing percent used",
            StatusCode::OK,
            Text(r#"{"quota":{"unit":"%"}}"#),
        ),
        (
            "percent used above 100",
            StatusCode::OK,
            Text(r#"{"quota":{"unit":"%","used":101}}"#),
        ),
        (
            "non-numeric USD remaining",
            StatusCode::OK,
            Text(r#"{"unit":"USD","remaining":"5"}"#),
        ),
    ] {
        let result = key_usage(Arc::new(UsageService(status, body)), "test-key").await;
        assert!(matches!(result, Ok(None)), "{case}: {result:?}");
    }

    for (case, status, body) in [
        (
            "redirect",
            StatusCode::FOUND,
            Text(r#"{"unit":"USD","remaining":5}"#),
        ),
        (
            "control plane unavailable",
            StatusCode::SERVICE_UNAVAILABLE,
            Text("Unavailable"),
        ),
        ("bad gateway", StatusCode::BAD_GATEWAY, Text("Unavailable")),
        (
            "verifier unavailable",
            StatusCode::SERVICE_UNAVAILABLE,
            VerifierUnavailable,
        ),
        ("timeout", StatusCode::OK, Pending),
        ("oversized body", StatusCode::OK, Oversized),
        ("interrupted body", StatusCode::OK, Interrupted),
    ] {
        let result = key_usage(Arc::new(UsageService(status, body)), "test-key").await;
        assert!(result.is_err(), "{case}: {result:?}");
    }
}

async fn serve_test_app(app: Router) -> (String, AbortOnDropHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = AbortOnDropHandle::new(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    }));
    (base, server)
}

fn key_request(installation_id: &str, funding: Option<AccountFunding>) -> KeyRequest<'static> {
    KeyRequest {
        installation_id: installation_id.into(),
        name: "Test",
        workspace_id: 1,
        funding,
        overflow_to_credits: None,
    }
}

#[tokio::test]
async fn redpill_funding_uses_the_same_installation_and_retries_balance_for_legacy_servers() {
    let legacy = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let app = Router::new().route(
        "/key",
        post({
            let legacy = legacy.clone();
            let requests = requests.clone();
            move |Json(request): Json<Value>| async move {
                let funding = request.get("funding").cloned();
                requests.lock().unwrap().push(request);
                let response = if legacy.load(std::sync::atomic::Ordering::Relaxed) {
                    if funding.is_some() {
                        return (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({"detail": [{"type": "extra_forbidden", "loc": ["body", "funding"]}]})),
                        );
                    }
                    json!({})
                } else {
                    json!({"funding": funding.unwrap_or(json!("subscription"))})
                };
                (StatusCode::OK, Json(response))
            }
        }),
    );
    let (base, _server) = serve_test_app(app).await;
    let client = client().unwrap();
    let key_url = format!("{base}/key");
    let installation_id = Uuid::new_v4().to_string();
    let issue = |funding| {
        issue_redpill_key(
            &client,
            &key_url,
            "test-token",
            key_request(&installation_id, funding),
        )
    };
    use AccountFunding::{Credits, Subscription};
    for (requested, expected) in [
        (None, Subscription),
        (Some(Credits), Credits),
        (Some(Subscription), Subscription),
    ] {
        let result = issue(requested).await.unwrap();
        assert_eq!(issued_funding(&result, requested).unwrap(), Some(expected));
        if requested == Some(Subscription) {
            assert!(issued_funding(&result, Some(Credits)).is_err());
        }
    }

    legacy.store(true, std::sync::atomic::Ordering::Relaxed);
    let legacy_default = issue(None).await.unwrap();
    assert_eq!(issued_funding(&legacy_default, None).unwrap(), None);
    let legacy_credits = issue(Some(AccountFunding::Credits)).await.unwrap();
    assert_eq!(
        issued_funding(&legacy_credits, Some(AccountFunding::Credits)).unwrap(),
        None
    );
    let error = issue(Some(AccountFunding::Subscription)).await.unwrap_err();
    assert!(error
        .to_string()
        .contains("does not support subscription keys"));
    assert!(issued_funding(&legacy_default, Some(AccountFunding::Subscription)).is_err());

    let requests = requests.lock().unwrap();
    assert!(requests
        .iter()
        .all(|request| request["installation_id"] == installation_id));
    assert_eq!(
        requests
            .iter()
            .map(|request| request["funding"].as_str())
            .collect::<Vec<_>>(),
        [
            None,
            Some("credits"),
            Some("subscription"),
            None,
            Some("credits"),
            None,
            Some("subscription")
        ]
    );
}

#[tokio::test]
async fn redpill_balance_use_is_sent_with_subscription_and_dropped_only_when_off_for_legacy_servers(
) {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let app = Router::new().route(
        "/key",
        post({
            let requests = requests.clone();
            move |Json(request): Json<Value>| async move {
                let rejected = request.get("overflow_to_credits").is_some();
                requests.lock().unwrap().push(request);
                if rejected {
                    return (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        Json(json!({"detail": [{"type": "extra_forbidden", "loc": ["body", "overflow_to_credits"]}]})),
                    );
                }
                (StatusCode::OK, Json(json!({"funding": "subscription"})))
            }
        }),
    );
    let (base, _server) = serve_test_app(app).await;
    let client = client().unwrap();
    let key_url = format!("{base}/key");
    let issue = |overflow_to_credits| {
        issue_redpill_key(
            &client,
            &key_url,
            "test-token",
            KeyRequest {
                overflow_to_credits,
                ..key_request("installation", Some(AccountFunding::Subscription))
            },
        )
    };
    issue(Some(false)).await.unwrap();
    let error = issue(Some(true)).await.unwrap_err();
    assert!(error.to_string().contains("does not support balance use"));
    assert_eq!(
        requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.get("overflow_to_credits").cloned())
            .collect::<Vec<_>>(),
        [Some(json!(false)), None, Some(json!(true))]
    );
}

#[tokio::test]
async fn redpill_does_not_retry_balance_without_funding_for_other_key_errors() {
    let cases = [
        (
            StatusCode::FORBIDDEN,
            json!({"error": "keys_permission_required"}),
            "grant key-management permission",
        ),
        (StatusCode::TOO_MANY_REQUESTS, Value::Null, "HTTP 429"),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!([{"type": "extra_forbidden", "loc": ["body", "workspace_id"]}]),
            "HTTP 422",
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!([{"type": "literal_error", "loc": ["body", "funding"]}]),
            "HTTP 422",
        ),
    ];
    let client = client().unwrap();
    let installation_id = Uuid::new_v4().to_string();
    for (status, detail, expected_error) in cases {
        let (base, _server) = serve_test_app(Router::new().route(
            "/key",
            post(move |Json(request): Json<Value>| async move {
                if request.get("funding").is_none() {
                    return (StatusCode::OK, Json(json!({"funding": "subscription"})));
                }
                assert_eq!(request["funding"], "credits");
                (status, Json(json!({"detail": detail})))
            }),
        ))
        .await;
        let error = issue_redpill_key(
            &client,
            &format!("{base}/key"),
            "test-token",
            key_request(&installation_id, Some(AccountFunding::Credits)),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains(expected_error), "{error}");
    }
}

#[tokio::test]
async fn failed_authorization_is_terminal_and_repeatable() {
    let profile = ConfidentialProfileInput {
        id: "profile-test".into(),
        name: "Phala".into(),
        provider: ServiceProvider::Phala,
        remote_url: "https://rapid.inference.phala.com".into(),
    };
    let presentation = LoginPresentation {
        id: "login-test".into(),
        url: "https://cloud.phala.com/cli/verify".into(),
        user_code: None,
    };
    let mut pending = PendingLogin::new(
        presentation,
        profile,
        tokio::spawn(async { Err("Authorization was declined".into()) }),
    );
    let error = timeout(Duration::from_secs(5), async {
        loop {
            match pending.poll("login-test").await {
                Err(error) => break error,
                Ok(_) => tokio::task::yield_now().await,
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(error.to_string(), "Authorization was declined");
    assert_eq!(pending.poll("login-test").await.unwrap_err(), error);
    assert!(!pending.is_active());
    pending.cancel().await.unwrap();
}

#[tokio::test]
async fn redpill_requires_an_explicit_accessible_workspace() {
    let profile = ConfidentialProfileInput {
        id: "profile-test".into(),
        name: "RedPill".into(),
        provider: ServiceProvider::Redpill,
        remote_url: "https://rapid.api.redpill.ai".into(),
    };
    let authorization = Authorization::Redpill {
        access_token: "must-not-be-sent".into(),
        details: AccountLoginDetails {
            auth: ProfileAuth::OAuth {
                account_id: "user_test".into(),
                account_name: None,
                images: None,
                scope: None,
                funding: None,
                overflow_to_credits: None,
            },
            workspaces: vec![AccountWorkspace {
                id: 7,
                name: "Research".into(),
                is_default: false,
            }],
        },
    };
    for selection in [None, Some(999)] {
        let result = authorization.issue(&profile, selection, None, None).await;
        assert_eq!(
            result.err().unwrap().to_string(),
            "Choose a workspace before saving"
        );
    }
}

#[test]
fn workspace_and_balance_responses_are_validated() {
    let valid = AccountWorkspace {
        id: 7,
        name: "Research".into(),
        is_default: false,
    };
    assert!(validate_workspaces(std::slice::from_ref(&valid)).is_ok());
    assert!(validate_workspaces(&[valid.clone(), valid]).is_err());
    assert!(validate_workspaces(&[]).is_err());
    for value in ["NaN", "inf", "not-a-number"] {
        assert!(amount(&json!({"balance": value}), "balance").is_err());
    }
    assert_eq!(
        amount(&json!({"balance": "-1.25"}), "balance").unwrap(),
        "-1.25"
    );
}

pub(crate) fn phala_self(billing: Value) -> Value {
    let mut data = json!({
        "user": {"username": "alice"},
        "workspace": {"name": "Research", "slug": "research-team"},
        "credits": {"balance": "12.5", "granted_balance": "3"},
    });
    data.as_object_mut()
        .unwrap()
        .extend(billing.as_object().unwrap().clone());
    data
}

/// A Phala device authorization mock whose token endpoint answers `errors`
/// in order (`detail.error`, as Phala nests them), then issues a key whose
/// `GET /api/v1/private_ai/self` answers `key_self`.
async fn phala_mock(
    errors: &'static [&'static str],
    key_self: Value,
) -> (
    String,
    Arc<std::sync::atomic::AtomicUsize>,
    AbortOnDropHandle<std::io::Result<()>>,
) {
    phala_server(errors, phala_self_route(key_self)).await
}

pub(crate) fn phala_self_route(key_self: Value) -> axum::routing::MethodRouter {
    get(move |headers: HeaderMap| async move {
        assert_eq!(headers["authorization"], "Bearer sk-test-credential");
        Json(key_self)
    })
}

async fn phala_server(
    errors: &'static [&'static str],
    key_self: axum::routing::MethodRouter,
) -> (
    String,
    Arc<std::sync::atomic::AtomicUsize>,
    AbortOnDropHandle<std::io::Result<()>>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let token_calls = calls.clone();
    let tokens = post(move |Json(body): Json<Value>| {
        let calls = token_calls.clone();
        async move {
            assert_eq!(body["device_code"], "test-device");
            assert_eq!(
                body["grant_type"],
                "urn:ietf:params:oauth:grant-type:device_code"
            );
            match errors.get(calls.fetch_add(1, Ordering::SeqCst)) {
                Some(error) => (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"detail":{"error":error}})),
                ),
                None => (
                    StatusCode::OK,
                    Json(json!({"access_token":"sk-test-credential"})),
                ),
            }
        }
    });
    let app = Router::new()
        .route("/api/v1/auth/device/token", tokens)
        .route("/api/v1/private_ai/self", key_self);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = AbortOnDropHandle::new(tokio::spawn(
        async move { axum::serve(listener, app).await },
    ));
    (base, calls, server)
}

/// Ends the whole sign-in, as 15 minutes would.
pub(crate) fn expire(pending: &mut PendingLogin) {
    pending.deadline = Instant::now();
}

/// A Phala sign-in waiting on [`phala_server`], as `begin` starts it, and the
/// number of times the token endpoint was asked.
pub(crate) async fn phala_pending(
    errors: &'static [&'static str],
    key_self: axum::routing::MethodRouter,
    expires: u64,
) -> (
    PendingLogin,
    ConfidentialProfileInput,
    Arc<std::sync::atomic::AtomicUsize>,
    AbortOnDropHandle<std::io::Result<()>>,
) {
    let (base, calls, server) = phala_server(errors, key_self).await;
    let profile = ConfidentialProfileInput {
        id: "profile-test".into(),
        name: "Phala".into(),
        provider: ServiceProvider::Phala,
        remote_url: "https://rapid.inference.phala.com".into(),
    };
    let presentation = LoginPresentation {
        id: "login-test".into(),
        url: "https://cloud.phala.com/cli/verify".into(),
        user_code: None,
    };
    let worker = tokio::spawn(async move {
        phala(Client::new(), "test-device".into(), 1, expires, &base)
            .await
            .map(Authorization::Inference)
    });
    (
        PendingLogin::new(presentation, profile.clone(), worker),
        profile,
        calls,
        server,
    )
}

#[tokio::test]
async fn phala_polling_uses_the_device_authorization_contract() {
    let (base, calls, _server) =
        phala_mock(&["authorization_pending"], phala_self(json!({}))).await;
    let credential = phala_at(client().unwrap(), "test-device".into(), 0, &base)
        .await
        .unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    // An older Phala server reports no billing method; none is assumed.
    assert!(matches!(
        credential.auth,
        ProfileAuth::OAuth { ref account_id, funding: None, overflow_to_credits: None, .. }
            if account_id == "alice"
    ));
}

#[tokio::test]
async fn phala_login_saves_the_billing_method_chosen_on_the_approval_page() {
    for (billing, funding, overflow) in [
        (
            json!({"funding": "subscription", "overflow_to_credits": false, "plan_name": "Pro"}),
            Some(AccountFunding::Subscription),
            Some(false),
        ),
        (
            json!({"funding": "subscription", "overflow_to_credits": true}),
            Some(AccountFunding::Subscription),
            Some(true),
        ),
        // Balance use applies only to a subscription key.
        (
            json!({"funding": "credits", "overflow_to_credits": true}),
            Some(AccountFunding::Credits),
            None,
        ),
        (json!({"funding": "free"}), None, None),
    ] {
        let (base, _, _server) = phala_mock(&[], phala_self(billing.clone())).await;
        let credential = phala_at(client().unwrap(), "test-device".into(), 0, &base)
            .await
            .unwrap();
        let ProfileAuth::OAuth {
            funding: saved,
            overflow_to_credits,
            scope,
            ..
        } = credential.auth
        else {
            panic!("{billing}");
        };
        assert_eq!(
            (saved, overflow_to_credits),
            (funding, overflow),
            "{billing}"
        );
        assert_eq!(
            scope.unwrap().workspace_slug.as_deref(),
            Some("research-team")
        );
    }
}

// Cloud spends the approval when it returns the key, so only the metadata read
// may repeat. The paused clock can also fire the request timeout early, which is
// one more transient failure; `phala_at` has no expiry that could fire instead.
#[tokio::test(start_paused = true)]
async fn phala_keeps_the_issued_key_while_its_metadata_is_late_or_has_no_slug() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for (first_delay, first_status) in [
        (20, StatusCode::OK),
        (600, StatusCode::OK),
        (0, StatusCode::BAD_GATEWAY),
        (0, StatusCode::TOO_MANY_REQUESTS),
    ] {
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        let mut data = phala_self(json!({"funding": "subscription"}));
        data["workspace"]["slug"] = Value::Null;
        let (base, mints, _server) = phala_server(
            &[],
            get(move || async move {
                let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
                if first {
                    tokio::time::sleep(Duration::from_secs(first_delay)).await;
                }
                // A proxy's error page is not JSON.
                if first && !first_status.is_success() {
                    (first_status, "unavailable".to_owned())
                } else {
                    (StatusCode::OK, data.to_string())
                }
            }),
        )
        .await;
        let credential = phala_at(Client::new(), "test-device".into(), 1, &base)
            .await
            .unwrap();
        assert_eq!(credential.key, "sk-test-credential");
        assert_eq!(
            mints.load(Ordering::SeqCst),
            1,
            "{first_delay} {first_status}"
        );
        if !first_status.is_success() {
            assert!(reads.load(Ordering::SeqCst) > 1);
        }
        let ProfileAuth::OAuth { scope, funding, .. } = credential.auth else {
            panic!("expected an account");
        };
        assert_eq!(funding, Some(AccountFunding::Subscription));
        let scope = scope.unwrap();
        assert_eq!(scope.workspace.as_deref(), Some("Research"));
        assert!(scope.workspace_slug.is_none());
    }
}

#[tokio::test]
async fn phala_metadata_refusals_end_the_sign_in() {
    let (base, mints, _server) = phala_server(
        &[],
        get(|| async { (StatusCode::UNAUTHORIZED, Json(json!({}))) }),
    )
    .await;
    let error = phala(Client::new(), "test-device".into(), 0, 60, &base)
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("no longer accepts this key"));
    assert_eq!(mints.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn phala_balance_reports_the_key_plan_only_when_known() {
    let parse = |billing: Value| {
        parse_account_balance(
            &ServiceProvider::Phala,
            StatusCode::OK,
            &phala_self(billing),
        )
        .unwrap()
        .unwrap()
    };
    let legacy = parse(json!({}));
    assert_eq!(legacy.balance_usd.as_deref(), Some("12.5"));
    assert_eq!(legacy.granted_usd.as_deref(), Some("3"));
    assert!(legacy.funding.is_none() && legacy.used_percent.is_none());
    assert!(legacy.subscription_inactive.is_none());
    let mut without_slug = phala_self(json!({}));
    without_slug["workspace"]["slug"] = Value::Null;
    let without_slug =
        parse_account_balance(&ServiceProvider::Phala, StatusCode::OK, &without_slug)
            .unwrap()
            .unwrap();
    assert_eq!(without_slug.balance_usd.as_deref(), Some("12.5"));
    assert!(without_slug.scope.workspace_slug.is_none());

    let active = parse(json!({
        "funding": "subscription", "overflow_to_credits": false, "used_percent": 42,
        "resets_at": "2026-12-21T00:00:00Z", "plan_name": "Pro", "subscription_inactive": false,
    }));
    assert_eq!(active.funding, Some(AccountFunding::Subscription));
    assert_eq!(active.overflow_to_credits, Some(false));
    assert_eq!(active.subscription_inactive, Some(false));
    assert_eq!(active.used_percent, Some(42));
    assert_eq!(active.resets_at.as_deref(), Some("2026-12-21T00:00:00Z"));
    assert_eq!(active.plan_name.as_deref(), Some("Pro"));
    // The workspace balance stays visible for Balance use beyond the plan.
    assert_eq!(active.balance_usd.as_deref(), Some("12.5"));

    let inactive = parse(json!({
        "funding": "subscription", "used_percent": 100, "resets_at": "2026-12-21T00:00:00Z",
        "plan_name": "Pro", "subscription_inactive": true,
    }));
    assert_eq!(inactive.subscription_inactive, Some(true));
    assert!(inactive.used_percent.is_none() && inactive.resets_at.is_none());

    let limited = parse(json!({"funding": "subscription", "used_percent": 100}));
    assert_eq!(limited.used_percent, Some(100));
    assert!(limited.subscription_inactive.is_none());
    // Unknown is left out of the management API rather than sent as false.
    assert!(serde_json::to_value(&limited)
        .unwrap()
        .get("subscriptionInactive")
        .is_none());

    // Unknown or malformed values stay unknown rather than guessed.
    let malformed = parse(json!({
        "funding": "subscription", "overflow_to_credits": "yes", "used_percent": 101,
        "resets_at": "2026-12-21T08:00:00+08:00", "plan_name": "", "subscription_inactive": "true",
    }));
    assert_eq!(malformed.funding, Some(AccountFunding::Subscription));
    assert!(malformed.overflow_to_credits.is_none());
    assert!(malformed.used_percent.is_none() && malformed.resets_at.is_none());
    assert!(malformed.plan_name.is_none() && malformed.subscription_inactive.is_none());

    // A Balance key carries no plan details even if a server sends them.
    let credits = parse(json!({
        "funding": "credits", "used_percent": 10, "plan_name": "Pro", "subscription_inactive": true,
    }));
    assert_eq!(credits.funding, Some(AccountFunding::Credits));
    assert!(credits.used_percent.is_none() && credits.plan_name.is_none());
    assert!(credits.subscription_inactive.is_none());
}

#[test]
fn phala_errors_say_what_to_do_in_phala_cloud() {
    let message = |status, data: Value| phala_error(status, &data).to_string();
    assert_eq!(
        message(StatusCode::BAD_REQUEST, json!({"detail": {"error": "access_denied"}})),
        "Account: Phala Cloud did not approve this sign-in. Sign in again; to use a subscription, check your Private AI plan in Phala Cloud first."
    );
    assert_eq!(
        message(
            StatusCode::BAD_REQUEST,
            json!({"detail": {"error": "expired_token"}})
        ),
        "Account: Authorization expired; sign in again."
    );
    assert_eq!(
        message(StatusCode::UNAUTHORIZED, json!({})),
        "Account: Phala Cloud no longer accepts this key. Sign in again."
    );
    // Only `private_ai_disabled` says so; another 403 has another cause.
    assert_eq!(
        message(StatusCode::FORBIDDEN, json!({})),
        "Account: Phala Cloud rejected the request (HTTP 403). Retry, or check Private AI in Phala Cloud."
    );
    assert_eq!(
        message(StatusCode::BAD_REQUEST, json!({"error_code": "ERR-05-002"})),
        "Account: This workspace has reached Phala Cloud's limit on sign-in attempts for now. Try again later."
    );
    // Phala Cloud's device sign-in refusals. `temporarily_unavailable` is retried instead.
    for (code, expected) in [
        (
            "private_ai_plans_unavailable",
            "New subscription keys are unavailable",
        ),
        (
            "subscription_key_limit_reached",
            "has reached its key limit",
        ),
        ("subscription_not_active", "not confirmed or is past due"),
        (
            "subscription_state_unavailable",
            "could not check your Private AI plan",
        ),
        ("no_active_subscription", "no active Private AI plan"),
        ("private_ai_disabled", "Private AI is turned off"),
        (
            "subscription_owner_required",
            "Only the owner of a personal workspace",
        ),
    ] {
        let shown = message(
            StatusCode::BAD_REQUEST,
            json!({"detail": {"error": code, "error_description": "server text"}}),
        );
        assert!(shown.contains(expected), "{code}: {shown}");
        assert!(!shown.contains("server text"), "{code}: {shown}");
    }
    assert_eq!(
        message(
            StatusCode::BAD_REQUEST,
            json!({"error_code": "ERR-05-001", "message": "internal text not shown"})
        ),
        "Account: Phala Cloud rejected the request (HTTP 400, ERR-05-001). Retry, or check Private AI in Phala Cloud."
    );
    for code in ["ERR-05-0011", "secret", "ERR-AB-001"] {
        assert_eq!(
            message(StatusCode::BAD_GATEWAY, json!({"error_code": code})),
            "Account: Phala Cloud rejected the request (HTTP 502). Retry, or check Private AI in Phala Cloud."
        );
    }
}

// The paused clock skips the polling sleeps. Polling ends before the metadata
// request and the client has no timeouts, so no timer can fire during I/O.
#[tokio::test(start_paused = true)]
async fn phala_retries_the_same_device_code_more_slowly_when_asked() {
    // The mock checks that every poll sends the same device code.
    let (base, calls, _server) = phala_mock(
        &["slow_down", "temporarily_unavailable", "access_denied"],
        phala_self(json!({})),
    )
    .await;
    let started = Instant::now();
    let error = phala_at(Client::new(), "test-device".into(), 0, &base)
        .await
        .err()
        .unwrap();
    assert!(error
        .to_string()
        .contains("Phala Cloud did not approve this sign-in"));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    // RFC 8628 §3.5: 5 seconds, then 10.
    assert!(started.elapsed() >= Duration::from_secs(15));
}

#[tokio::test(start_paused = true)]
async fn phala_signs_in_after_cloud_could_not_confirm_the_key() {
    let (base, calls, _server) =
        phala_mock(&["temporarily_unavailable"], phala_self(json!({}))).await;
    let credential = phala_at(Client::new(), "test-device".into(), 0, &base)
        .await
        .unwrap();
    assert_eq!(credential.key, "sk-test-credential");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

// Real time: a paused clock may jump to the expiry while a poll is in flight.
#[tokio::test]
async fn phala_backoff_stops_when_the_sign_in_expires_or_is_cancelled() {
    use std::sync::atomic::Ordering;
    const UNCONFIRMED: &[&str] = &["temporarily_unavailable"; 8];
    let (base, calls, _server) = phala_mock(UNCONFIRMED, phala_self(json!({}))).await;
    let error = phala(Client::new(), "test-device".into(), 0, 2, &base)
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("expired before it finished"));
    // The second poll would have come after 5 seconds.
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let (mut pending, _, calls, _server) =
        phala_pending(UNCONFIRMED, phala_self_route(phala_self(json!({}))), 60).await;
    while calls.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    pending.cancel().await.unwrap();
    drop(pending);
    // Nothing is in flight now, so the clock can skip the backoff.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(30)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// Cloud may answer the token request long after the usual client timeout, and
/// returns the key only once.
#[tokio::test]
async fn phala_waits_for_a_key_that_cloud_is_slow_to_create() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;
    let mints = Arc::new(AtomicUsize::new(0));
    let (asked, created) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (count, arrived, ready) = (mints.clone(), asked.clone(), created.clone());
    let app = Router::new()
        .route(
            "/api/v1/auth/device/token",
            post(move || async move {
                count.fetch_add(1, Ordering::SeqCst);
                arrived.notify_one();
                ready.notified().await;
                Json(json!({"access_token": "sk-test-credential"}))
            }),
        )
        .route(
            "/api/v1/private_ai/self",
            phala_self_route(phala_self(json!({}))),
        );
    let (base, _server) = serve_test_app(app).await;
    // The client `begin` uses, with its own shorter timeout.
    let login =
        tokio::spawn(
            async move { phala(client().unwrap(), "test-device".into(), 0, 900, &base).await },
        );
    asked.notified().await;
    // The request is waiting for its answer, so the clock can move on safely.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(80)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(50)).await;
    created.notify_one();
    let credential = timeout(Duration::from_secs(5), login)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(credential.key, "sk-test-credential");
    assert_eq!(mints.load(Ordering::SeqCst), 1);
}

/// A server that sends `response` as it is to every request and then hangs up.
async fn raw_server(
    response: String,
) -> (
    String,
    Arc<std::sync::atomic::AtomicUsize>,
    AbortOnDropHandle<()>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let server = AbortOnDropHandle::new(tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            // The client may stop reading an oversized body.
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    }));
    (base, requests, server)
}

#[tokio::test]
async fn refusals_with_an_unreadable_body_keep_their_status_and_end() {
    let truncated = |status: &str| {
        format!(
            "HTTP/1.1 {status}\r\ncontent-length: 500\r\nconnection: close\r\n\r\n{{\"detail\":"
        )
    };
    let oversized = |status: &str| {
        format!(
            "HTTP/1.1 {status}\r\ncontent-length: 70000\r\nconnection: close\r\n\r\n{}",
            "x".repeat(70_000)
        )
    };
    for (response, message) in [
        (truncated("401 Unauthorized"), "no longer accepts this key"),
        (oversized("401 Unauthorized"), "no longer accepts this key"),
        (truncated("403 Forbidden"), "HTTP 403"),
        (oversized("404 Not Found"), "HTTP 404"),
    ] {
        let (base, requests, _server) = raw_server(response).await;
        let error = timeout(
            Duration::from_secs(5),
            key_self(&Client::new(), "sk-test-credential", 1, &base),
        )
        .await
        .expect("a refusal must not be retried")
        .unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
        assert_eq!(
            error.code(),
            desktop_core::protocol::ErrorCode::AccountError
        );
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Other account requests keep the status too.
        let error = request_json(Client::new().get(&base)).await.unwrap_err();
        assert!(error.to_string().contains("rejected the request (HTTP 40"));
    }
}

#[test]
fn structured_account_errors_survive_the_management_boundary_without_raw_details() {
    let error = account_error(
        StatusCode::FORBIDDEN,
        &json!({"detail":{"error":"device_disabled","internal":"secret-do-not-show"}}),
    );
    let public = desktop_core::protocol::Error::from(error);
    assert_eq!(public.code, desktop_core::protocol::ErrorCode::AccountError);
    assert!(public.message.contains("disabled"));
    assert!(!public.message.contains("secret"));
}

#[test]
fn authorization_urls_cannot_redirect_credentials_to_another_origin() {
    for url in [
        "http://clerk.redpill.ai/oauth/token",
        "https://clerk.redpill.ai.attacker.invalid/oauth/token",
        "https://user@clerk.redpill.ai/oauth/token",
        "https://clerk.redpill.ai/oauth/token#fragment",
    ] {
        assert!(trusted_url(url, ISSUER).is_err());
    }
    assert!(trusted_url("https://clerk.redpill.ai/oauth/token", ISSUER).is_ok());
}

#[test]
fn discovery_without_device_authorization_fails_closed() {
    let mut discovery = json!({"issuer":ISSUER,"grant_types_supported":["authorization_code","urn:ietf:params:oauth:grant-type:device_code"],"token_endpoint_auth_methods_supported":["none"]});
    assert!(validate_discovery(&discovery).is_ok());
    discovery["grant_types_supported"] = json!(["authorization_code"]);
    assert!(validate_discovery(&discovery).is_err());
}

/// A Clerk stand-in: device authorization, then one pending poll before the
/// token, or the token endpoint's `rejection` on every poll.
async fn device_server(rejection: Option<&'static str>) -> (String, AbortOnDropHandle<()>) {
    use axum::{routing::post, Form, Json};
    use std::sync::atomic::{AtomicUsize, Ordering};
    type Fields = Form<std::collections::HashMap<String, String>>;
    let polls = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/oauth/device_authorization",
            post(|Form(form): Fields| async move {
                assert_eq!(form["client_id"], REDPILL_CLIENT_ID);
                assert_eq!(form["scope"], "openid profile user:org:read");
                Json(json!({
                    "device_code": "device-secret", "user_code": "ABCD-EFGH",
                    "verification_uri": "https://accounts.redpill.ai/device",
                    "verification_uri_complete": "https://accounts.redpill.ai/device?user_code=ABCD-EFGH",
                    "expires_in": 600, "interval": 1
                }))
            }),
        )
        .route(
            "/oauth/token",
            post(move |Form(form): Fields| {
                let poll = polls.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert_eq!(form["grant_type"], "urn:ietf:params:oauth:grant-type:device_code");
                    assert_eq!(form["client_id"], REDPILL_CLIENT_ID);
                    assert_eq!(form["device_code"], "device-secret");
                    let error = rejection.or((poll == 0).then_some("authorization_pending"));
                    match error {
                        Some(error) => (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error": error, "error_description": "secret-detail"})),
                        ),
                        None => (
                            StatusCode::OK,
                            Json(json!({"access_token": "clerk-access", "token_type": "Bearer", "expires_in": 60})),
                        ),
                    }
                }
            }),
        )
        .route(
            "/oauth/userinfo",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers["authorization"], "Bearer clerk-access");
                Json(json!({"sub": "user_alice"}))
            }),
        )
        .route(
            "/api/oauth/account",
            get(|| async {
                Json(json!({
                    "user_id": "user_alice", "user_name": "Alice",
                    "organization_id": "org_test", "organization_slug": "research", "organization_name": "Research",
                    "workspaces": [{"id": 7, "name": "Default", "is_default": true}]
                }))
            }),
        );
    serve_test_app(app).await
}

fn device_client(base: &str) -> RedpillClient {
    redpill_client(
        DeviceAuthorizationUrl::new(format!("{base}/oauth/device_authorization")).unwrap(),
        TokenUrl::new(format!("{base}/oauth/token")).unwrap(),
    )
}

#[tokio::test]
async fn redpill_device_flow_polls_until_the_user_approves() {
    let (base, _server) = device_server(None).await;
    let client = client().unwrap();
    let oauth = device_client(&base);
    let device = device_authorization(&client, &oauth).await.unwrap();
    assert_eq!(device.user_code().secret(), "ABCD-EFGH");
    let authorization = redpill(
        &client,
        &oauth,
        &device,
        &format!("{base}/oauth/userinfo"),
        &format!("{base}/api/oauth/account"),
    )
    .await
    .unwrap();
    let Authorization::Redpill {
        access_token,
        details,
    } = authorization
    else {
        panic!("Expected a RedPill authorization")
    };
    assert_eq!(access_token, "clerk-access");
    assert_eq!(details.workspaces[0].id, 7);
}

#[tokio::test]
async fn redpill_device_errors_never_echo_the_response() {
    for (rejection, message) in [
        ("access_denied", "Account: Authorization was declined."),
        ("invalid_grant", "Account: Service rejected the request"),
    ] {
        let (base, _server) = device_server(Some(rejection)).await;
        let client = client().unwrap();
        let oauth = device_client(&base);
        let device = device_authorization(&client, &oauth).await.unwrap();
        let error = redpill(&client, &oauth, &device, &base, &base)
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(error.starts_with(message), "{error}");
        assert!(!error.contains("secret"));
    }
}

#[test]
fn account_errors_name_what_the_user_can_do() {
    let cases = [
        ("org_required", "Select an organization on the sign-in page and try again."),
        ("keys_permission_required", "Your organization must grant key-management permission before you can sign in."),
        ("organization_permission_required", "Your organization must grant key-management permission before you can sign in."),
        ("rate_limited", "Balance refresh is temporarily limited. Try again in a minute."),
        ("balance_unavailable", "Balance is temporarily unavailable. Try refreshing later."),
        ("billing_permission_required", "Your account does not have permission to view this balance."),
        ("account_mapping_conflict", "Account setup conflicts with an existing account. Contact RedPill support."),
        ("account_setup_unavailable", "Account setup is temporarily unavailable. Try signing in again."),
        ("account_service_unavailable", "Account setup is temporarily unavailable. Try signing in again."),
        ("organization_unavailable", "Account setup is temporarily unavailable. Try signing in again."),
        ("authorization_unavailable", "Account setup is temporarily unavailable. Try signing in again."),
        ("device_disabled", "This device key was disabled. Manage it in RedPill Keys before signing in again."),
        ("subscription_personal_org_only", "Subscriptions work only in your personal organization. Choose Balance or switch to your personal organization."),
        ("device_migration_required", "This device credential needs repair in RedPill Keys."),
        ("device_credential_mismatch", "This device credential needs repair in RedPill Keys."),
        ("invalid_authorization", "Your authorization is no longer valid. Sign in again."),
        ("invalid_identity", "Your authorization is no longer valid. Sign in again."),
        ("credentials_required", "Your authorization is no longer valid. Sign in again."),
        ("device_unavailable", "Your authorization is no longer valid. Sign in again."),
        ("key_store_unavailable", "The credential service is unavailable. Retry saving; your previous credential is unchanged."),
        ("account_unavailable", "This account is unavailable. Contact your organization administrator."),
        ("not_available", "Account sign-in is not enabled for this provider."),
        ("access_denied", "Authorization was declined."),
        ("expired_token", "Authorization expired; sign in again."),
        ("unknown_code", "Service rejected the request (HTTP 400). Retry or contact support."),
    ];
    for (code, message) in cases {
        for data in [
            json!({ "error": code }),
            json!({ "detail": { "error": code } }),
        ] {
            let error = account_error(StatusCode::BAD_REQUEST, &data);
            assert_eq!(
                desktop_core::protocol::Error::from(error),
                desktop_core::protocol::Error::account(format!("Account: {message}")),
                "{data}"
            );
        }
    }
    assert_eq!(
        account_error(StatusCode::BAD_GATEWAY, &json!({})).to_string(),
        "Account: Service rejected the request (HTTP 502). Retry or contact support."
    );
}
