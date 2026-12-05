//! Serial real-browser tests against the compiled `voice-desk` binary.
#![allow(clippy::unwrap_used)]

#[path = "support/browser.rs"]
mod browser;

use std::{
    io::BufRead,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use browser::{Page, free_port};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_stub_engine() -> (ChildGuard, String) {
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
    (
        ChildGuard(child),
        format!("http://127.0.0.1:{}", port.trim()),
    )
}

async fn start_server(engine_url: &str) -> (ChildGuard, tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let config_path = dir.path().join("config.yaml");
    let state_dir = dir.path().join("state");
    std::fs::write(
        &config_path,
        format!("port: {port}\nengines:\n  irodori:\n    url: {engine_url}\n"),
    )
    .unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_voice-desk"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "--state",
            state_dir.to_str().unwrap(),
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
        if let Ok(resp) = http.get(format!("{base}/healthz")).send().await
            && resp.status().is_success()
        {
            break;
        }
        assert!(Instant::now() < deadline, "voice-desk did not start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (guard, dir, base)
}

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (_engine, engine_url) = start_stub_engine();
        let (_server, _dir, base) = start_server(&engine_url).await;
        let page = Page::start().await;

        // 1. Desktop layout & page navigation across all routes with zero horizontal overflow.
        page.viewport(1280, 800).await;
        for (path, label) in [
            ("/", "home"),
            ("/voices", "voices"),
            ("/dictionary", "dictionary"),
            ("/history", "history"),
            ("/credits", "credits"),
        ] {
            page.goto(&format!("{base}{path}")).await;
            page.until(
                "return document.title.includes('voice-desk') && document.querySelector('main') !== null;",
                label,
            )
            .await;
            let overflow = page
                .eval("return document.documentElement.scrollWidth - window.innerWidth;")
                .await
                .as_f64()
                .unwrap_or(999.0);
            assert!(
                overflow <= 1.0,
                "desktop horizontal overflow on {path}: {overflow}px"
            );
            page.shot(&format!("desktop-{label}")).await;
        }

        // 2. Mobile 320px width: zero horizontal overflow.
        page.viewport(320, 640).await;
        for (path, label) in [("/", "home"), ("/voices", "voices"), ("/history", "history")] {
            page.goto(&format!("{base}{path}")).await;
            page.until(
                "return document.querySelector('main') !== null;",
                &format!("mobile-{label}"),
            )
            .await;
            let overflow = page
                .eval("return document.documentElement.scrollWidth - window.innerWidth;")
                .await
                .as_f64()
                .unwrap_or(999.0);
            assert!(
                overflow <= 1.0,
                "mobile 320px horizontal overflow on {path}: {overflow}px"
            );
            page.shot(&format!("mobile-{label}")).await;
        }

        page.close().await;
    });
}
