//! End-to-end supervisor integration tests using pure Rust mock LLM, comfy-router, and worker subprocess.
#![allow(clippy::unwrap_used)]

use std::{
    collections::BTreeMap,
    io::{BufRead as _, Write as _},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{Path as UrlPath, Query, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use voice_desk_miotts::{
    audio::{CODEC_SAMPLE_RATE, encode_wav_pcm16},
    config::{LeaseConfig, LlmDefaults, SupervisorConfig},
    http,
    lease::RouterLeaseClient,
    llm::LlmClient,
    presets::{EMBEDDING_DIM, save_custom_preset},
    runtime::MioSupervisor,
    worker::{WorkerManager, encode_f32_le_b64},
};

// ---------------------------------------------------------------------------
// Pure Rust mock worker subprocess (invoked via self re-exec with `__mock_worker`)
// ---------------------------------------------------------------------------

fn run_mock_worker(mode: &str) {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    let mut counter_file_calls = 0usize;

    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(&line).unwrap_or_else(|_| json!({}));
        let cmd = req["cmd"].as_str().unwrap_or("");
        counter_file_calls += 1;

        match cmd {
            "ping" => {
                let _ = writeln!(
                    stdout,
                    "{}",
                    json!({"ok": true, "sample_rate": CODEC_SAMPLE_RATE})
                );
                let _ = stdout.flush();
            }
            "decode" => {
                if mode == "slow_decode" {
                    std::thread::sleep(Duration::from_millis(160));
                }
                if mode == "crash_on_decode" {
                    std::process::exit(42);
                }
                if mode == "oom_on_decode" {
                    let _ = writeln!(
                        stdout,
                        "{}",
                        json!({"ok": false, "error_kind": "oom", "error": "CUDA out of memory"})
                    );
                    let _ = stdout.flush();
                    std::process::exit(1);
                }
                let tokens_len = req["tokens"].as_array().map_or(1, Vec::len).max(1);
                // Produce 441 samples per token (~10ms/token) so audio_sec is deterministic.
                let pcm: Vec<f32> = (0..(tokens_len * 441))
                    .map(|i| {
                        #[allow(clippy::cast_precision_loss)]
                        let x = (i as f32) * 0.05;
                        x.sin() * 0.25
                    })
                    .collect();
                let _ = writeln!(
                    stdout,
                    "{}",
                    json!({
                        "ok": true,
                        "sample_rate": CODEC_SAMPLE_RATE,
                        "pcm_f32_b64": encode_f32_le_b64(&pcm),
                    })
                );
                let _ = stdout.flush();
                if mode == "exit_after_first" && counter_file_calls == 1 {
                    std::process::exit(0);
                }
            }
            "encode_speaker" => {
                let emb: Vec<f32> = (0..EMBEDDING_DIM)
                    .map(|i| {
                        #[allow(clippy::cast_precision_loss)]
                        let v = (i as f32) * 0.01;
                        v
                    })
                    .collect();
                let _ = writeln!(stdout, "{}", json!({"ok": true, "embedding": emb}));
                let _ = stdout.flush();
            }
            "shutdown" => {
                if mode == "hang_on_shutdown" {
                    std::thread::sleep(Duration::from_secs(30));
                }
                let _ = writeln!(stdout, "{}", json!({"ok": true}));
                let _ = stdout.flush();
                break;
            }
            _ => {
                let _ = writeln!(
                    stdout,
                    "{}",
                    json!({"ok": false, "error_kind": "bad_input", "error": "unknown cmd"})
                );
                let _ = stdout.flush();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Pure Rust mock llama-server and mock comfy-router
// ---------------------------------------------------------------------------

struct MockLlmState {
    loaded_models: Mutex<Vec<String>>,
    unload_calls: Mutex<Vec<String>>,
    last_chat_body: Mutex<Option<Value>>,
    chat_reply: Mutex<String>,
}

struct MockLlm {
    url: String,
    state: Arc<MockLlmState>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl MockLlm {
    async fn start() -> Self {
        let state = Arc::new(MockLlmState {
            loaded_models: Mutex::new(vec![
                "MioTTS-0.1B-BF16.gguf".into(),
                "MioTTS-0.4B-BF16.gguf".into(),
                "MioTTS-0.6B-BF16.gguf".into(),
                "MioTTS-1.2B-BF16.gguf".into(),
                "MioTTS-1.7B-Q8_0.gguf".into(),
                "MioTTS-2.6B-Q8_0.gguf".into(),
            ]),
            unload_calls: Mutex::new(Vec::new()),
            last_chat_body: Mutex::new(None),
            chat_reply: Mutex::new("<|s_10|><|s_20|><|s_30|><|s_40|>".into()),
        });
        let app = Router::new()
            .route(
                "/models",
                get(|State(st): State<Arc<MockLlmState>>| async move {
                    let data: Vec<Value> = st
                        .loaded_models
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|id| json!({"id": id, "status": {"value": "loaded"}}))
                        .collect();
                    Json(json!({"data": data}))
                }),
            )
            .route(
                "/v1/chat/completions",
                post(
                    |State(st): State<Arc<MockLlmState>>, Json(body): Json<Value>| async move {
                        *st.last_chat_body.lock().unwrap() = Some(body);
                        let content = st.chat_reply.lock().unwrap().clone();
                        Json(json!({
                            "choices": [{"message": {"role": "assistant", "content": content}}]
                        }))
                    },
                ),
            )
            .route(
                "/models/unload",
                post(
                    |State(st): State<Arc<MockLlmState>>, Json(body): Json<Value>| async move {
                        if let Some(model) = body["model"].as_str() {
                            st.unload_calls.lock().unwrap().push(model.to_owned());
                        }
                        Json(json!({"ok": true}))
                    },
                ),
            )
            .with_state(Arc::clone(&state));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Self {
            url: format!("http://127.0.0.1:{port}/v1"),
            state,
            shutdown: Some(tx),
        }
    }
}

impl Drop for MockLlm {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

struct MockRouterState {
    acquires: Mutex<Vec<Value>>,
    renews: AtomicUsize,
    releases: Mutex<Vec<(String, bool)>>,
    deny: AtomicBool,
}

struct MockRouter {
    url: String,
    state: Arc<MockRouterState>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl MockRouter {
    async fn start() -> Self {
        let state = Arc::new(MockRouterState {
            acquires: Mutex::new(Vec::new()),
            renews: AtomicUsize::new(0),
            releases: Mutex::new(Vec::new()),
            deny: AtomicBool::new(false),
        });
        let app = Router::new()
            .route(
                "/api/lease",
                post(
                    |State(st): State<Arc<MockRouterState>>, Json(body): Json<Value>| async move {
                        if st.deny.load(Ordering::SeqCst) {
                            return (
                                StatusCode::SERVICE_UNAVAILABLE,
                                Json(json!({"error": "busy"})),
                            );
                        }
                        let mut acq = st.acquires.lock().unwrap();
                        let id = format!("lease-{}", acq.len() + 1);
                        acq.push(body);
                        (StatusCode::OK, Json(json!({"id": id})))
                    },
                ),
            )
            .route(
                "/api/lease/{id}/renew",
                post(|State(st): State<Arc<MockRouterState>>| async move {
                    st.renews.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"ok": true}))
                }),
            )
            .route(
                "/api/lease/{id}",
                delete(
                    |State(st): State<Arc<MockRouterState>>,
                     UrlPath(id): UrlPath<String>,
                     Query(q): Query<BTreeMap<String, String>>| async move {
                        let freed = q.get("freed").is_some_and(|v| v == "true");
                        st.releases.lock().unwrap().push((id, freed));
                        Json(json!({"ok": true}))
                    },
                ),
            )
            .with_state(Arc::clone(&state));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Self {
            url: format!("http://127.0.0.1:{port}"),
            state,
            shutdown: Some(tx),
        }
    }
}

impl Drop for MockRouter {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn write_builtin_preset(dir: &Path, id: &str) {
    let emb: Vec<f32> = (0..EMBEDDING_DIM).map(|_| 0.1).collect();
    let payload = voice_desk_miotts::presets::encode_safetensors(&emb).unwrap();
    std::fs::write(dir.join(format!("{id}.safetensors")), payload).unwrap();
}

fn sample_wav_bytes() -> Vec<u8> {
    let samples: Vec<f32> = (0..4410)
        .map(|i| {
            #[allow(clippy::cast_precision_loss)]
            let t = (i as f32) / 44_100.0;
            (2.0 * std::f32::consts::PI * 330.0 * t).sin() * 0.4
        })
        .collect();
    encode_wav_pcm16(&samples, CODEC_SAMPLE_RATE)
}

fn process_exists_or_zombie(pid: u32) -> Option<char> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1.trim_start();
    after_comm.chars().next()
}

async fn start_supervisor(
    presets_dir: &Path,
    llm_url: &str,
    router_url: Option<&str>,
    worker_mode: &str,
    idle_secs: Option<f64>,
    renew_interval: Option<Duration>,
) -> (MioSupervisor, String, tokio::sync::oneshot::Sender<()>) {
    let exe = std::env::current_exe().unwrap();
    let lease_cfg = router_url.map(|url| LeaseConfig {
        router_url: url.to_owned(),
        gpu_group: "rtx3060".to_owned(),
        holder: "mio-tts".to_owned(),
        ttl_secs: 30,
        wait_secs: 5,
        free_url: Some("http://127.0.0.1:7862/unload".to_owned()),
    });
    let cfg = SupervisorConfig {
        host: "127.0.0.1".to_owned(),
        port: 0,
        llm_base_url: llm_url.to_owned(),
        llm_api_key: None,
        llm_timeout_secs: 10.0,
        default_model: "MioTTS-1.2B-BF16.gguf".to_owned(),
        codec_model: "Aratako/MioCodec-25Hz-44.1kHz-v2".to_owned(),
        presets_dir: presets_dir.to_path_buf(),
        max_text_length: 600,
        max_reference_mb: 20,
        max_reference_seconds: 20.0,
        idle_unload_seconds: idle_secs,
        llm_defaults: LlmDefaults::default(),
        lease: lease_cfg.clone(),
        worker_bin: exe.clone(),
        worker_args: vec!["__mock_worker".to_owned(), worker_mode.to_owned()],
    };
    let llm =
        LlmClient::new(&cfg.llm_base_url, None, 10.0).with_retry(2, Duration::from_millis(20));
    let lease = lease_cfg.map(|lc| {
        let mut client = RouterLeaseClient::new(lc);
        if let Some(interval) = renew_interval {
            client = client.with_renew_interval(interval);
        }
        client
    });
    let worker = WorkerManager::new(exe, cfg.worker_args.clone(), cfg.codec_model.clone())
        .with_timeouts(Duration::from_millis(120), Duration::from_secs(5));
    let supervisor = MioSupervisor::with_components(cfg, llm, lease, worker);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let app = http::app(supervisor.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
    });
    (supervisor, format!("http://127.0.0.1:{port}"), tx)
}

// ---------------------------------------------------------------------------
// Test cases
// ---------------------------------------------------------------------------

async fn assert_preset_crud(client: &reqwest::Client, base: &str, dir: &Path) {
    let wav = sample_wav_bytes();
    let form = reqwest::multipart::Form::new()
        .text("preset_id", "custom_hero")
        .part(
            "file",
            reqwest::multipart::Part::bytes(wav.clone()).file_name("hero.wav"),
        );
    let created: Value = client
        .post(format!("{base}/v1/presets"))
        .multipart(form)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["preset_id"], "custom_hero", "custom preset saved");
    assert!(
        dir.join("custom_hero.safetensors").is_file(),
        "saved as .safetensors"
    );

    let form_builtin = reqwest::multipart::Form::new()
        .text("preset_id", "jp_female")
        .part(
            "file",
            reqwest::multipart::Part::bytes(wav).file_name("hero.wav"),
        );
    let resp = client
        .post(format!("{base}/v1/presets"))
        .multipart(form_builtin)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "builtin overwrite returns 403");

    let resp = client
        .delete(format!("{base}/v1/presets/jp_female"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "builtin delete returns 403");

    let del_ok = client
        .delete(format!("{base}/v1/presets/custom_hero"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_ok.status(), 200, "custom delete succeeds");
    assert!(
        !dir.join("custom_hero.safetensors").exists(),
        "preset file removed"
    );
    let del_missing = client
        .delete(format!("{base}/v1/presets/custom_hero"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_missing.status(), 404, "second delete returns 404");
}

async fn test_health_models_and_presets_crud() {
    let dir = tempfile::tempdir().unwrap();
    write_builtin_preset(dir.path(), "jp_female");
    write_builtin_preset(dir.path(), "jp_male");
    let llm = MockLlm::start().await;
    let router = MockRouter::start().await;
    let (sup, base, stop) = start_supervisor(
        dir.path(),
        &llm.url,
        Some(&router.url),
        "normal",
        Some(60.0),
        None,
    )
    .await;
    let client = reqwest::Client::new();

    let health: Value = client
        .get(format!("{base}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok", "health status ok");
    assert_eq!(health["codec_loaded"], false, "worker starts unloaded");
    assert_eq!(health["models_count"], 6, "lists all 6 GGUF models");
    assert_eq!(
        health["default_model"], "MioTTS-1.2B-BF16.gguf",
        "default model resolved"
    );

    let models: Value = client
        .get(format!("{base}/v1/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        models["models"].as_array().unwrap().len(),
        6,
        "6 models returned"
    );

    assert_preset_crud(&client, &base, dir.path()).await;
    sup.shutdown().await;
    let _ = stop.send(());
}

async fn test_tts_lease_renewal_and_worker_reuse() {
    let dir = tempfile::tempdir().unwrap();
    write_builtin_preset(dir.path(), "jp_female");
    let llm = MockLlm::start().await;
    let router = MockRouter::start().await;
    let (sup, base, stop) = start_supervisor(
        dir.path(),
        &llm.url,
        Some(&router.url),
        "slow_decode",
        Some(60.0),
        Some(Duration::from_millis(40)),
    )
    .await;
    let client = reqwest::Client::new();

    // 1. Preset synthesis with Japanese text normalization.
    let resp = client
        .post(format!("{base}/v1/tts"))
        .json(&json!({
            "text": "「こんにちは、世界！」",
            "reference": {"type": "preset", "preset_id": "jp_female"},
            "llm": {"model": "MioTTS-2.6B-Q8_0.gguf", "temperature": 0.65, "top_p": 0.9},
            "output": {"format": "base64"}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "preset tts succeeds");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["model"], "MioTTS-2.6B-Q8_0.gguf", "model propagated");
    assert_eq!(
        body["sample_rate"], CODEC_SAMPLE_RATE,
        "44.1 kHz sample rate"
    );
    assert_eq!(body["token_count"], 4, "4 tokens parsed");
    assert_eq!(
        body["normalized_text"], "こんにちは、世界!",
        "Japanese text normalized"
    );
    let wav = BASE64.decode(body["audio"].as_str().unwrap()).unwrap();
    assert!(wav.starts_with(b"RIFF"), "valid WAV returned");
    assert_eq!(sup.worker_spawn_count().await, 1, "worker spawned once");
    assert!(
        router.state.renews.load(Ordering::SeqCst) >= 1,
        "lease renewed during slow decode"
    );

    // 2. Second request (zero-shot base64 reference clone) reuses the warm worker.
    let ref_b64 = BASE64.encode(sample_wav_bytes());
    let resp2 = client
        .post(format!("{base}/v1/tts"))
        .json(&json!({
            "text": "Hello from zero shot!",
            "reference": {"type": "base64", "data": ref_b64},
            "output": {"format": "wav"}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), 200, "reference clone tts succeeds");
    assert!(
        resp2.bytes().await.unwrap().starts_with(b"RIFF"),
        "wav format returns raw WAV"
    );
    assert_eq!(
        sup.worker_spawn_count().await,
        1,
        "warm worker reused across consecutive jobs"
    );
    assert_eq!(
        router.state.acquires.lock().unwrap().len(),
        2,
        "lease acquired per job"
    );
    assert_eq!(
        router.state.releases.lock().unwrap().as_slice(),
        &[("lease-1".to_owned(), false), ("lease-2".to_owned(), false)],
        "leases released with freed=false while warm"
    );

    sup.shutdown().await;
    let _ = stop.send(());
}

async fn test_idle_timeout_and_immediate_unload_reap_worker() {
    // Part A: short idle timeout (200ms) stops worker, unloads LLM, leaves no zombie.
    let dir = tempfile::tempdir().unwrap();
    write_builtin_preset(dir.path(), "jp_female");
    let llm = MockLlm::start().await;
    let router = MockRouter::start().await;
    let (sup, base, stop) = start_supervisor(
        dir.path(),
        &llm.url,
        Some(&router.url),
        "normal",
        Some(0.2),
        None,
    )
    .await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{base}/v1/tts"))
        .json(&json!({"text": "待機テスト"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "tts succeeds");
    assert!(
        sup.codec_loaded().await,
        "worker alive immediately after tts"
    );
    let pid = sup.worker_last_pid().await.expect("worker pid recorded");

    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(
        !sup.codec_loaded().await,
        "worker unloaded after idle timeout"
    );
    assert_eq!(
        process_exists_or_zombie(pid),
        None,
        "worker process completely reaped (not alive and not zombie)"
    );
    assert!(
        !llm.state.unload_calls.lock().unwrap().is_empty(),
        "LLM models unloaded on idle timeout"
    );
    sup.shutdown().await;
    let _ = stop.send(());

    // Part B: idle_unload_seconds = 0 unloads immediately and marks lease freed=true.
    let llm2 = MockLlm::start().await;
    let router2 = MockRouter::start().await;
    let (sup2, base2, stop2) = start_supervisor(
        dir.path(),
        &llm2.url,
        Some(&router2.url),
        "normal",
        Some(0.0),
        None,
    )
    .await;
    let resp2 = client
        .post(format!("{base2}/v1/tts"))
        .json(&json!({"text": "即時解放テスト"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), 200, "immediate unload tts succeeds");
    assert!(
        !sup2.codec_loaded().await,
        "worker already unloaded when idle=0"
    );
    let pid2 = sup2.worker_last_pid().await.expect("pid2 recorded");
    assert_eq!(
        process_exists_or_zombie(pid2),
        None,
        "worker pid2 reaped with no zombie"
    );
    assert_eq!(
        router2.state.releases.lock().unwrap().as_slice(),
        &[("lease-1".to_owned(), true)],
        "lease released with freed=true when idle=0"
    );
    sup2.shutdown().await;
    let _ = stop2.send(());
}

async fn test_unload_kills_hanging_worker_and_reaps_zombie() {
    let dir = tempfile::tempdir().unwrap();
    write_builtin_preset(dir.path(), "jp_female");
    let llm = MockLlm::start().await;
    let (sup, base, stop) = start_supervisor(
        dir.path(),
        &llm.url,
        None,
        "hang_on_shutdown",
        Some(60.0),
        None,
    )
    .await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{base}/v1/tts"))
        .json(&json!({"text": "終了テスト"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "tts succeeds");
    let pid = sup.worker_last_pid().await.expect("pid recorded");

    let unload: Value = client
        .post(format!("{base}/unload"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unload["ok"], true, "unload returns ok");
    assert!(
        !unload["unloaded_models"].as_array().unwrap().is_empty(),
        "LLM models unloaded"
    );
    assert!(!sup.codec_loaded().await, "hanging worker stopped");
    assert_eq!(
        process_exists_or_zombie(pid),
        None,
        "SIGKILLed worker reaped without zombie"
    );
    sup.shutdown().await;
    let _ = stop.send(());
}

async fn test_oom_recovery(client: &reqwest::Client, dir: &Path) {
    let llm = MockLlm::start().await;
    let router = MockRouter::start().await;
    let (sup, base, stop) = start_supervisor(
        dir,
        &llm.url,
        Some(&router.url),
        "oom_on_decode",
        Some(60.0),
        None,
    )
    .await;
    let r = client
        .post(format!("{base}/v1/tts"))
        .json(&json!({"text": "メモリ不足", "reference": {"type": "preset", "preset_id": "speaker_a"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 503, "OOM returns 503");
    assert!(!sup.codec_loaded().await, "OOM worker terminated");
    let oom_pid = sup.worker_last_pid().await.expect("oom pid");
    assert_eq!(process_exists_or_zombie(oom_pid), None, "OOM worker reaped");
    assert!(
        !llm.state.unload_calls.lock().unwrap().is_empty(),
        "LLM unloaded on OOM"
    );
    assert_eq!(
        router.state.releases.lock().unwrap().as_slice(),
        &[("lease-1".to_owned(), true)],
        "lease marked freed=true on OOM"
    );
    sup.shutdown().await;
    let _ = stop.send(());
}

async fn test_crash_idle_death_and_oom_recovery() {
    let dir = tempfile::tempdir().unwrap();
    save_custom_preset(dir.path(), "speaker_a", &vec![0.2; EMBEDDING_DIM]).unwrap();
    let client = reqwest::Client::new();

    // 1. Worker crashes mid-request -> 502 + reaped cleanly.
    let llm = MockLlm::start().await;
    let (sup, base, stop) = start_supervisor(
        dir.path(),
        &llm.url,
        None,
        "crash_on_decode",
        Some(60.0),
        None,
    )
    .await;
    let resp = client
        .post(format!("{base}/v1/tts"))
        .json(&json!({"text": "クラッシュ", "reference": {"type": "preset", "preset_id": "speaker_a"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 502, "mid-decode crash returns 502");
    assert!(!sup.codec_loaded().await, "crashed worker cleared");
    let crash_pid = sup.worker_last_pid().await.expect("crash pid");
    assert_eq!(
        process_exists_or_zombie(crash_pid),
        None,
        "crashed worker reaped"
    );
    sup.shutdown().await;
    let _ = stop.send(());

    // 2. Worker exits after first request -> second request auto-respawns and succeeds.
    let llm2 = MockLlm::start().await;
    let (sup2, base2, stop2) = start_supervisor(
        dir.path(),
        &llm2.url,
        None,
        "exit_after_first",
        Some(60.0),
        None,
    )
    .await;
    let r1 = client
        .post(format!("{base2}/v1/tts"))
        .json(&json!({"text": "一回目", "reference": {"type": "preset", "preset_id": "speaker_a"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 200, "first request succeeds");
    let first_pid = sup2.worker_last_pid().await.expect("first pid");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let r2 = client
        .post(format!("{base2}/v1/tts"))
        .json(&json!({"text": "二回目", "reference": {"type": "preset", "preset_id": "speaker_a"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 200, "second request recovers via respawn");
    assert_eq!(sup2.worker_spawn_count().await, 2, "respawned fresh worker");
    assert_eq!(
        process_exists_or_zombie(first_pid),
        None,
        "first exited worker reaped"
    );
    sup2.shutdown().await;
    let _ = stop2.send(());

    // 3. Worker reports OOM -> kills/reaps worker, unloads LLM, marks lease freed=true, returns 503.
    test_oom_recovery(&client, dir.path()).await;
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("__mock_worker") {
        let mode = args.get(2).map_or("normal", String::as_str);
        run_mock_worker(mode);
        return;
    }

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        test_health_models_and_presets_crud().await;
        test_tts_lease_renewal_and_worker_reuse().await;
        test_idle_timeout_and_immediate_unload_reap_worker().await;
        test_unload_kills_hanging_worker_and_reaps_zombie().await;
        test_crash_idle_death_and_oom_recovery().await;
    });
    println!("supervisor integration tests: 5 passed; 0 failed");
}
