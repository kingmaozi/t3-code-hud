use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use t3_core::{T3Error, T3Result};

use crate::http_transport::{HttpRequest, HttpResponse, HttpTransport, MockHttpTransport};

use super::tests_agy::{TempDir, setup_fake_agy_fixture};
use super::*;

#[test]
fn devin_opencode_and_external_quota_aggregator_respect_native_and_remote_skips() -> T3Result<()> {
    let dir = TempDir::new("ext-agg")?;
    let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
    let agy_cfg = setup_fake_agy_fixture(&dir.0, Arc::clone(&clock))?;

    // Devin credentials.toml
    let devin_dir = dir.0.join(".local").join("share").join("devin");
    fs::create_dir_all(&devin_dir)?;
    fs::write(
        devin_dir.join("credentials.toml"),
        "windsurf_api_key = \"devin-key-1\"\napi_server_url = \"https://server.codeium.com\"\n",
    )?;

    // OpenCode Go auth.json
    let oc_dir = dir.0.join(".local").join("share").join("opencode");
    fs::create_dir_all(&oc_dir)?;
    fs::write(
        oc_dir.join("auth.json"),
        r#"{"opencode-go":{"key":"oc-token-1"}}"#,
    )?;

    let devin_http = MockHttpTransport::new();
    devin_http.push_json(
        200,
        &serde_json::json!({
            "userStatus": {
                "planStatus": {
                    "planInfo": { "planName": "Team" },
                    "weeklyQuotaRemainingPercent": 60,
                    "dailyQuotaRemainingPercent": 80
                }
            }
        }),
    );

    let oc_http = MockHttpTransport::new();
    oc_http.push_json(
        200,
        &serde_json::json!({
            "usage": {
                "weekly": { "percent": 32.5, "resetsAt": 1760500000 },
                "rolling": { "remainingPercent": 70 }
            }
        }),
    );

    let mut devin_cfg = DevinQuotaConfig::with_home_dir(&dir.0);
    devin_cfg.check_t3_enabled = false;
    devin_cfg.clock = Arc::new({
        let c = Arc::clone(&clock);
        move || c.load(Ordering::SeqCst)
    });

    let mut oc_cfg = OpencodeGoQuotaConfig::with_home_dir(&dir.0);
    oc_cfg.check_t3_enabled = false;
    oc_cfg.clock = Arc::new({
        let c = Arc::clone(&clock);
        move || c.load(Ordering::SeqCst)
    });

    let agg = ExternalQuotaAggregator::new(
        "11111111-2222-4333-8444-555555555555",
        AgyQuotaReader::new(agy_cfg, MockAgyCommandRunner::new()),
        DevinQuotaReader::new(devin_cfg, devin_http),
        OpencodeGoQuotaReader::new(oc_cfg, oc_http),
    );

    // 1. Local with native AGY present -> skips AGY, returns Devin + OpenCode Go.
    let native_skip = agg.read_external_quotas(&ExternalQuotaRequest {
        timeout_ms: None,
        force: false,
        manual_agy_probe: true,
        environment_id: Some("11111111-2222-4333-8444-555555555555".to_owned()),
        observed_env_id: Some("11111111-2222-4333-8444-555555555555".to_owned()),
        skip_local_agy: false,
        has_native_agy_quota: true,
    });
    assert_eq!(native_skip.agy_skipped_native, Some(true));
    assert_eq!(native_skip.providers.len(), 2);
    assert_eq!(native_skip.providers[0].driver, "devin");
    assert_eq!(
        native_skip.providers[0].usage_limits.windows[0].used_percent,
        40.0
    );
    assert_eq!(native_skip.providers[1].driver, "opencode");
    assert_eq!(
        native_skip.providers[1].usage_limits.windows[1].used_percent,
        30.0
    );

    // 2. Remote environment -> skips both local AGY and OpenCode Go.
    let remote = agg.read_external_quotas(&ExternalQuotaRequest {
        timeout_ms: None,
        force: false,
        manual_agy_probe: true,
        environment_id: Some("99999999-2222-4333-8444-555555555555".to_owned()),
        observed_env_id: None,
        skip_local_agy: false,
        has_native_agy_quota: false,
    });
    assert_eq!(remote.agy_skipped_remote, Some(true));
    assert_eq!(remote.providers.len(), 1);
    assert_eq!(remote.providers[0].driver, "devin");
    Ok(())
}

