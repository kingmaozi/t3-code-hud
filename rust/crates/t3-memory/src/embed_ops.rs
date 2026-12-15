//! Safe embedding operational RPC handlers (`embed:status`, `embed:test`, `embed:trim`,
//! `embed:switch`) enforcing:
//! 1. `embed:test` uses ONLY a fixed non-sensitive probe string against an already-running
//!    loopback embedding service — never writes memory, never downloads/switches models,
//!    never starts or restarts services.
//! 2. `embed:trim` sends a cache-release request (`POST /trim`) to an already-running
//!    loopback service and safely degrades when offline.
//! 3. `embed:switch` strictly validates loopback addresses and model whitelist / safe IDs,
//!    atomically persists selection to `<hub_dir>/embed-config.json` (`0600`), and returns
//!    structured status without spawning uncontrolled background processes.

use crate::embed_client::{EmbedProvider, parse_loopback_url};
use crate::embed_presets::{
    EMBED_TEST_PROBE_TEXT, EmbedPersistedConfig, FTS_MODEL_ID, ValidatedModelId,
    port_from_embed_url, read_embed_config, validate_embed_model_id, write_embed_config_checked,
};
use crate::time::now_iso;
use serde_json::{Map, Value, json};
use std::io;
use std::path::Path;
use std::time::Instant;
use t3_core::T3Error;

const MAX_EMBED_VECTOR_DIM: usize = 65_536;

fn pick_f64(obj: &Map<String, Value>, camel: &str, snake: &str) -> Option<f64> {
    obj.get(camel)
        .or_else(|| obj.get(snake))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
}

