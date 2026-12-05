//! Integration tests for per-label multiple scripts, card-level multi-takes, adopt, and export.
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

async fn wait_script_cards_done(http: &reqwest::Client, base: &str, script_id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let data: Value = http
            .get(format!("{base}/api/scripts/{script_id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let cards = data["cards"].as_array().unwrap();
        if !cards.is_empty() && cards.iter().all(|c| c["status"] == "done") {
            return data;
        }
        assert!(Instant::now() < deadline, "script cards did not finish");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test]
async fn per_label_multi_script_takes_adopt_and_export() {
    let (_irodori, irodori_url) = spawn_py_stub("tests/support/stub_engine.py");
    let (_mio, mio_url) = spawn_py_stub("tests/support/stub_miotts.py");
    let (_server, _dir, base) = start_desk(&irodori_url, &mio_url).await;
    let http = reqwest::Client::new();

    // 1. Create a label and two scripts inside it.
    let label: Value = http
        .post(format!("{base}/api/labels"))
        .json(&json!({"name": "PV制作"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let label_id = label["id"].as_str().unwrap().to_owned();

    let created: Value = http
        .post(format!("{base}/api/scripts"))
        .json(&json!({"label_id": label_id, "title": "オープニング"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let script_id = created["id"].as_str().unwrap().to_owned();
    let revision = created["revision"].as_i64().unwrap();

    // Duplicate script
    let copied: Value = http
        .post(format!("{base}/api/scripts"))
        .json(&json!({"label_id": label_id, "copy_from": script_id}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let copied_id = copied["id"].as_str().unwrap().to_owned();
    assert_ne!(copied_id, script_id, "copy creates new script id");

    // 2. Edit script with two cards: one Irodori, one MioTTS preset.
    let saved: Value = http
        .put(format!("{base}/api/scripts/{script_id}"))
        .json(&json!({
            "revision": revision,
            "title": "オープニング改",
            "script": {
                "cards": [
                    { "id": "c1", "text": "いろどりカード", "engine": "irodori", "caption": "明るい声", "speed": 1.0, "silence": 0.0 },
                    { "id": "c2", "text": "ミオカード", "engine": "mio-tts", "model": "MioTTS-1.2B-Q8_0.gguf", "preset_id": "jp_female", "speed": 1.0, "silence": 0.0 }
                ],
                "dictionary_enabled": true,
                "options": { "inherit": true, "pattern": "$連番$_$話者名$", "txt": true }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["revision"], revision + 1, "revision incremented");

    // Conflict check on stale revision
    let conflict = http
        .put(format!("{base}/api/scripts/{script_id}"))
        .json(&json!({
            "revision": revision,
            "script": saved["script"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 409, "stale revision rejected");

    // 3. Generate all cards asynchronously + add extra take on card c2 + adopt.
    let gen_resp = http
        .post(format!("{base}/api/scripts/{script_id}/generate"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(gen_resp.status(), 202, "script generation queued");

    let ready = wait_script_cards_done(&http, &base, &script_id).await;
    assert_eq!(ready["cards"].as_array().unwrap().len(), 2, "2 cards done");

    assert_card_takes_playlist_and_exports(&http, &base, &script_id, &copied_id).await;
}

async fn assert_card_takes_playlist_and_exports(
    http: &reqwest::Client,
    base: &str,
    script_id: &str,
    copied_id: &str,
) {
    // Add another take to c2 with a different MioTTS model
    let added = http
        .post(format!("{base}/api/scripts/{script_id}/cards/c2/takes"))
        .json(&json!({"engine": "mio-tts", "model": "MioTTS-2.6B-Q8_0.gguf", "preset_id": "jp_female", "count": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(added.status(), 202, "extra take queued");

    let ready = wait_script_cards_done(http, base, script_id).await;
    let c2_takes = ready["cards"][1]["job"]["takes"].as_array().unwrap();
    assert_eq!(c2_takes.len(), 2, "c2 has 2 takes");
    let second_take_id = c2_takes[1]["id"].as_str().unwrap();

    // Adopt the second take
    let adopted: Value = http
        .post(format!("{base}/api/scripts/{script_id}/cards/c2/adopt"))
        .json(&json!({"take_id": second_take_id}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        adopted["job"]["adopted_take_id"], second_take_id,
        "take adopted"
    );

    // Playlist reflects adopted take
    let playlist: Value = http
        .get(format!("{base}/api/scripts/{script_id}/playlist"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tracks = playlist["tracks"].as_array().unwrap();
    assert_eq!(tracks.len(), 2, "2 tracks in playlist");
    assert_eq!(
        tracks[1]["take_id"], second_take_id,
        "adopted take used in playlist"
    );

    // Joined WAV and ZIP exports succeed
    let wav = http
        .get(format!("{base}/api/scripts/{script_id}/export?kind=wav"))
        .send()
        .await
        .unwrap();
    assert_eq!(wav.status(), 200, "joined wav export ok");
    assert!(wav.bytes().await.unwrap().starts_with(b"RIFF"), "valid WAV");

    let zip = http
        .get(format!("{base}/api/scripts/{script_id}/export?kind=zip"))
        .send()
        .await
        .unwrap();
    assert_eq!(zip.status(), 200, "zip export ok");
    assert!(zip.bytes().await.unwrap().starts_with(b"PK"), "valid ZIP");

    // Delete copied script
    let del = http
        .delete(format!("{base}/api/scripts/{copied_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 204, "script deleted");
}
