#![allow(clippy::unwrap_used)]

use std::{
    io::{BufRead, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

struct Server(
    Child,
    #[expect(dead_code, reason = "held so the directory outlives the server")] tempfile::TempDir,
);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct StubEngine {
    child: Child,
    url: String,
}

impl StubEngine {
    fn start() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut child = Command::new("python3")
            .arg(root.join("tests/support/stub_engine.py"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("python3 runs stub_engine.py");
        let mut port = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut port)
            .unwrap();
        Self {
            child,
            url: format!("http://127.0.0.1:{}", port.trim()),
        }
    }
}

impl Drop for StubEngine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn command() -> (Command, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("the test needs a writable temporary directory");
    let mut command = Command::new(env!("CARGO_BIN_EXE_voice-desk"));
    command
        .env_remove("PORT")
        .env_remove("IRODORI_ENGINE_URL")
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_STATE_HOME", dir.path().join("xdg-state"))
        .env("LOG_LEVEL", "off")
        .current_dir(dir.path());
    (command, dir)
}

fn wait_ready(server: &mut Server, port: u16) {
    let address = format!("127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "server exited early"
        );
        if let Ok(mut stream) = TcpStream::connect(&address) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.write_all(
                b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            );
            let mut response = String::new();
            if stream.read_to_string(&mut response).is_ok() && response.starts_with("HTTP/1.1 200")
            {
                return;
            }
        }
        assert!(Instant::now() < deadline, "server did not become ready");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn cli_version_help_and_check() {
    let (mut cmd, dir) = command();
    let out = cmd.arg("--version").output().unwrap();
    assert!(out.status.success(), "--version failed");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        format!("voice-desk {}", env!("CARGO_PKG_VERSION"))
    );

    let (mut cmd, _d) = command();
    let out = cmd.arg("--help").output().unwrap();
    assert!(out.status.success(), "--help failed");
    assert!(String::from_utf8(out.stdout).unwrap().contains("--config"));

    let good = dir.path().join("good.yaml");
    std::fs::write(
        &good,
        "port: 7860\nengines:\n  irodori:\n    url: http://127.0.0.1:7861\n",
    )
    .unwrap();
    let (mut cmd, _d) = command();
    let out = cmd
        .args(["--check", good.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "--check good.yaml failed");

    let bad = dir.path().join("bad.yaml");
    std::fs::write(&bad, "unknown_option: true\n").unwrap();
    let (mut cmd, _d) = command();
    let out = cmd
        .args(["--check", bad.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success(), "--check bad.yaml must fail");
}

#[test]
fn port_selects_http_listener_and_config_state_work() {
    let port = free_port();
    let (mut cmd, dir) = command();
    let config_path = dir.path().join("config.yaml");
    let state_dir = dir.path().join("custom-state");
    std::fs::write(
        &config_path,
        format!("port: {port}\nengines:\n  irodori:\n    url: http://127.0.0.1:7861\n"),
    )
    .unwrap();

    let mut server = Server(
        cmd.args([
            "--config",
            config_path.to_str().unwrap(),
            "--state",
            state_dir.to_str().unwrap(),
        ])
        .stdout(Stdio::null())
        .spawn()
        .unwrap(),
        dir,
    );
    wait_ready(&mut server, port);
    assert!(
        state_dir.join("voice-desk.sqlite3").is_file(),
        "voice-desk.sqlite3 created in --state directory"
    );
}

#[test]
fn invalid_port_fails_startup_with_an_explicit_error() {
    for port in ["", "0", "65536", "abc", "-1", " 3000"] {
        let (mut cmd, dir) = command();
        let mut server = Server(
            cmd.env("PORT", port)
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
            dir,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = server.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "invalid PORT {port:?} did not fail"
            );
            thread::sleep(Duration::from_millis(10));
        };
        assert!(!status.success(), "invalid PORT {port:?} succeeded");
        let mut error = String::new();
        server
            .0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut error)
            .unwrap();
        assert!(error.contains("PORT"), "{port:?}: {error}");
    }
}

fn seed_legacy_state(state_dir: &Path, work_dir: &Path) {
    std::fs::create_dir_all(state_dir.join("voices")).unwrap();
    let legacy = state_dir.join("irodori.sqlite3");
    let db = voice_desk::db::Db::open(&legacy, &work_dir.join("none.json")).unwrap();
    db.put_word("LLM", "えるえるえむ").unwrap();
    let wav_path = state_dir.join("voices/legacy.wav");
    let sample_count = 8000u32;
    let data_bytes = sample_count * 2;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&8000u32.to_le_bytes());
    wav.extend_from_slice(&16000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    wav.resize(44 + data_bytes as usize, 0);
    std::fs::write(&wav_path, wav).unwrap();
    db.add_voice(
        "ずんだ",
        "Aratako/Irodori-TTS-v4.1-Small",
        "明るい声",
        "voices/legacy.wav",
        None,
    )
    .unwrap();
}

#[test]
fn migrates_legacy_irodori_database_and_preserves_video_desk_http_contract() {
    let stub = StubEngine::start();
    let port = free_port();
    let (mut cmd, dir) = command();
    let state_dir = dir.path().join("migrated-state");
    seed_legacy_state(&state_dir, dir.path());

    let config_path = dir.path().join("config.yaml");
    std::fs::write(
        &config_path,
        format!(
            "port: {port}\nengines:\n  irodori:\n    url: {}\n",
            stub.url
        ),
    )
    .unwrap();

    let mut server = Server(
        cmd.args([
            "--config",
            config_path.to_str().unwrap(),
            "--state",
            state_dir.to_str().unwrap(),
        ])
        .stdout(Stdio::null())
        .spawn()
        .unwrap(),
        dir,
    );
    wait_ready(&mut server, port);

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(assert_video_desk_contract(&format!(
        "http://127.0.0.1:{port}"
    )));
}

async fn assert_video_desk_contract(base: &str) {
    let http = reqwest::Client::new();

    // Legacy dictionary & voices survived migration.
    let dict: Value = http
        .get(format!("{base}/api/dictionary"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        dict["entries"][0]["word"], "LLM",
        "migrated dictionary entry"
    );

    let voices: Value = http
        .get(format!("{base}/api/voices"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(voices["voices"][0]["name"], "ずんだ", "migrated voice");
    let voice_id = voices["voices"][0]["id"].as_i64().unwrap();

    // video-desk contract: GET /api/voices/{id}/audio
    let voice_audio = http
        .get(format!("{base}/api/voices/{voice_id}/audio"))
        .send()
        .await
        .unwrap();
    assert_eq!(voice_audio.status(), 200, "voice audio status");
    assert!(
        voice_audio.bytes().await.unwrap().starts_with(b"RIFF"),
        "voice audio returns WAV"
    );

    // video-desk contract: POST /api/speech -> WAV + X-Generation-Id + X-Seed
    let speech = http
        .post(format!("{base}/api/speech"))
        .header("content-type", "application/json")
        .body(
            serde_json::json!({
                "text": "こんにちは",
                "voice_id": voice_id,
                "speed": 1.0,
                "silence": 0.0
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(speech.status(), 200, "speech status");
    let gen_id: i64 = speech
        .headers()
        .get("x-generation-id")
        .expect("x-generation-id header")
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(speech.headers().contains_key("x-seed"), "x-seed header");
    let wav = speech.bytes().await.unwrap();
    assert!(wav.starts_with(b"RIFF"), "speech returns WAV");

    // video-desk contract: GET /api/generations, GET /api/generations/{id}, GET /api/generations/{id}/audio
    let gens: Value = http
        .get(format!("{base}/api/generations"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gens["generations"][0]["id"], gen_id, "generation listed");

    let single: Value = http
        .get(format!("{base}/api/generations/{gen_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(single["id"], gen_id, "generation fetched by id");

    let gen_audio = http
        .get(format!("{base}/api/generations/{gen_id}/audio"))
        .send()
        .await
        .unwrap();
    assert_eq!(gen_audio.status(), 200, "generation audio status");
    assert!(
        gen_audio.bytes().await.unwrap().starts_with(b"RIFF"),
        "generation audio returns WAV"
    );
}
