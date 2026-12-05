//! `ChromeDriver` + chrome-headless-shell driver for serial browser tests (`tests/page.rs`).
#![allow(clippy::unwrap_used)]

use std::{
    net::TcpListener,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use base64::Engine as _;
use serde_json::{Value, json};

const PATIENCE: Duration = Duration::from_secs(5);
const AGAIN: Duration = Duration::from_millis(20);

pub fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn fetched() -> PathBuf {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/bin/browser");
    let ran = Command::new("python3")
        .arg("-B")
        .arg(script)
        .stderr(Stdio::inherit())
        .output()
        .unwrap_or_else(|error| panic!("{script} could not be run: {error}"));
    assert!(
        ran.status.success(),
        "{script} did not fetch the browser ({})",
        ran.status
    );
    PathBuf::from(String::from_utf8(ran.stdout).unwrap().trim())
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(yes) => *yes,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

pub struct Page {
    driver: Child,
    session: String,
    http: reqwest::Client,
    shots: Option<PathBuf>,
    ended: bool,
    _scratch: tempfile::TempDir,
}

impl Page {
    pub async fn start() -> Self {
        let place = fetched();
        let scratch = tempfile::tempdir().unwrap();
        let http = reqwest::Client::new();
        let (driver, base) = loop {
            let port = free_port();
            let mut driver = Command::new(place.join("chromedriver-linux64/chromedriver"))
                .arg(format!("--port={port}"))
                .env("TMPDIR", scratch.path())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .unwrap();
            let base = format!("http://127.0.0.1:{port}");
            if Self::answers(&http, &base, &mut driver).await {
                break (driver, base);
            }
            let _ = driver.wait();
        };
        let mut page = Self {
            driver,
            session: String::new(),
            http,
            shots: std::env::var_os("SHOTS").map(PathBuf::from),
            ended: false,
            _scratch: scratch,
        };
        let binary = place.join("chrome-headless-shell-linux64/chrome-headless-shell");
        let started = page
            .send(
                reqwest::Method::POST,
                &format!("{base}/session"),
                &json!({"capabilities": {"alwaysMatch": {
                    "browserName": "chrome",
                    "goog:chromeOptions": {
                        "binary": binary,
                        "args": ["--window-size=1280,800", "--hide-scrollbars"],
                    },
                }}}),
            )
            .await;
        let id = started["sessionId"].as_str().unwrap();
        page.session = format!("{base}/session/{id}");
        page
    }

    async fn answers(http: &reqwest::Client, base: &str, driver: &mut Child) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(answer) = http.get(format!("{base}/status")).send().await {
                return answer.status().is_success();
            }
            if driver.try_wait().unwrap().is_some() {
                return false;
            }
            assert!(Instant::now() < deadline, "chromedriver did not answer");
            tokio::time::sleep(AGAIN).await;
        }
    }

    pub async fn goto(&self, url: &str) {
        self.send(
            reqwest::Method::POST,
            &format!("{}/url", self.session),
            &json!({"url": url}),
        )
        .await;
    }

    pub async fn viewport(&self, width: u32, height: u32) {
        self.cdp(
            "Emulation.setDeviceMetricsOverride",
            json!({"width": width, "height": height, "deviceScaleFactor": 1, "mobile": width < 640}),
        )
        .await;
    }

    pub async fn eval(&self, script: &str) -> Value {
        self.send(
            reqwest::Method::POST,
            &format!("{}/execute/sync", self.session),
            &json!({"script": script, "args": []}),
        )
        .await
    }

    pub async fn until(&self, script: &str, what: &str) -> Value {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let value = self.eval(script).await;
            if truthy(&value) {
                return value;
            }
            assert!(Instant::now() < deadline, "timed out waiting for: {what}");
            tokio::time::sleep(AGAIN).await;
        }
    }

    pub async fn shot(&self, name: &str) {
        let Some(dir) = &self.shots else {
            return;
        };
        std::fs::create_dir_all(dir).unwrap();
        let data = self
            .send(
                reqwest::Method::GET,
                &format!("{}/screenshot", self.session),
                &Value::Null,
            )
            .await;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data.as_str().unwrap())
            .unwrap();
        let path = Path::new(dir).join(format!("{name}.png"));
        std::fs::write(path, bytes).unwrap();
    }

    async fn cdp(&self, cmd: &str, params: Value) -> Value {
        self.send(
            reqwest::Method::POST,
            &format!("{}/goog/cdp/execute", self.session),
            &json!({"cmd": cmd, "params": params}),
        )
        .await
    }

    async fn send(&self, method: reqwest::Method, url: &str, body: &Value) -> Value {
        let mut req = self.http.request(method, url);
        if !body.is_null() {
            req = req
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        let resp = req.send().await.unwrap();
        let status = resp.status();
        let text = resp.text().await.unwrap();
        assert!(status.is_success(), "webdriver {url} -> {status}: {text}");
        let parsed: Value = serde_json::from_str(&text).unwrap();
        parsed["value"].clone()
    }

    pub async fn close(mut self) {
        let _ = self
            .http
            .delete(&self.session)
            .timeout(Duration::from_secs(5))
            .send()
            .await;
        self.end();
    }

    fn end(&mut self) {
        if self.ended {
            return;
        }
        self.ended = true;
        let group = format!("-{}", self.driver.id());
        let _ = Command::new("kill").args(["-TERM", "--", &group]).status();
        let _ = self.driver.wait();
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.end();
    }
}