#[test]
fn devin_credentials_rejects_http_url() {
    let bad = "windsurf_api_key = \"k\"\napi_server_url = \"http://insecure.example.com\"\n";
    assert!(parse_devin_credentials_toml(bad).is_none());

    let good_default = "windsurf_api_key = \"k\"\n";
    let parsed = parse_devin_credentials_toml(good_default);
    assert!(parsed.is_some());
    if let Some(c) = parsed {
        assert_eq!(c.server_url, DEVIN_DEFAULT_SERVER_URL);
    }
}

#[test]
fn devin_and_opencode_prevent_cross_account_cache_pollution_and_stale_gen_races() -> T3Result<()> {
    use std::sync::mpsc;

    // 1. Devin: switch account -> failure MUST NOT return Account A's cached provider!
    let dir = TempDir::new("quota-fp-gen")?;
    let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
    let devin_dir = dir.0.join(".local").join("share").join("devin");
    fs::create_dir_all(&devin_dir)?;
    let creds_path = devin_dir.join("credentials.toml");
    fs::write(
        &creds_path,
        "windsurf_api_key = \"acct-A\"\napi_server_url = \"https://server.codeium.com\"\n",
    )?;

    let http = MockHttpTransport::new();
    http.push_json(
        200,
        &serde_json::json!({
            "userStatus": { "planStatus": {
                "planInfo": { "planName": "AccountA" },
                "weeklyQuotaRemainingPercent": 90
            }}
        }),
    );
    http.push_response(500, vec![], b"upstream error".to_vec());

    let mut dcfg = DevinQuotaConfig::with_home_dir(&dir.0);
    dcfg.check_t3_enabled = false;
    dcfg.clock = Arc::new({
        let c = Arc::clone(&clock);
        move || c.load(Ordering::SeqCst)
    });
    let devin = DevinQuotaReader::new(dcfg, http);

    let r_a = devin.read_devin_quota(false);
    assert!(r_a.available);
    assert_eq!(
        r_a.provider.as_ref().and_then(|p| p.plan_name.as_deref()),
        Some("AccountA")
    );

    // Switch credentials to Account B within TTL window -> MUST NOT return Account A cache!
    fs::write(
        &creds_path,
        "windsurf_api_key = \"acct-B\"\napi_server_url = \"https://server.codeium.com\"\n",
    )?;
    let r_b_fail = devin.read_devin_quota(false);
    assert!(!r_b_fail.available);
    assert!(r_b_fail.provider.is_none());

    // 2. Concurrent generation race on Devin: slow request for Account A completes AFTER
    //    Account B has already succeeded -> old Account A response MUST be discarded!
    struct GatedDevinTransport {
        started_tx: Mutex<Option<mpsc::Sender<()>>>,
        release_rx: Mutex<Option<mpsc::Receiver<()>>>,
    }
    impl HttpTransport for GatedDevinTransport {
        fn request(&self, req: &HttpRequest) -> T3Result<HttpResponse> {
            let body_str = req
                .body
                .as_deref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            if body_str.contains("acct-slow-A") {
                if let Ok(mut tx) = self.started_tx.lock()
                    && let Some(sender) = tx.take()
                {
                    let _ = sender.send(());
                }
                if let Ok(mut rx) = self.release_rx.lock()
                    && let Some(receiver) = rx.take()
                {
                    let _ = receiver.recv();
                }
                let json = serde_json::json!({
                    "userStatus": { "planStatus": {
                        "planInfo": { "planName": "StaleA" },
                        "weeklyQuotaRemainingPercent": 10
                    }}
                });
                return Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: serde_json::to_vec(&json).unwrap_or_default(),
                });
            }
            let json = serde_json::json!({
                "userStatus": { "planStatus": {
                    "planInfo": { "planName": "FreshB" },
                    "weeklyQuotaRemainingPercent": 80
                }}
            });
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: serde_json::to_vec(&json).unwrap_or_default(),
            })
        }
    }

    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    fs::write(&creds_path, "windsurf_api_key = \"acct-slow-A\"\n")?;

    let mut dcfg2 = DevinQuotaConfig::with_home_dir(&dir.0);
    dcfg2.check_t3_enabled = false;
    dcfg2.clock = Arc::new(move || clock.load(Ordering::SeqCst));
    let devin_race = Arc::new(DevinQuotaReader::new(
        dcfg2,
        GatedDevinTransport {
            started_tx: Mutex::new(Some(started_tx)),
            release_rx: Mutex::new(Some(release_rx)),
        },
    ));

    let d_t1 = Arc::clone(&devin_race);
    let t1 = thread::spawn(move || d_t1.read_devin_quota(false));
    let _ = started_rx.recv();

    // Switch credentials to Account B and fetch fresh Account B quota while A is in flight.
    fs::write(&creds_path, "windsurf_api_key = \"acct-fast-B\"\n")?;
    let r_b = devin_race.read_devin_quota(false);
    assert_eq!(
        r_b.provider.as_ref().and_then(|p| p.plan_name.as_deref()),
        Some("FreshB")
    );

    // Now let slow Account A finish -> must be discarded and NEVER pollute Account B cache!
    let _ = release_tx.send(());
    let r_stale_a = t1
        .join()
        .map_err(|_| T3Error::Other("race thread panicked".to_owned()))?;
    assert!(!r_stale_a.available);
    assert_eq!(r_stale_a.reason.as_deref(), Some("credentials_changed"));

    let r_b_cached = devin_race.read_devin_quota(false);
    assert!(r_b_cached.cached);
    assert_eq!(
        r_b_cached
            .provider
            .as_ref()
            .and_then(|p| p.plan_name.as_deref()),
        Some("FreshB")
    );

    // 3. OpenCode Go: switching key clears prior error backoff immediately and never leaks cache.
    let oc_dir = dir.0.join(".local").join("share").join("opencode");
    fs::create_dir_all(&oc_dir)?;
    let auth_path = oc_dir.join("auth.json");
    fs::write(&auth_path, r#"{"opencode-go":{"key":"oc-key-1"}}"#)?;

    let oc_http = MockHttpTransport::new();
    oc_http.push_response(500, vec![], b"fail-1".to_vec());
    oc_http.push_json(
        200,
        &serde_json::json!({ "usage": { "weekly": { "percent": 15.0 } } }),
    );
    let mut ocfg = OpencodeGoQuotaConfig::with_home_dir(&dir.0);
    ocfg.check_t3_enabled = false;
    let oc = OpencodeGoQuotaReader::new(ocfg, oc_http);

    let oc_fail = oc.read_opencode_go_quota(false);
    assert!(!oc_fail.available);
    // Same key is in backoff -> 0 extra HTTP requests.
    let oc_backoff = oc.read_opencode_go_quota(false);
    assert!(oc_backoff.cached);
    assert!(!oc_backoff.available);
    assert_eq!(oc.transport().recorded_requests().len(), 1);

    // Switch OpenCode key -> generation increments, backoff clears, new account fetches cleanly!
    fs::write(&auth_path, r#"{"opencode-go":{"key":"oc-key-2"}}"#)?;
    let oc_ok = oc.read_opencode_go_quota(false);
    assert!(oc_ok.available);
    assert_eq!(oc.transport().recorded_requests().len(), 2);

    // 4. Disabling Devin in T3 settings clears cache so re-enabling + failure never leaks old data.
    let ud = dir.0.join(".t3").join("userdata");
    fs::create_dir_all(&ud)?;
    fs::write(
        ud.join("settings.json"),
        r#"{"providers":{"acpRegistry_devin":{"enabled":true}}}"#,
    )?;
    fs::write(&creds_path, "windsurf_api_key = \"acct-toggle\"\n")?;
    let d_http = MockHttpTransport::new();
    d_http.push_json(
        200,
        &serde_json::json!({
            "userStatus": { "planStatus": {
                "planInfo": { "planName": "BeforeDisable" },
                "weeklyQuotaRemainingPercent": 50
            }}
        }),
    );
    d_http.push_response(503, vec![], b"down".to_vec());
    let d_toggle = DevinQuotaReader::new(DevinQuotaConfig::with_home_dir(&dir.0), d_http);
    assert!(d_toggle.read_devin_quota(false).available);

    fs::write(
        ud.join("settings.json"),
        r#"{"providers":{"acpRegistry_devin":{"enabled":false}}}"#,
    )?;
    let dis = d_toggle.read_devin_quota(false);
    assert!(!dis.available);
    assert_eq!(dis.reason.as_deref(), Some("disabled"));

    fs::write(
        ud.join("settings.json"),
        r#"{"providers":{"acpRegistry_devin":{"enabled":true}}}"#,
    )?;
    let after_reenable = d_toggle.read_devin_quota(false);
    assert!(!after_reenable.available);
    assert!(after_reenable.provider.is_none());
    Ok(())
}

#[test]
fn agy_cooldown_skips_manual_and_forced_probe_with_zero_wait() -> T3Result<()> {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    struct SharedRunner(Arc<MockAgyCommandRunner>);
    impl AgyCommandRunner for SharedRunner {
        fn run(&self, invocation: &AgyCliInvocation) -> T3Result<AgyCliOutput> {
            self.0.run(invocation)
        }
    }

    const NOW: u64 = 1_760_000_000_000;
    let dir = TempDir::new("agy-cooldown-rpc")?;
    let mut cfg = setup_fake_agy_fixture(&dir.0, Arc::new(AtomicU64::new(NOW)))?;
    cfg.manual_wait = Duration::ZERO;
    // Observe even a redundant worker that wins the zero-wait race without invoking the CLI.
    let worker_seen = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&worker_seen);
    cfg.clock = Arc::new(move || {
        if thread::current().name() == Some("agy-quota") {
            seen.store(true, Ordering::Release);
        }
        NOW
    });
    let runner = Arc::new(MockAgyCommandRunner::new());
    runner.push_output(AgyCliOutput {
        exit_code: Some(0),
        stdout: "agy 1.2.3\n".to_owned(),
        ..Default::default()
    });
    runner.push_output(AgyCliOutput {
        exit_code: Some(0),
        stdout: serde_json::json!({"status":"SUCCESS","command":{"name":"usage","data":{
            "groups":[{"id":"gemini","buckets":[{"window":"5h","remaining_fraction":0.75}]}]
        }}})
        .to_string(),
        ..Default::default()
    });
    let reader = AgyQuotaReader::new(cfg, SharedRunner(Arc::clone(&runner)));
    let warm = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
    assert!(warm.available && !warm.cached);
    assert_eq!(warm.cooldown_until, Some(NOW + AGY_CACHE_TTL_MS));
    assert_eq!(runner.spawn_count(), 2);

    let agg = ExternalQuotaAggregator::new(
        "local",
        reader,
        DevinQuotaReader::new(
            DevinQuotaConfig::with_home_dir(&dir.0),
            MockHttpTransport::new(),
        ),
        OpencodeGoQuotaReader::new(
            OpencodeGoQuotaConfig::with_home_dir(&dir.0),
            MockHttpTransport::new(),
        ),
    );
    let manual = ExternalQuotaRequest {
        manual_agy_probe: true,
        ..Default::default()
    };
    let normal = agg.read_external_quotas(&manual);
    let forced = agg.read_external_quotas(&ExternalQuotaRequest {
        force: true,
        ..manual
    });
    for result in [normal, forced] {
        assert_eq!(result.pending, None);
        assert_eq!(result.agy_cooldown_until, warm.cooldown_until);
        assert_eq!(result.providers, warm.providers);
    }
    assert!(!worker_seen.load(Ordering::Acquire));
    assert_eq!(runner.spawn_count(), 2);
    Ok(())
}

