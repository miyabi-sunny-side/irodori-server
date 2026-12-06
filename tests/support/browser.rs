//! Direct CDP WebSocket driver for `chrome-headless-shell` (`tests/page.rs`).
//!
//! One browser process (or an already running one named by `CHROME_CDP_URL`) is shared across
//! tests; each test gets its own isolated `BrowserContext` via [`Browser::new_page`] so tests
//! can run in parallel without sharing cookies, storage, viewport size, or theme state.
//! `bin/browser` fetches the pinned `chrome-headless-shell` into the shared user cache.

use std::{
    collections::HashMap,
    fs::File,
    net::TcpListener,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::cdp::{chrome_args, normalize_cdp_url, parse_ws_url, truthy, wrap_js};

const PATIENCE: Duration = Duration::from_secs(5);
const AGAIN: Duration = Duration::from_millis(10);
const START_PATIENCE: Duration = Duration::from_secs(15);
const COMMAND_PATIENCE: Duration = Duration::from_secs(30);
const NAVIGATE_PATIENCE: Duration = Duration::from_secs(15);
const CDP_URL_ENV: &str = "CHROME_CDP_URL";

pub fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("read ephemeral port").port()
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
    PathBuf::from(
        String::from_utf8(ran.stdout)
            .expect("bin/browser printed valid UTF-8")
            .trim(),
    )
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct OwnedProcess {
    child: Child,
    ended: bool,
    _scratch: tempfile::TempDir,
}

impl OwnedProcess {
    fn end(&mut self) {
        if self.ended {
            return;
        }
        let group = format!("-{}", self.child.id());
        let _ = Command::new("kill")
            .args(["-TERM", "--", &group])
            .stderr(Stdio::null())
            .status();
        let _ = self.child.wait();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Command::new("kill")
            .args(["-0", "--", &group])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
            && Instant::now() < deadline
        {
            std::thread::sleep(AGAIN);
        }
        let _ = Command::new("kill")
            .args(["-KILL", "--", &group])
            .stderr(Stdio::null())
            .status();
        self.ended = true;
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        self.end();
    }
}

type PendingMap = HashMap<u64, oneshot::Sender<Result<Value, String>>>;
type LoadMap = HashMap<String, watch::Sender<u64>>;

struct Cdp {
    tx: mpsc::UnboundedSender<String>,
    next_id: AtomicU64,
    pending: Arc<Mutex<PendingMap>>,
    loads: Arc<Mutex<LoadMap>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Cdp {
    async fn connect(ws_url: &str) -> Arc<Self> {
        let (ws, _) = connect_async(ws_url)
            .await
            .unwrap_or_else(|error| panic!("could not connect to CDP at {ws_url}: {error}"));
        let (mut write, mut read) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let pending = Arc::new(Mutex::new(PendingMap::new()));
        let loads = Arc::new(Mutex::new(LoadMap::new()));

        let pending_task = Arc::clone(&pending);
        let loads_task = Arc::clone(&loads);
        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    outgoing = rx.recv() => {
                        let Some(text) = outgoing else {
                            let _ = write.send(Message::Close(None)).await;
                            break;
                        };
                        if write.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    incoming = read.next() => {
                        let Some(Ok(message)) = incoming else {
                            break;
                        };
                        match message {
                            Message::Text(text) => {
                                Self::dispatch(&text, &pending_task, &loads_task);
                            }
                            Message::Ping(payload) => {
                                if write.send(Message::Pong(payload)).await.is_err() {
                                    break;
                                }
                            }
                            Message::Close(_) => break,
                            Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
                        }
                    }
                }
            }
            for (_, waiter) in lock(&pending_task).drain() {
                let _ = waiter.send(Err("CDP connection closed".to_owned()));
            }
        });

        Arc::new(Self {
            tx,
            next_id: AtomicU64::new(1),
            pending,
            loads,
            task: Mutex::new(Some(handle)),
        })
    }

    fn dispatch(text: &str, pending: &Mutex<PendingMap>, loads: &Mutex<LoadMap>) {
        let Ok(msg) = serde_json::from_str::<Value>(text) else {
            return;
        };
        if let Some(id) = msg.get("id").and_then(Value::as_u64) {
            if let Some(waiter) = lock(pending).remove(&id) {
                let outcome = msg.get("error").map_or_else(
                    || Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                    |error| Err(error.to_string()),
                );
                let _ = waiter.send(outcome);
            }
            return;
        }
        if msg.get("method").and_then(Value::as_str) == Some("Page.loadEventFired")
            && let Some(session_id) = msg.get("sessionId").and_then(Value::as_str)
            && let Some(sender) = lock(loads).get(session_id)
        {
            sender.send_modify(|count| *count += 1);
        }
    }

    fn register_session(&self, session_id: &str) -> watch::Receiver<u64> {
        let (tx, rx) = watch::channel(0u64);
        lock(&self.loads).insert(session_id.to_owned(), tx);
        rx
    }

    fn unregister_session(&self, session_id: &str) {
        lock(&self.loads).remove(session_id);
    }

    async fn call(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut payload = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session_id {
            payload["sessionId"] = Value::String(session.to_owned());
        }
        let encoded = serde_json::to_string(&payload).map_err(|error| error.to_string())?;
        let (waiter, answer) = oneshot::channel();
        lock(&self.pending).insert(id, waiter);
        if self.tx.send(encoded).is_err() {
            lock(&self.pending).remove(&id);
            return Err("CDP connection closed".to_owned());
        }
        match tokio::time::timeout(COMMAND_PATIENCE, answer).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => Err("CDP response channel closed".to_owned()),
            Err(_) => {
                lock(&self.pending).remove(&id);
                Err(format!("{method} timed out after {COMMAND_PATIENCE:?}"))
            }
        }
    }

    async fn shutdown(&self) {
        let handle = lock(&self.task).take();
        if let Some(handle) = handle {
            handle.abort();
            let _ = handle.await;
        }
    }
}

