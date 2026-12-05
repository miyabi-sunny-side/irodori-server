//! Integration tests for labels, async job queue, multi-model takes, adopt/settle, and /api/hold.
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

async fn start_server_with_state(cfg: &Path, state: &Path, port: u16) -> (ChildGuard, String) {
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
    (guard, base)
}

async fn wait_job_done(http: &reqwest::Client, base: &str, job_id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let job: Value = http
            .get(format!("{base}/api/jobs/{job_id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let takes = job["takes"].as_array().unwrap();
        if !takes.is_empty()
            && takes
                .iter()
                .all(|t| matches!(t["status"].as_str(), Some("done" | "failed" | "canceled")))
        {
            return job;
        }
        assert!(Instant::now() < deadline, "job {job_id} did not settle");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test]
async fn labels_jobs_multi_model_takes_adopt_settle_and_hold() {
    let (_irodori, irodori_url) = spawn_py_stub("tests/support/stub_engine.py");
    let (_mio, mio_url) = spawn_py_stub("tests/support/stub_miotts.py");
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let port = free_port();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(
        &cfg,
        format!(
            "port: {port}\nengines:\n  irodori:\n    url: {irodori_url}\n  mio-tts:\n    url: {mio_url}\n"
        ),
    )
    .unwrap();

    let (server, base) = start_server_with_state(&cfg, &state, port).await;
    let http = reqwest::Client::new();

    // 1. Labels CRUD
    let created_label: Value = http
        .post(format!("{base}/api/labels"))
        .json(&json!({"name": "第1話"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let label_id = created_label["id"].as_str().unwrap().to_owned();
    assert_eq!(created_label["name"], "第1話", "label created");

    let renamed: Value = http
        .patch(format!("{base}/api/labels/{label_id}"))
        .json(&json!({"name": "本編1話"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(renamed["name"], "本編1話", "label renamed");

    let del_default = http
        .delete(format!("{base}/api/labels/default"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_default.status(), 400, "default label cannot be deleted");

    // 2. Cross-engine multi-take async job (Irodori + MioTTS in one job)
    let job_resp = http
        .post(format!("{base}/api/jobs"))
        .json(&json!({
            "label_id": label_id,
            "text": "クロスエンジン比較テスト",
            "mode": "design",
            "caption": "落ち着いた声",
            "targets": [
                { "engine": "irodori", "model": "Aratako/Irodori-TTS-v4.1-Small-MF", "count": 1 },
                { "engine": "mio-tts", "model": "MioTTS-1.2B-Q8_0.gguf", "preset_id": "jp_female", "count": 2 }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(job_resp.status(), 202, "job accepted asynchronously");
    let job: Value = job_resp.json().await.unwrap();
    let job_id = job["id"].as_str().unwrap().to_owned();
    assert_eq!(job["takes"].as_array().unwrap().len(), 3, "3 takes queued");

    let finished = wait_job_done(&http, &base, &job_id).await;
    let takes = finished["takes"].as_array().unwrap();
    assert!(
        takes.iter().all(|t| t["status"] == "done"),
        "all 3 takes finished: {takes:?}"
    );
    assert_eq!(takes[0]["engine"], "irodori", "take 0 is irodori");
    assert_eq!(takes[1]["engine"], "mio-tts", "take 1 is mio-tts");

    // 3. Adopt + Settle
    let adopt_id = takes[1]["id"].as_str().unwrap().to_owned();
    let adopted: Value = http
        .post(format!("{base}/api/jobs/{job_id}/adopt"))
        .json(&json!({"take_id": adopt_id}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(adopted["adopted_take_id"], adopt_id, "take adopted");

    let settled: Value = http
        .post(format!("{base}/api/jobs/{job_id}/settle"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(settled["removed"], 2, "2 non-adopted takes removed");
    assert_eq!(
        settled["job"]["takes"].as_array().unwrap().len(),
        1,
        "only adopted take remains"
    );

    // 4. Hold persistence across restart + pause/resume behavior
    assert_hold_and_restart(&http, &base, server, &cfg, &state, port, &job_id).await;
}

async fn assert_hold_and_restart(
    http: &reqwest::Client,
    base: &str,
    server: ChildGuard,
    cfg: &Path,
    state: &Path,
    port: u16,
    job_id: &str,
) {
    let put_hold: Value = http
        .put(format!("{base}/api/hold"))
        .json(&json!({"by": "agent", "reason": "maintenance", "minutes": 10}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(put_hold["held"], true, "hold active");

    // Conflict from different owner
    let conflict = http
        .put(format!("{base}/api/hold"))
        .json(&json!({"by": "other", "reason": "x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 409, "other owner cannot steal hold");

    // Speech respects active hold
    let speech_blocked = http
        .post(format!("{base}/api/speech"))
        .json(&json!({"text": "待機中"}))
        .send()
        .await
        .unwrap();
    assert_eq!(speech_blocked.status(), 503, "speech blocked while held");

    // Add take while held: stays queued across server restart
    let added = http
        .post(format!("{base}/api/jobs/{job_id}/takes"))
        .json(&json!({"count": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(added.status(), 202, "take queued while held");

    drop(server);
    let (_server2, base2) = start_server_with_state(cfg, state, port).await;

    let standing: Value = http
        .get(format!("{base2}/api/hold?wait=0"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(standing["held"], true, "hold persisted across restart");
    assert_eq!(standing["queued"], 1, "queued take persisted while held");

    // Resume hold -> queued take runs and completes
    let resumed: Value = http
        .delete(format!("{base2}/api/hold?by=agent"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resumed["held"], false, "hold released");

    let finished = wait_job_done(http, &base2, job_id).await;
    assert_eq!(
        finished["takes"].as_array().unwrap().len(),
        2,
        "added take completed after resume"
    );
    assert!(
        finished["takes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["status"] == "done"),
        "all takes done after resume"
    );
}
