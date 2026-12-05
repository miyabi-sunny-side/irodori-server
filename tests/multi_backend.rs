//! Integration tests for multi-backend TTS (`irodori` + `mio-tts`) using local HTTP stubs.
#![allow(clippy::unwrap_used)]

use std::{
    io::BufRead,
    net::TcpListener,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_py_stub(rel_path: &str) -> (ChildGuard, String) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut child = Command::new("python3")
        .arg(root.join(rel_path))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("python3 runs stub");
    let mut port = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();
    (
        ChildGuard(child),
        format!("http://127.0.0.1:{}", port.trim()),
    )
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn start_desk(irodori_url: &str, mio_url: &str) -> (ChildGuard, tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let cfg = dir.path().join("config.yaml");
    let state = dir.path().join("state");
    std::fs::write(
        &cfg,
        format!(
            "port: {port}\nengines:\n  irodori:\n    url: {irodori_url}\n  mio-tts:\n    url: {mio_url}\n"
        ),
    )
    .unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_voice-desk"))
        .args([
            "--config",
            cfg.to_str().unwrap(),
            "--state",
            state.to_str().unwrap(),
        ])
        .env("LOG_LEVEL", "off")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let guard = ChildGuard(child);
    let base = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(r) = http.get(format!("{base}/healthz")).send().await
            && r.status().is_success()
        {
            break;
        }
        assert!(Instant::now() < deadline, "voice-desk did not start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (guard, dir, base)
}

async fn assert_info_reports_both_engines(http: &reqwest::Client, base: &str) {
    let info: Value = http
        .get(format!("{base}/api/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let engines = info["engines"].as_array().unwrap();
    assert_eq!(engines.len(), 2, "two engines registered");
    assert_eq!(engines[0]["id"], "irodori", "first engine is irodori");
    assert_eq!(engines[0]["available"], true, "irodori available");
    assert_eq!(engines[1]["id"], "mio-tts", "second engine is mio-tts");
    assert_eq!(engines[1]["available"], true, "mio-tts available");
    assert_eq!(
        engines[1]["models"].as_array().unwrap().len(),
        3,
        "mio-tts models fetched"
    );
    assert_eq!(
        engines[1]["presets"][0], "jp_female",
        "mio-tts presets fetched"
    );
}

#[tokio::test]
async fn multi_backend_irodori_and_miotts_end_to_end() {
    let (_irodori, irodori_url) = spawn_py_stub("tests/support/stub_engine.py");
    let (_mio, mio_url) = spawn_py_stub("tests/support/stub_miotts.py");
    let (_server, _dir, base) = start_desk(&irodori_url, &mio_url).await;
    let http = reqwest::Client::new();

    // 1. /api/info returns both engines, models, capabilities, and MioTTS presets.
    assert_info_reports_both_engines(&http, &base).await;

    // 2. Generate with Irodori voice design, then reuse that WAV as MioTTS zero-shot reference & voice.
    let irodori_gen: Value = http
        .post(format!("{base}/api/generate"))
        .json(&json!({
            "engine": "irodori",
            "mode": "design",
            "caption": "落ち着いた女性",
            "text": "こんにちは"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let irodori_gen_id = irodori_gen["generations"][0]["id"].as_i64().unwrap();
    assert_eq!(
        irodori_gen["generations"][0]["engine"], "irodori",
        "irodori generation records engine"
    );

    // Direct MioTTS zero-shot generation reusing Irodori generation WAV.
    let mio_gen: Value = http
        .post(format!("{base}/api/generate"))
        .json(&json!({
            "engine": "mio-tts",
            "model": "MioTTS-2.6B-Q8_0.gguf",
            "source_generation_id": irodori_gen_id,
            "text": "ミオで読み上げます",
            "llm": { "temperature": 0.7, "top_p": 0.9 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        mio_gen["generations"][0]["engine"], "mio-tts",
        "mio-tts generation records engine"
    );
    assert_eq!(
        mio_gen["generations"][0]["model"], "MioTTS-2.6B-Q8_0.gguf",
        "mio-tts generation records resolved model"
    );

    // Register a MioTTS zero-shot voice from Irodori generation + a MioTTS preset voice.
    let mio_ref_voice: Value = http
        .post(format!("{base}/api/voices"))
        .json(&json!({
            "name": "ミオ複製話者",
            "engine": "mio-tts",
            "model": "MioTTS-1.2B-Q8_0.gguf",
            "generation_id": irodori_gen_id
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mio_ref_voice_id = mio_ref_voice["id"].as_i64().unwrap();
    assert_eq!(
        mio_ref_voice["engine"], "mio-tts",
        "voice engine is mio-tts"
    );

    let mio_preset_voice: Value = http
        .post(format!("{base}/api/voices"))
        .json(&json!({
            "name": "ミオ既定話者",
            "engine": "mio-tts",
            "model": "MioTTS-0.4B-Q8_0.gguf",
            "preset_id": "jp_female"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mio_preset_voice_id = mio_preset_voice["id"].as_i64().unwrap();
    assert_speech_presets_and_unload(
        &http,
        &base,
        irodori_gen_id,
        mio_ref_voice_id,
        mio_preset_voice_id,
    )
    .await;
}

async fn assert_speech_presets_and_unload(
    http: &reqwest::Client,
    base: &str,
    irodori_gen_id: i64,
    mio_ref_voice_id: i64,
    mio_preset_voice_id: i64,
) {
    // 3. POST /api/speech works for MioTTS voices (video-desk contract).
    for vid in [mio_ref_voice_id, mio_preset_voice_id] {
        let speech = http
            .post(format!("{base}/api/speech"))
            .json(&json!({ "text": "リップシンクテスト", "voice_id": vid }))
            .send()
            .await
            .unwrap();
        assert_eq!(speech.status(), 200, "speech succeeds for voice {vid}");
        assert!(
            speech.headers().contains_key("x-generation-id"),
            "speech returns x-generation-id"
        );
        assert!(
            speech.bytes().await.unwrap().starts_with(b"RIFF"),
            "speech returns WAV bytes"
        );
    }

    // 4. MioTTS preset management from generated audio + delete.
    let saved_preset: Value = http
        .post(format!("{base}/api/engines/mio-tts/presets/from-audio"))
        .json(&json!({ "preset_id": "from_irodori", "generation_id": irodori_gen_id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved_preset["preset_id"], "from_irodori", "preset created");

    let deleted_preset: Value = http
        .delete(format!("{base}/api/engines/mio-tts/presets/from_irodori"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(deleted_preset["deleted"], "from_irodori", "preset deleted");

    // 5. POST /api/unload supports specific engine and all engines.
    let unload_mio: Value = http
        .post(format!("{base}/api/unload"))
        .json(&json!({ "engine": "mio-tts" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        unload_mio["unloaded"],
        json!(["mio-tts"]),
        "targeted unload"
    );

    let unload_all: Value = http
        .post(format!("{base}/api/unload"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        unload_all["unloaded"],
        json!(["irodori", "mio-tts"]),
        "all engines unloaded"
    );
}