/// One `chrome-headless-shell` browser shared by every test in a run.
pub struct Browser {
    cdp: Arc<Cdp>,
    shots: Option<PathBuf>,
    owned: Option<OwnedProcess>,
}

impl Browser {
    /// Connects to `CHROME_CDP_URL` when set, otherwise starts one `chrome-headless-shell`
    /// process pinned by `bin/browser`.
    pub async fn start() -> Self {
        let shots = std::env::var_os("SHOTS").map(PathBuf::from);
        let external = std::env::var(CDP_URL_ENV).ok();
        if let Some(ws_url) =
            normalize_cdp_url(external.as_deref()).unwrap_or_else(|message| panic!("{message}"))
        {
            let cdp = Cdp::connect(&ws_url).await;
            return Self {
                cdp,
                shots,
                owned: None,
            };
        }

        let place = fetched();
        let binary = place.join("chrome-headless-shell-linux64/chrome-headless-shell");
        let scratch = tempfile::tempdir().expect("create browser scratch directory");
        let profile = scratch.path().join("profile");
        let log_path = scratch.path().join("chrome.log");
        let log_file = File::create(&log_path).expect("create browser stderr log file");

        let mut child = Command::new(&binary)
            .args(chrome_args(&profile))
            .stdout(Stdio::null())
            .stderr(Stdio::from(log_file))
            .process_group(0)
            .spawn()
            .unwrap_or_else(|error| panic!("could not start {}: {error}", binary.display()));

        let deadline = Instant::now() + START_PATIENCE;
        let ws_url = loop {
            let log = std::fs::read_to_string(&log_path).unwrap_or_default();
            if let Some(url) = parse_ws_url(&log) {
                break url;
            }
            if let Some(status) = child.try_wait().expect("poll browser child") {
                panic!("chrome-headless-shell exited early ({status}):\n{log}");
            }
            assert!(
                Instant::now() < deadline,
                "chrome-headless-shell did not print a DevTools URL within {START_PATIENCE:?}:\n{log}"
            );
            tokio::time::sleep(AGAIN).await;
        };

        let owned = OwnedProcess {
            child,
            ended: false,
            _scratch: scratch,
        };
        let cdp = Cdp::connect(&ws_url).await;
        Self {
            cdp,
            shots,
            owned: Some(owned),
        }
    }

    /// Opens an isolated `BrowserContext` and page.
    pub async fn new_page(&self) -> Page {
        let created_ctx = self
            .cdp
            .call(
                None,
                "Target.createBrowserContext",
                json!({"disposeOnDetach": true}),
            )
            .await
            .unwrap_or_else(|error| panic!("Target.createBrowserContext failed: {error}"));
        let context_id = created_ctx["browserContextId"]
            .as_str()
            .expect("browserContextId is string")
            .to_owned();

        let created_target = self
            .cdp
            .call(
                None,
                "Target.createTarget",
                json!({
                    "url": "about:blank",
                    "browserContextId": context_id,
                    "width": 1280,
                    "height": 800,
                }),
            )
            .await
            .unwrap_or_else(|error| panic!("Target.createTarget failed: {error}"));
        let target_id = created_target["targetId"]
            .as_str()
            .expect("targetId is string")
            .to_owned();

        let attached = self
            .cdp
            .call(
                None,
                "Target.attachToTarget",
                json!({"targetId": target_id, "flatten": true}),
            )
            .await
            .unwrap_or_else(|error| panic!("Target.attachToTarget failed: {error}"));
        let session_id = attached["sessionId"]
            .as_str()
            .expect("sessionId is string")
            .to_owned();

        let loads = self.cdp.register_session(&session_id);
        let page = Page {
            cdp: Arc::clone(&self.cdp),
            context_id,
            session_id,
            loads,
            shots: self.shots.clone(),
            closed: AtomicBool::new(false),
        };
        page.cdp("Page.enable", json!({})).await;
        page
    }