fn pick_u64(obj: &Map<String, Value>, camel: &str, snake: &str) -> Option<u64> {
    obj.get(camel)
        .or_else(|| obj.get(snake))
        .and_then(Value::as_u64)
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn extract_health_metrics(val: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(obj) = val.as_object() else {
        return out;
    };
    for (camel, snake) in [
        ("activeMb", "active_mb"),
        ("rssMb", "rss_mb"),
        ("baseActiveMb", "base_active_mb"),
        ("ceilingMb", "ceiling_mb"),
        ("cacheMb", "cache_mb"),
        ("cacheLimitMb", "cache_limit_mb"),
    ] {
        if let Some(v) = pick_f64(obj, camel, snake) {
            out.insert(camel.to_owned(), Value::from(round1(v)));
        }
    }
    if let Some(v) = pick_u64(obj, "autoTrimmedCount", "auto_trimmed_count") {
        out.insert("autoTrimmedCount".to_owned(), Value::from(v));
    }
    out
}

/// Builds the enriched `embed:status` response while preserving all legacy fields
/// (`ok`, `ready`, `url`, `modelId`, `dim`).
#[must_use]
pub fn build_embed_status(provider: &dyn EmbedProvider, hub_dir: &Path, embed_url: &str) -> Value {
    let home = hub_dir
        .parent()
        .filter(|p| p.file_name().is_some_and(|name| name == ".t3"))
        .and_then(Path::parent);
    build_embed_status_for_home(provider, hub_dir, home.unwrap_or(hub_dir), embed_url)
}

/// Build status with the daemon's explicit home even when the hub directory is overridden.
pub fn build_embed_status_for_home(
    provider: &dyn EmbedProvider,
    hub_dir: &Path,
    home: &Path,
    embed_url: &str,
) -> Value {
    let (hardware, presets) = crate::embed_presets::preset_status(home);
    let cfg = read_embed_config(hub_dir);
    let raw_health = provider.probe_health_raw().ok();
    let health = provider.health();
    let running = health.is_some();
    let live_model = health
        .as_ref()
        .and_then(|h| h.model_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let dim = health.as_ref().and_then(|h| h.dim);
    let mode = if running && live_model.is_some() {
        "mlx".to_owned()
    } else if cfg.mode.trim().is_empty() {
        "fts5".to_owned()
    } else {
        cfg.mode.clone()
    };
    let configured_model = if cfg.model_id.trim().is_empty() {
        None
    } else {
        Some(cfg.model_id.clone())
    };
    let active_model = live_model.clone().or_else(|| configured_model.clone());
    let port = port_from_embed_url(embed_url, &cfg);
    let effective_url = cfg.url.as_deref().unwrap_or(embed_url);

    let mut resp = json!({
        "ok": true,
        "ready": running,
        "running": running,
        "mode": mode,
        "url": effective_url,
        "port": port,
        "modelId": live_model,
        "activeModelId": active_model,
        "configuredModelId": configured_model,
        "customModelId": cfg.custom_model_id,
        "useMirror": cfg.use_mirror,
        "dim": dim,
        "presets": presets,
        "hardware": hardware,
        "switching": running && cfg.mode == "mlx" && live_model.is_some() && configured_model.is_some() && live_model != configured_model,
        "downloadJob": Value::Null,
    });

    if let Some(ref h) = raw_health
        && let Some(obj) = resp.as_object_mut()
    {
        for (k, v) in extract_health_metrics(h) {
            obj.insert(k, v);
        }
    }
    resp
}

fn test_failure(code: &str, model_id: Option<String>, started: Instant) -> Value {
    let message = match code {
        "fts_unavailable" => "当前为全文搜索模式，且本机没有运行中的向量服务。",
        "service_unavailable" => "本机向量服务不可用或尚未就绪。",
        "invalid_response" => "向量服务返回了无效结果。",
        "model_changed" => "测试期间向量模型发生变化，请重试。",
        "timeout" => "向量连通性测试超时。",
        _ => "向量模型测试失败。",
    };
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    json!({
        "ok": false,
        "modelId": model_id,
        "dimensions": Value::Null,
        "latencyMs": latency_ms,
        "error": code,
        "message": message,
    })
}

/// Executes `embed:test`: a strictly read-only probe using [`EMBED_TEST_PROBE_TEXT`]
/// against the already-running local embedding service.
#[must_use]
pub fn run_embed_test(provider: &dyn EmbedProvider, hub_dir: &Path) -> Value {
    let started = Instant::now();
    let cfg = read_embed_config(hub_dir);
    let fts_mode = matches!(cfg.mode.as_str(), "fts5" | "fts5-only")
        || matches!(cfg.model_id.as_str(), FTS_MODEL_ID | "fts5-only");

    let health_val = match provider.probe_health_raw() {
        Ok(v) => v,
        Err(_) => {
            return test_failure(
                if fts_mode {
                    "fts_unavailable"
                } else {
                    "service_unavailable"
                },
                None,
                started,
            );
        }
    };

    let Some(h_obj) = health_val.as_object() else {
        return test_failure("invalid_response", None, started);
    };
    let health_ok = h_obj.get("ok").and_then(Value::as_bool) == Some(true)
        || h_obj.get("status").and_then(Value::as_str) == Some("ok")
        || h_obj
            .get("modelId")
            .or_else(|| h_obj.get("model_id"))
            .and_then(Value::as_str)
            .is_some();
    if !health_ok {
        return test_failure(
            if fts_mode {
                "fts_unavailable"
            } else {
                "service_unavailable"
            },
            None,
            started,
        );
    }

    let Some(live_model) = h_obj
        .get("modelId")
        .or_else(|| h_obj.get("model_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != FTS_MODEL_ID)
        .map(str::to_owned)
    else {
        return test_failure("invalid_response", None, started);
    };

    let served_name = h_obj
        .get("servedName")
        .or_else(|| h_obj.get("served_name"))
        .or_else(|| h_obj.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let expected_dim = h_obj
        .get("dim")
        .or_else(|| h_obj.get("dimension"))
        .or_else(|| h_obj.get("native_dim"))
        .and_then(Value::as_u64)
        .and_then(|d| usize::try_from(d).ok())
        .filter(|&d| d > 0);

    let probe_input = [EMBED_TEST_PROBE_TEXT.to_owned()];
    let batch = match provider.embed(&probe_input, Some("query")) {
        Ok(b) => b,
        Err(T3Error::Io(ref err)) if err.kind() == io::ErrorKind::TimedOut => {
            return test_failure("timeout", Some(live_model), started);
        }
        Err(_) => return test_failure("service_unavailable", Some(live_model), started),
    };

    if let Some(ref served) = served_name
        && let Some(ref echoed) = batch.model_id
        && echoed != served
        && echoed != &live_model
    {
        return test_failure("model_changed", Some(live_model), started);
    }

    if batch.vectors.len() != 1 {
        return test_failure("invalid_response", Some(live_model), started);
    }
    let vec = &batch.vectors[0];
    let has_nonzero = vec.iter().any(|&x| x != 0.0);
    let all_finite = vec.iter().all(|x| x.is_finite());
    if vec.is_empty()
        || vec.len() > MAX_EMBED_VECTOR_DIM
        || !all_finite
        || !has_nonzero
        || expected_dim.is_some_and(|d| vec.len() != d)
    {
        return test_failure("invalid_response", Some(live_model), started);
    }

    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    json!({
        "ok": true,
        "modelId": live_model,
        "dimensions": vec.len(),
        "latencyMs": latency_ms,
    })
}

/// Executes `embed:trim`: sends `POST /trim` to the already-running local embedding
/// service, reporting before/after memory metrics or safely failing closed offline.
#[must_use]
pub fn run_embed_trim(provider: &dyn EmbedProvider) -> Value {
    let before_health = provider.probe_health_raw().ok();
    let trim_res = match provider.trim_cache() {
        Ok(res) => res,
        Err(err) => {
            return json!({
                "ok": false,
                "error": err.to_string(),
            });
        }
    };
    let after_health = provider.probe_health_raw().ok();

    let before = trim_res
        .get("before")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| {
            before_health
                .as_ref()
                .map_or_else(|| json!({}), |h| Value::Object(extract_health_metrics(h)))
        });
    let after = trim_res
        .get("after")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| {
            after_health
                .as_ref()
                .map_or_else(|| json!({}), |h| Value::Object(extract_health_metrics(h)))
        });

    let read_metric = |primary: &Value, fallback: Option<&Value>, camel: &str, snake: &str| {
        primary
            .as_object()
            .and_then(|o| pick_f64(o, camel, snake))
            .or_else(|| {
                fallback
                    .and_then(Value::as_object)
                    .and_then(|o| pick_f64(o, camel, snake))
            })
    };

    let freed_cache_mb = match (
        read_metric(&before, before_health.as_ref(), "cacheMb", "cache_mb"),
        read_metric(&after, after_health.as_ref(), "cacheMb", "cache_mb"),
    ) {
        (Some(b), Some(a)) => Value::from(round1(b - a)),
        _ => Value::Null,
    };
    let freed_active_mb = match (
        read_metric(&before, before_health.as_ref(), "activeMb", "active_mb"),
        read_metric(&after, after_health.as_ref(), "activeMb", "active_mb"),
    ) {
        (Some(b), Some(a)) => Value::from(round1(b - a)),
        _ => Value::Null,
    };

    let mut out = json!({
        "ok": true,
        "before": before,
        "after": after,
        "freedCacheMb": freed_cache_mb,
        "freedActiveMb": freed_active_mb,
        "raw": trim_res,
    });
    if let Some(ref ah) = after_health
        && let Some(obj) = out.as_object_mut()
    {
        for (k, v) in extract_health_metrics(ah) {
            obj.entry(k).or_insert(v);
        }
    }
    out
}

/// Executes `embed:switch`: validates loopback address/port and model whitelist,
/// atomically persists configuration to `<hub_dir>/embed-config.json`, attempts
/// in-process hot-switch only against an already-running loopback service, and
/// returns structured status when the service is offline or restricted.
#[must_use]
pub fn run_embed_switch(
    provider: &dyn EmbedProvider,
    hub_dir: &Path,
    home_dir: &Path,
    embed_url: &str,
    payload: &Value,
) -> Value {
    run_embed_switch_with_fts(provider, hub_dir, home_dir, embed_url, payload, || Ok(()))
}

/// The host may supply a checked launchd transition, invoked only for validated
/// keyword-only requests and before committing a new model selection.
pub fn run_embed_switch_with_fts(
    provider: &dyn EmbedProvider,
    hub_dir: &Path,
    home_dir: &Path,
    embed_url: &str,
    payload: &Value,
    stop_fts_agent: impl FnOnce() -> t3_core::T3Result<()>,
) -> Value {
    let Some(obj) = payload.as_object() else {
        return json!({
            "ok": false,
            "code": "INVALID_PARAMS",
            "error": "embed:switch payload must be a JSON object",
        });
    };

    let explicit_url = obj
        .get("embedUrl")
        .or_else(|| obj.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let validated_url = if let Some(raw_url) = explicit_url {
        match parse_loopback_url(raw_url) {
            Ok(ep) => Some((raw_url.to_owned(), ep.socket_addr.port())),
            Err(err) => {
                return json!({
                    "ok": false,
                    "code": "INVALID_EMBED_URL",
                    "error": err.to_string(),
                });
            }
        }
    } else {
        None
    };

    let explicit_port = if let Some(p_val) = obj.get("port")
        && !p_val.is_null()
    {
        match p_val
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|&p| p > 0)
        {
            Some(p) => Some(p),
            None => {
                return json!({
                    "ok": false,
                    "code": "INVALID_PARAMS",
                    "error": "port must be an integer between 1 and 65535",
                });
            }
        }
    } else {
        None
    };

    let raw_mode = obj
        .get("mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_model = obj
        .get("modelId")
        .or_else(|| obj.get("customModelId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let use_mirror = obj
        .get("useMirror")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Some(m) = raw_mode
        && !matches!(
            m,
            "mlx" | "local" | "fts" | "fts5" | "fts5-only" | "keyword"
        )
    {
        return json!({
            "ok": false,
            "code": "INVALID_PARAMS",
            "error": format!("unsupported embed mode: {m}"),
        });
    }

    let is_fts_request = raw_mode
        .is_some_and(|m| matches!(m, "fts" | "fts5" | "fts5-only" | "keyword"))
        || raw_model.is_some_and(|m| matches!(m, FTS_MODEL_ID | "fts" | "fts5-only" | "keyword"));

    let validated_model = if is_fts_request {
        ValidatedModelId::Fts5
    } else {
        let Some(model_raw) = raw_model else {
            return json!({
                "ok": false,
                "code": "INVALID_MODEL_ID",
                "error": "modelId required",
            });
        };
        match validate_embed_model_id(model_raw, home_dir) {
            Ok(v) => v,
            Err(err) => {
                return json!({
                    "ok": false,
                    "code": "INVALID_MODEL_ID",
                    "error": err,
                });
            }
        }
    };

    let existing_cfg = read_embed_config(hub_dir);
    let effective_port = explicit_port
        .or_else(|| validated_url.as_ref().map(|(_, p)| *p))
        .unwrap_or_else(|| port_from_embed_url(embed_url, &existing_cfg));
    let persisted_url = validated_url.map(|(u, _)| u).or(existing_cfg.url);

    let effective_id = validated_model.as_str().to_owned();
    let custom_model_id = if validated_model.is_preset() {
        None
    } else {
        Some(effective_id.clone())
    };
    let next_mode = if matches!(validated_model, ValidatedModelId::Fts5) {
        "fts5"
    } else {
        "mlx"
    };

    let next_cfg = EmbedPersistedConfig {
        mode: next_mode.to_owned(),
        model_id: effective_id.clone(),
        custom_model_id,
        use_mirror,
        url: persisted_url,
        port: explicit_port.or(existing_cfg.port),
        updated_at: Some(now_iso()),
    };

    let mut bootout_failed = false;
    let persist = write_embed_config_checked(hub_dir, &next_cfg, || {
        if next_mode == "fts5" {
            stop_fts_agent().inspect_err(|_| bootout_failed = true)?;
        }
        Ok(())
    });
    if let Err(err) = persist {
        return json!({
            "ok": false,
            "code": if bootout_failed { "EMBED_BOOTOUT_FAILED" } else { "PERSIST_FAILED" },
            "error": err.to_string(),
        });
    }

    if matches!(validated_model, ValidatedModelId::Fts5) {
        return json!({
            "ok": true,
            "mode": "fts5",
            "activeModelId": FTS_MODEL_ID,
            "configuredModelId": FTS_MODEL_ID,
            "running": false,
            "switched": true,
            "persisted": true,
            "rssMb": 0,
            "port": effective_port,
        });
    }

    if let Some(health) = provider.health()
        && health.model_id.as_deref() == Some(effective_id.as_str())
    {
        return json!({
            "ok": true,
            "mode": "mlx",
            "activeModelId": effective_id,
            "configuredModelId": effective_id,
            "running": true,
            "switched": false,
            "alreadyReady": true,
            "persisted": true,
            "port": effective_port,
        });
    }

    match provider.hot_switch_model(&effective_id, use_mirror) {
        Ok(res) if res.get("ok").and_then(Value::as_bool) == Some(true) => json!({
            "ok": true,
            "mode": "mlx",
            "activeModelId": effective_id,
            "configuredModelId": effective_id,
            "running": true,
            "switched": true,
            "persisted": true,
            "port": effective_port,
        }),
        Ok(res) => json!({
            "ok": true,
            "mode": "mlx",
            "activeModelId": effective_id,
            "configuredModelId": effective_id,
            "running": false,
            "switched": false,
            "persisted": true,
            "serviceStatus": "restricted",
            "restartRequired": true,
            "port": effective_port,
            "message": res
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("model selection persisted; running service did not apply hot switch"),
        }),
        Err(err) => json!({
            "ok": true,
            "mode": "mlx",
            "activeModelId": effective_id,
            "configuredModelId": effective_id,
            "running": false,
            "switched": false,
            "persisted": true,
            "serviceStatus": "unavailable",
            "restartRequired": true,
            "port": effective_port,
            "message": format!("model selection persisted; local embedding service unavailable ({err})"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed_client::{EmbedBatch, EmbedHealth, NoopEmbedProvider};
    use crate::embed_presets::{EMBED_CONFIG_FILENAME, write_embed_config};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_core::T3Result;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("t3-embed-ops-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct MockEmbedOpsProvider {
        model_id: String,
        dim: usize,
        seen_texts: Mutex<Vec<String>>,
        allow_trim: bool,
        allow_switch: bool,
    }

    impl EmbedProvider for MockEmbedOpsProvider {
        fn embed(&self, texts: &[String], _input_type: Option<&str>) -> T3Result<EmbedBatch> {
            if let Ok(mut guard) = self.seen_texts.lock() {
                guard.extend(texts.iter().cloned());
            }
            let mut vec = vec![0.0_f32; self.dim];
            if let Some(first) = vec.first_mut() {
                *first = 1.0;
            }
            Ok(EmbedBatch {
                vectors: vec![vec; texts.len()],
                model_id: Some(self.model_id.clone()),
            })
        }

        fn health(&self) -> Option<EmbedHealth> {
            Some(EmbedHealth {
                model_id: Some(self.model_id.clone()),
                dim: Some(self.dim),
            })
        }

        fn probe_health_raw(&self) -> T3Result<Value> {
            Ok(json!({
                "ok": true,
                "modelId": self.model_id,
                "dim": self.dim,
                "cacheMb": 120.0,
                "activeMb": 480.0,
                "baseActiveMb": 400.0,
                "ceilingMb": 1000.0,
                "cacheLimitMb": 256.0,
                "autoTrimmedCount": 1,
            }))
        }

        fn trim_cache(&self) -> T3Result<Value> {
            if !self.allow_trim {
                return Err(T3Error::Other("trim_unavailable".to_owned()));
            }
            Ok(json!({
                "ok": true,
                "before": { "cacheMb": 120.0, "activeMb": 480.0 },
                "after": { "cacheMb": 20.0, "activeMb": 450.0 },
            }))
        }

        fn hot_switch_model(&self, model_id: &str, _use_mirror: bool) -> T3Result<Value> {
            if !self.allow_switch {
                return Err(T3Error::Other("service_unavailable".to_owned()));
            }
            Ok(json!({ "ok": true, "modelId": model_id }))
        }
    }

    #[test]
    fn embed_status_preserves_unknown_config_and_reports_switch_in_progress() -> T3Result<()> {
        let dir = TestDir::new("status")?;
        let file = dir.0.join(EMBED_CONFIG_FILENAME);
        fs::write(&file, r#"{"maxMemoryMb":1000,"future":{"key":true}}"#)?;
        let mock = MockEmbedOpsProvider {
            model_id: "old/model".into(),
            dim: 4,
            seen_texts: Mutex::new(Vec::new()),
            allow_trim: false,
            allow_switch: false,
        };
        let res = run_embed_switch(
            &mock,
            &dir.0,
            &dir.0,
            "offline",
            &json!({"modelId":"new/model"}),
        );
        assert_eq!(res["persisted"], true);
        let cfg: Value = serde_json::from_slice(&fs::read(&file)?)
            .map_err(|e| T3Error::Protocol(e.to_string()))?;
        assert_eq!(cfg["maxMemoryMb"], 1000);
        assert_eq!(cfg["future"]["key"], true);
        let status = build_embed_status(&mock, &dir.0, "offline");
        assert_eq!(status["switching"], true);
        assert!(status.get("downloadJob").is_some_and(Value::is_null));
        assert!(status["hardware"]["totalRamGb"].is_number());
        assert!(status["presets"][0]["recommendBadge"].is_string());
        fs::write(&file, "malformed")?;
        assert!(write_embed_config(&dir.0, &EmbedPersistedConfig::default()).is_err());
        assert_eq!(fs::read_to_string(file)?, "malformed");
        Ok(())
    }

    #[test]
    fn embed_test_uses_fixed_non_sensitive_probe_and_fails_cleanly_offline() -> T3Result<()> {
        let dir = TestDir::new("test")?;
        let hub = dir.0.join("hub");
        fs::create_dir_all(&hub)?;

        let offline = run_embed_test(&NoopEmbedProvider, &hub);
        assert_eq!(offline["ok"], false);
        assert_eq!(offline["error"], "fts_unavailable");
        assert!(!hub.join(EMBED_CONFIG_FILENAME).exists());

        let mock = MockEmbedOpsProvider {
            model_id: "mlx-community/Octen-Embedding-4B-MLX-4bit".to_owned(),
            dim: 2560,
            seen_texts: Mutex::new(Vec::new()),
            allow_trim: true,
            allow_switch: true,
        };
        let ok = run_embed_test(&mock, &hub);
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["modelId"], "mlx-community/Octen-Embedding-4B-MLX-4bit");
        assert_eq!(ok["dimensions"], 2560);
        let seen = mock
            .seen_texts
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        assert_eq!(seen, vec![EMBED_TEST_PROBE_TEXT.to_owned()]);
        Ok(())
    }

    #[test]
    fn embed_trim_reports_freed_memory_or_unavailable() {
        assert_eq!(run_embed_trim(&NoopEmbedProvider)["ok"], false);
        let mock = MockEmbedOpsProvider {
            model_id: "mlx-community/Qwen3-Embedding-0.6B-8bit".to_owned(),
            dim: 1024,
            seen_texts: Mutex::new(Vec::new()),
            allow_trim: true,
            allow_switch: false,
        };
        let ok = run_embed_trim(&mock);
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["freedCacheMb"], 100.0);
        assert_eq!(ok["freedActiveMb"], 30.0);
    }

    #[test]
    fn embed_switch_validates_loopback_and_model_whitelist_and_persists() -> T3Result<()> {
        let dir = TestDir::new("switch")?;
        let hub = dir.0.join("hub");
        fs::create_dir_all(&hub)?;

        let bad_url = run_embed_switch(
            &NoopEmbedProvider,
            &hub,
            &dir.0,
            "offline",
            &json!({
                "mode": "mlx",
                "modelId": "mlx-community/Octen-Embedding-4B-MLX-4bit",
                "embedUrl": "http://169.254.169.254/latest/meta-data"
            }),
        );
        assert_eq!(bad_url["ok"], false);
        assert_eq!(bad_url["code"], "INVALID_EMBED_URL");
        assert!(!hub.join(EMBED_CONFIG_FILENAME).exists());

        let bad_model = run_embed_switch(
            &NoopEmbedProvider,
            &hub,
            &dir.0,
            "offline",
            &json!({ "mode": "mlx", "modelId": "../etc/passwd" }),
        );
        assert_eq!(bad_model["ok"], false);
        assert_eq!(bad_model["code"], "INVALID_MODEL_ID");
        assert!(!hub.join(EMBED_CONFIG_FILENAME).exists());

        let switched_offline = run_embed_switch(
            &NoopEmbedProvider,
            &hub,
            &dir.0,
            "http://127.0.0.1:8001/v1/embeddings",
            &json!({
                "mode": "mlx",
                "modelId": "mlx-community/Octen-Embedding-4B-MLX-4bit",
                "useMirror": true
            }),
        );
        assert_eq!(switched_offline["ok"], true);
        assert_eq!(switched_offline["persisted"], true);
        assert_eq!(switched_offline["switched"], false);
        assert_eq!(switched_offline["serviceStatus"], "unavailable");
        assert_eq!(switched_offline["restartRequired"], true);
        assert_eq!(
            read_embed_config(&hub).model_id,
            "mlx-community/Octen-Embedding-4B-MLX-4bit"
        );

        let fts = run_embed_switch(
            &NoopEmbedProvider,
            &hub,
            &dir.0,
            "offline",
            &json!({ "mode": "fts5", "modelId": "fts5-zero-ram" }),
        );
        assert_eq!(fts["ok"], true);
        assert_eq!(fts["mode"], "fts5");
        assert_eq!(read_embed_config(&hub).mode, "fts5");
        Ok(())
    }
}

#[cfg(test)]
mod installation_tests {
    #[test]
    fn uninstall_targets_guardian_and_owned_binaries_without_host_actions() -> std::io::Result<()> {
        // No PATH, host environment or external commands. Both removals and launchd
        // calls are intercepted by shell functions and reported as text only.
        let script = include_str!("../../../../uninstall.sh");
        let output = std::process::Command::new("/bin/bash")
            .env_clear()
            .env("HOME", "/test-home")
            .env("PATH", "/nonexistent")
            .args(["--noprofile", "--norc", "-c"])
            .arg(format!(
                r#"
id() {{ echo 501; }}
launchctl() {{ echo "launchctl $*"; }}
rm() {{ echo "rm $*"; }}
{script}
"#
            ))
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let calls = String::from_utf8_lossy(&output.stdout);
        assert!(calls.contains("launchctl bootout gui/501/com.t3hud.guardian"));
        assert!(calls.contains("/test-home/Library/LaunchAgents/com.t3hud.guardian.plist"));
        for name in ["t3-hub", "t3-memory-setup", "memory-setup.mjs"] {
            assert!(calls.contains(&format!("/test-home/.t3/bin/{name}")));
        }
        assert!(!calls.contains("/test-home/.t3/hub/memory"));
        let example = include_str!("../../../../src/embed-server.py")
            .lines()
            .nth(3)
            .unwrap_or_default();
        assert!(example.contains("~/.t3/") && !example.contains("/Users/"));
        Ok(())
    }
}