#[test]
fn manual_probe_timeout_returns_pending_until_background_cache_is_persisted() -> T3Result<()> {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct GatedRunner {
        release: Mutex<mpsc::Receiver<()>>,
        calls: Arc<AtomicU64>,
    }
    impl AgyCommandRunner for GatedRunner {
        fn run(&self, invocation: &AgyCliInvocation) -> T3Result<AgyCliOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let stdout = if invocation.args == ["--version"] {
                "antigravity cli 1.2.3\n".to_owned()
            } else {
                self.release
                    .lock()
                    .map_err(|e| T3Error::Other(e.to_string()))?
                    .recv_timeout(Duration::from_secs(5))
                    .map_err(|e| T3Error::Other(e.to_string()))?;
                serde_json::json!({"status":"SUCCESS","command":{"name":"usage","data":{
                    "groups":[{"id":"gemini","name":"Gemini","buckets":[
                        {"id":"gemini-5h","window":"5h","remaining_fraction":0.75}
                    ]}]
                }}})
                .to_string()
            };
            Ok(AgyCliOutput {
                exit_code: Some(0),
                stdout,
                ..Default::default()
            })
        }
    }
    let dir = TempDir::new("agy-timeout")?;
    let mut cfg = setup_fake_agy_fixture(&dir.0, Arc::new(AtomicU64::new(1_760_000_000_000)))?;
    assert_eq!(cfg.manual_wait, Duration::from_millis(3500));
    cfg.manual_wait = Duration::from_millis(20);
    let calls = Arc::new(AtomicU64::new(0));
    let (tx, rx) = mpsc::channel();
    let reader = AgyQuotaReader::new(
        cfg.clone(),
        GatedRunner {
            release: Mutex::new(rx),
            calls: Arc::clone(&calls),
        },
    );
    let agg = ExternalQuotaAggregator::new(
        "local",
        reader,
        DevinQuotaReader::new(
            DevinQuotaConfig::with_home_dir(&dir.0),
            MockHttpTransport::new(),
        ),
        OpencodeGoQuotaReader::new(
            OpencodeGoQuotaConfig::with_home_dir(&dir.0),
            MockHttpTransport::new(),
        ),
    );
    let force_only = ExternalQuotaRequest {
        force: true,
        ..Default::default()
    };
    assert!(agg.read_external_quotas(&force_only).providers.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let manual = ExternalQuotaRequest {
        manual_agy_probe: true,
        ..Default::default()
    };
    let start = Instant::now();
    let (late_tx, late_rx) = mpsc::channel();
    let initial = agg.read_external_quotas_with_refresh(
        &manual,
        Arc::new(move || {
            let _ = late_tx.send(());
        }),
    );
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(serde_json::json!(initial)["pending"], true);
    assert_eq!(agg.read_external_quotas(&manual).pending, Some(true));
    assert_eq!(
        agg.read_external_quotas(&Default::default()).pending,
        Some(true)
    );
    assert!(late_rx.try_recv().is_err());
    tx.send(()).map_err(|e| T3Error::Other(e.to_string()))?;
    late_rx
        .recv_timeout(Duration::from_secs(3))
        .map_err(|e| T3Error::Other(e.to_string()))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let ready = loop {
        let current = agg.read_external_quotas(&Default::default());
        if current.pending.is_none() {
            break current;
        }
        assert!(Instant::now() < deadline, "probe did not finish");
        thread::sleep(Duration::from_millis(5));
    };
    assert!(serde_json::json!(ready).get("pending").is_none());
    assert_eq!(ready.providers.len(), 1);
    let reopened = AgyQuotaReader::new(cfg, MockAgyCommandRunner::new());
    assert_eq!(
        reopened.read_agy_quotas(Default::default()).providers,
        ready.providers
    );
    assert_eq!(agg.read_external_quotas(&manual).providers, ready.providers);
    let forced = agg.read_external_quotas(&ExternalQuotaRequest {
        force: true,
        ..manual
    });
    assert_eq!(forced.providers, ready.providers);
    assert!(forced.agy_cooldown_until.is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn opencode_force_bypasses_error_backoff() -> T3Result<()> {
    let dir = TempDir::new("force-opencode")?;
    let auth = dir.0.join(".local/share/opencode");
    fs::create_dir_all(&auth)?;
    fs::write(
        auth.join("auth.json"),
        r#"{"opencode-go":{"key":"fixture"}}"#,
    )?;
    let mut config = OpencodeGoQuotaConfig::with_home_dir(&dir.0);
    config.check_t3_enabled = false;
    let mock = MockHttpTransport::new();
    mock.push_response(500, vec![], vec![]);
    mock.push_json(200, &serde_json::json!({"weekly":{"percent":10}}));
    let reader = OpencodeGoQuotaReader::new(config, mock);
    assert!(!reader.read_opencode_go_quota(false).available);
    assert!(reader.read_opencode_go_quota(false).cached);
    assert!(reader.read_opencode_go_quota(true).available);
    assert_eq!(reader.transport().recorded_requests().len(), 2);
    Ok(())
}

fn quota_configs(
    dir: &TempDir,
) -> T3Result<(AgyQuotaConfig, DevinQuotaConfig, OpencodeGoQuotaConfig)> {
    let agy = setup_fake_agy_fixture(&dir.0, Arc::new(AtomicU64::new(1_760_000_000_000)))?;
    let share = dir.0.join(".local/share");
    fs::create_dir_all(share.join("devin"))?;
    fs::create_dir_all(share.join("opencode"))?;
    fs::write(
        share.join("devin/credentials.toml"),
        r#"windsurf_api_key = "fixture""#,
    )?;
    fs::write(
        share.join("opencode/auth.json"),
        r#"{"opencode-go":{"key":"fixture"}}"#,
    )?;
    let mut d = DevinQuotaConfig::with_home_dir(&dir.0);
    d.check_t3_enabled = false;
    let mut o = OpencodeGoQuotaConfig::with_home_dir(&dir.0);
    o.check_t3_enabled = false;
    Ok((agy, d, o))
}

#[test]
fn agy_latch_failure_keeps_other_provider_quotas() -> T3Result<()> {
    let dir = TempDir::new("agy-latch-aggregate")?;
    let (cfg, d, o) = quota_configs(&dir)?;
    let agy = AgyQuotaReader::new(cfg, MockAgyCommandRunner::new());
    agy.latch_persist_failed.store(true, Ordering::Release);
    assert!(!agy.read_agy_quotas(AgyProbeOptions::default()).ok);
    let devin = MockHttpTransport::new();
    devin.push_json(
        200,
        &serde_json::json!({"userStatus":{"planStatus":{"weeklyQuotaRemainingPercent":60}}}),
    );
    let opencode = MockHttpTransport::new();
    opencode.push_json(200, &serde_json::json!({"weekly":{"percent":10}}));
    let agg = ExternalQuotaAggregator::new(
        "local",
        agy,
        DevinQuotaReader::new(d, devin),
        OpencodeGoQuotaReader::new(o, opencode),
    );
    for manual_agy_probe in [true, false] {
        let res = agg.read_external_quotas(&ExternalQuotaRequest {
            manual_agy_probe,
            ..Default::default()
        });
        assert!(res.ok, "manual_agy_probe={manual_agy_probe}: {res:?}");
        assert_eq!(res.providers.len(), 2);
        assert_eq!(res.providers[0].driver, "devin");
        assert_eq!(res.providers[1].driver, "opencode");
        assert_eq!(res.agy_latched, Some(true));
        assert_eq!(res.pending, None);
    }
    Ok(())
}

#[test]
fn short_leader_does_not_truncate_shared_quota_requests() -> T3Result<()> {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct TimedTransport(mpsc::Sender<Duration>);
    impl HttpTransport for TimedTransport {
        fn request(&self, req: &HttpRequest) -> T3Result<HttpResponse> {
            let latency = Duration::from_millis(120);
            let _ = self.0.send(req.timeout);
            thread::sleep(req.timeout.min(latency));
            if req.timeout < latency {
                return Err(T3Error::Other("request timed out".into()));
            }
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: br#"{"weekly":{"percent":10},"userStatus":{"planStatus":{"weeklyQuotaRemainingPercent":60}}}"#.to_vec(),
            })
        }
    }

    let dir = TempDir::new("short-leader")?;
    let (agy, d, o) = quota_configs(&dir)?;
    let (devin_limit, opencode_limit) = (d.timeout, o.timeout);
    let (devin_tx, devin_rx) = mpsc::channel();
    let (opencode_tx, opencode_rx) = mpsc::channel();
    let agg = ExternalQuotaAggregator::new(
        "local",
        AgyQuotaReader::new(agy, MockAgyCommandRunner::new()),
        DevinQuotaReader::new(d, TimedTransport(devin_tx)),
        OpencodeGoQuotaReader::new(o, TimedTransport(opencode_tx)),
    );
    thread::scope(|s| -> T3Result<()> {
        let leader = s.spawn(|| {
            let start = Instant::now();
            let result = agg.read_external_quotas(&ExternalQuotaRequest {
                timeout_ms: Some(30),
                ..Default::default()
            });
            (result, start.elapsed())
        });
        let devin_timeout = devin_rx
            .recv_timeout(Duration::from_secs(1))
            .map_err(|e| T3Error::Other(e.to_string()))?;
        thread::sleep(Duration::from_millis(10));
        let follower = agg.read_external_quotas(&ExternalQuotaRequest {
            timeout_ms: Some(2000),
            ..Default::default()
        });
        let (first, elapsed) = leader
            .join()
            .map_err(|_| T3Error::Other("leader panicked".into()))?;
        assert!(!first.ok);
        assert!(elapsed < Duration::from_millis(120));
        assert!(follower.ok);
        assert_eq!(follower.providers.len(), 2);
        assert_eq!(follower.providers[0].driver, "devin");
        assert_eq!(
            follower.providers[0].usage_limits.windows[0].used_percent,
            40.0
        );
        assert_eq!(follower.providers[1].driver, "opencode");
        assert_eq!(
            follower.providers[1].usage_limits.windows[0].used_percent,
            10.0
        );
        assert_eq!(devin_timeout, devin_limit);
        assert!(devin_rx.try_recv().is_err());
        assert_eq!(opencode_rx.try_iter().collect::<Vec<_>>(), [opencode_limit]);
        Ok(())
    })
}