    /// Closes the CDP connection, and stops the browser if this runner started it.
    pub async fn close(mut self) {
        if let Some(mut owned) = self.owned.take() {
            let _ = self.cdp.call(None, "Browser.close", json!({})).await;
            self.cdp.shutdown().await;
            owned.end();
        } else {
            self.cdp.shutdown().await;
        }
    }
}

/// One isolated page inside its own `BrowserContext`, safe to run concurrently with sibling pages.
pub struct Page {
    cdp: Arc<Cdp>,
    context_id: String,
    session_id: String,
    loads: watch::Receiver<u64>,
    shots: Option<PathBuf>,
    closed: AtomicBool,
}

impl Page {
    async fn cdp(&self, command: &str, params: Value) -> Value {
        self.cdp
            .call(Some(&self.session_id), command, params)
            .await
            .unwrap_or_else(|error| panic!("{command} failed: {error}"))
    }

    /// Disposes this page's `BrowserContext` so its storage and renderer are freed promptly.
    pub async fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.cdp.unregister_session(&self.session_id);
        let _ = self
            .cdp
            .call(
                None,
                "Target.disposeBrowserContext",
                json!({"browserContextId": self.context_id}),
            )
            .await;
    }

    /// Opens `url`, waiting until the document's `load` event fires.
    pub async fn goto(&self, url: &str) {
        let mut loads = self.loads.clone();
        let before = *loads.borrow_and_update();
        let result = self.cdp("Page.navigate", json!({"url": url})).await;
        if let Some(error) = result.get("errorText").and_then(Value::as_str) {
            panic!("could not open {url}: {error}");
        }
        if result.get("loaderId").is_some() {
            let waited =
                tokio::time::timeout(NAVIGATE_PATIENCE, loads.wait_for(|&count| count > before))
                    .await;
            assert!(
                matches!(waited, Ok(Ok(_))),
                "page did not finish loading {url} within {NAVIGATE_PATIENCE:?}"
            );
        }
    }

    /// Sets the viewport dimensions and waits until `innerWidth` and `innerHeight` match.
    pub async fn viewport(&self, width: u32, height: u32) {
        self.cdp(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": width,
                "height": height,
                "deviceScaleFactor": 1,
                "mobile": false,
            }),
        )
        .await;
        self.until(
            &format!("return window.innerWidth === {width} && window.innerHeight === {height};"),
            &format!("viewport {width}x{height}"),
        )
        .await;
    }

    /// Evaluates a JavaScript body inside an async IIFE and returns its JSON value.
    pub async fn eval(&self, script: &str) -> Value {
        let expression = wrap_js(script, &Value::Null);
        let result = self
            .cdp(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "awaitPromise": true,
                    "returnByValue": true,
                }),
            )
            .await;
        if let Some(details) = result.get("exceptionDetails") {
            let message = details["exception"]["description"]
                .as_str()
                .or_else(|| details["text"].as_str())
                .map_or_else(|| details.to_string(), str::to_owned);
            panic!("the page could not run `{script}`: {message}");
        }
        result["result"]
            .get("value")
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// Polls `script` until it returns a JavaScript truthy value.
    pub async fn until(&self, script: &str, what: &str) -> Value {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let value = self.eval(script).await;
            if truthy(&value) {
                return value;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for: {what} (last: {value})"
            );
            tokio::time::sleep(AGAIN).await;
        }
    }

    /// Captures a PNG screenshot when the `SHOTS` directory environment variable is set.
    pub async fn shot(&self, name: &str) {
        let Some(dir) = &self.shots else {
            return;
        };
        std::fs::create_dir_all(dir).expect("create SHOTS directory");
        let data = self
            .cdp("Page.captureScreenshot", json!({"format": "png"}))
            .await;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data["data"].as_str().expect("screenshot base64 string"))
            .expect("decode screenshot base64");
        let path = Path::new(dir).join(format!("{name}.png"));
        std::fs::write(path, bytes).expect("write screenshot PNG");
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.cdp.unregister_session(&self.session_id);
        let cdp = Arc::clone(&self.cdp);
        let context_id = self.context_id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = cdp
                    .call(
                        None,
                        "Target.disposeBrowserContext",
                        json!({"browserContextId": context_id}),
                    )
                    .await;
            });
        }
    }
}