#[test]
fn expired_provider_fails_the_aggregate_even_before_caller_deadline() -> T3Result<()> {
    let dir = TempDir::new("expired-provider")?;
    for expire_devin in [true, false] {
        let (agy, mut d, mut o) = quota_configs(&dir)?;
        let devin = MockHttpTransport::new();
        let opencode = MockHttpTransport::new();
        if expire_devin {
            d.timeout = std::time::Duration::ZERO;
            opencode.push_json(200, &serde_json::json!({"weekly":{"percent":10}}));
        } else {
            o.timeout = std::time::Duration::ZERO;
            devin.push_json(
                200,
                &serde_json::json!({"userStatus":{"planStatus":{"weeklyQuotaRemainingPercent":60}}}),
            );
        }
        let agg = ExternalQuotaAggregator::new(
            "local",
            AgyQuotaReader::new(agy, MockAgyCommandRunner::new()),
            DevinQuotaReader::new(d, devin),
            OpencodeGoQuotaReader::new(o, opencode),
        );
        let result = agg.read_external_quotas(&ExternalQuotaRequest {
            timeout_ms: Some(2000),
            ..Default::default()
        });
        assert!(!result.ok);
        assert_eq!(result.providers.len(), 1);
    }
    Ok(())
}

#[test]
fn ordinary_quota_parallel_singleflight_with_independent_deadlines() -> T3Result<()> {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[derive(Clone)]
    struct SlowTransport {
        starts: mpsc::Sender<Duration>,
        calls: Arc<AtomicU64>,
    }
    impl HttpTransport for SlowTransport {
        fn request(&self, req: &HttpRequest) -> T3Result<HttpResponse> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let _ = self.starts.send(req.timeout);
            thread::sleep(Duration::from_millis(250));
            Ok(HttpResponse{status:200,headers:vec![],body:br#"{"weekly":{"percent":10},"userStatus":{"planStatus":{"weeklyQuotaRemainingPercent":60}}}"#.to_vec()})
        }
    }

    let dir = TempDir::new("parallel")?;
    let (agy, mut d, mut o) = quota_configs(&dir)?;
    // This fixture checks parallelism with a 900 ms upper bound on each request.
    d.timeout = Duration::from_millis(900);
    o.timeout = Duration::from_millis(900);
    let calls = Arc::new(AtomicU64::new(0));
    let (tx, rx) = mpsc::channel();
    let http = SlowTransport {
        calls: Arc::clone(&calls),
        starts: tx,
    };
    let agg = ExternalQuotaAggregator::new(
        "local",
        AgyQuotaReader::new(agy, MockAgyCommandRunner::new()),
        DevinQuotaReader::new(d, http.clone()),
        OpencodeGoQuotaReader::new(o, http),
    );
    let req = ExternalQuotaRequest {
        timeout_ms: Some(900),
        ..Default::default()
    };
    let refreshed = Arc::new(AtomicU64::new(0));
    let observe = || {
        let count = Arc::clone(&refreshed);
        agg.read_external_quotas_with_refresh(
            &req,
            Arc::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
            }),
        )
    };
    thread::scope(|s| -> T3Result<()> {
        let start = Instant::now();
        let first = s.spawn(observe);
        for _ in 0..2 {
            let timeout = rx
                .recv_timeout(Duration::from_secs(1))
                .map_err(|e| T3Error::Other(e.to_string()))?;
            assert!(timeout <= Duration::from_millis(900) && !timeout.is_zero());
        }
        let short = Instant::now();
        let expired = agg.read_external_quotas(&ExternalQuotaRequest {
            timeout_ms: Some(20),
            ..Default::default()
        });
        assert!(!expired.ok);
        assert!(short.elapsed() < Duration::from_millis(180));
        let joined = observe();
        assert!(joined.ok);
        assert_eq!(joined.providers.len(), 2);
        assert_eq!(first.join().ok(), Some(joined));
        assert!(
            start.elapsed() < Duration::from_millis(460),
            "serialized providers"
        );
        Ok(())
    })?;
    assert!(observe().ok);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(refreshed.load(Ordering::Relaxed), 1);

    // The first caller also has a bounded wait, even if the transport ignores
    // its timeout. A later caller can still join that forced refresh.
    let forced = ExternalQuotaRequest {
        force: true,
        timeout_ms: Some(80),
        ..Default::default()
    };
    let start = Instant::now();
    assert!(!agg.read_external_quotas(&forced).ok);
    assert!(start.elapsed() < Duration::from_millis(220));
    let late = agg.read_external_quotas(&ExternalQuotaRequest {
        timeout_ms: Some(1000),
        ..forced
    });
    assert!(late.ok);
    assert_eq!(late.providers.len(), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    Ok(())
}
