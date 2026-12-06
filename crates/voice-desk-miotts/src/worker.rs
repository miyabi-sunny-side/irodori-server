//! Short-lived inference worker subprocess management over NDJSON stdin/stdout.
//!
//! Guarantees clean process termination and OS-level exit reaping (no zombies) on
//! idle unload, `/unload`, OOM, timeout, crash, and supervisor shutdown.

use std::{path::PathBuf, process::Stdio, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};
use tracing::{info, warn};

const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_mins(3);

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum WorkerRequest {
    Ping,
    Decode {
        tokens: Vec<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        embedding: Option<Vec<f32>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reference_pcm_b64: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reference_sample_rate: Option<u32>,
    },
    EncodeSpeaker {
        reference_pcm_b64: String,
        reference_sample_rate: u32,
    },
    Shutdown,
}

#[derive(Clone, Debug, Deserialize)]
pub struct WorkerResponse {
    pub ok: bool,
    pub sample_rate: Option<u32>,
    pub pcm_f32_b64: Option<String>,
    pub embedding: Option<Vec<f32>>,
    pub error_kind: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug)]
pub enum WorkerError {
    BadInput(String),
    Oom(String),
    Crashed(String),
    Failed(String),
}

impl std::fmt::Display for WorkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadInput(msg) | Self::Oom(msg) | Self::Crashed(msg) | Self::Failed(msg) => {
                f.write_str(msg)
            }
        }
    }
}

impl std::error::Error for WorkerError {}

struct RunningWorker {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    pid: Option<u32>,
}

pub struct WorkerManager {
    bin: PathBuf,
    args: Vec<String>,
    codec_model: String,
    shutdown_grace: Duration,
    request_timeout: Duration,
    active: Option<RunningWorker>,
    last_pid: Option<u32>,
    spawn_count: u64,
}

impl WorkerManager {
    pub fn new(bin: PathBuf, args: Vec<String>, codec_model: String) -> Self {
        Self {
            bin,
            args,
            codec_model,
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            active: None,
            last_pid: None,
            spawn_count: 0,
        }
    }

    #[must_use]
    pub fn with_timeouts(mut self, shutdown_grace: Duration, request_timeout: Duration) -> Self {
        self.shutdown_grace = shutdown_grace;
        self.request_timeout = request_timeout;
        self
    }

    /// Returns `true` if a worker child is currently running (reaping it if it already exited).
    pub fn is_alive(&mut self) -> bool {
        let Some(worker) = self.active.as_mut() else {
            return false;
        };
        match worker.child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                warn!(pid = worker.pid, %status, "worker exited unexpectedly; reaped");
                self.active = None;
                false
            }
            Err(err) => {
                warn!(pid = worker.pid, %err, "try_wait failed; clearing worker handle");
                self.active = None;
                false
            }
        }
    }

    pub fn active_pid(&self) -> Option<u32> {
        self.active.as_ref().and_then(|w| w.pid)
    }

    pub fn last_pid(&self) -> Option<u32> {
        self.last_pid
    }

    pub fn spawn_count(&self) -> u64 {
        self.spawn_count
    }

    fn spawn(&mut self) -> Result<(), WorkerError> {
        let mut cmd = Command::new(&self.bin);
        cmd.args(&self.args)
            .env("MIOTTS_CODEC_MODEL", &self.codec_model)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            WorkerError::Crashed(format!(
                "failed to spawn worker {}: {e}",
                self.bin.display()
            ))
        })?;
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| WorkerError::Crashed("worker stdin pipe missing".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| WorkerError::Crashed("worker stdout pipe missing".to_owned()))?;

        self.spawn_count += 1;
        self.last_pid = pid;
        info!(pid, bin = %self.bin.display(), "spawned MioCodec worker");
        self.active = Some(RunningWorker {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            pid,
        });
        Ok(())
    }

    /// Gracefully stops the worker, falling back to SIGKILL, and awaits exit status to prevent zombies.
    pub async fn stop(&mut self) {
        let Some(mut worker) = self.active.take() else {
            return;
        };
        let pid = worker.pid;
        if let Some(mut stdin) = worker.stdin.take() {
            let _ = stdin.write_all(b"{\"cmd\":\"shutdown\"}\n").await;
            let _ = stdin.flush().await;
            drop(stdin);
        }
        match tokio::time::timeout(self.shutdown_grace, worker.child.wait()).await {
            Ok(Ok(status)) => {
                info!(pid, %status, "worker stopped and reaped");
            }
            Ok(Err(err)) => {
                warn!(pid, %err, "error waiting for worker exit");
            }
            Err(_) => {
                warn!(pid, "worker did not exit in grace window; killing");
                let _ = worker.child.kill().await;
                let _ = worker.child.wait().await;
                info!(pid, "worker killed and reaped");
            }
        }
    }

    async fn send_once(&mut self, request: &WorkerRequest) -> Result<WorkerResponse, WorkerError> {
        let mut line = serde_json::to_string(request)
            .map_err(|e| WorkerError::Failed(format!("serialize worker request: {e}")))?;
        line.push('\n');

        let timeout = self.request_timeout;
        let io_result = {
            let worker = self
                .active
                .as_mut()
                .ok_or_else(|| WorkerError::Crashed("worker handle missing".to_owned()))?;
            let stdin = worker
                .stdin
                .as_mut()
                .ok_or_else(|| WorkerError::Crashed("worker stdin closed".to_owned()))?;
            tokio::time::timeout(timeout, async {
                stdin.write_all(line.as_bytes()).await?;
                stdin.flush().await?;
                let mut reply = String::new();
                let n = worker.stdout.read_line(&mut reply).await?;
                if n == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "worker closed stdout unexpectedly",
                    ));
                }
                Ok(reply)
            })
            .await
        };

        let raw_reply = match io_result {
            Ok(Ok(reply)) => reply,
            Ok(Err(err)) => {
                self.stop().await;
                return Err(WorkerError::Crashed(format!("worker I/O failed: {err}")));
            }
            Err(_) => {
                self.stop().await;
                return Err(WorkerError::Crashed("worker request timed out".to_owned()));
            }
        };

        let resp: WorkerResponse = match serde_json::from_str(&raw_reply) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.stop().await;
                return Err(WorkerError::Crashed(format!(
                    "invalid worker JSON reply: {err}"
                )));
            }
        };

        if resp.ok {
            return Ok(resp);
        }

        let msg = resp
            .error
            .unwrap_or_else(|| "worker returned unspecified error".to_owned());
        match resp.error_kind.as_deref() {
            Some("oom") => {
                self.stop().await;
                Err(WorkerError::Oom(msg))
            }
            Some("bad_input") => Err(WorkerError::BadInput(msg)),
            _ => Err(WorkerError::Failed(msg)),
        }
    }

    /// Executes a request on the worker, lazily spawning it or respawning if it exited while idle.
    pub async fn call(&mut self, request: &WorkerRequest) -> Result<WorkerResponse, WorkerError> {
        let was_reused = self.is_alive();
        if !was_reused {
            self.spawn()?;
        }
        match self.send_once(request).await {
            Ok(resp) => Ok(resp),
            Err(WorkerError::Crashed(_)) if was_reused => {
                // Reused worker died before handling this request; respawn once and retry.
                self.spawn()?;
                self.send_once(request).await
            }
            Err(err) => Err(err),
        }
    }

    pub async fn decode(
        &mut self,
        tokens: Vec<u32>,
        embedding: Option<Vec<f32>>,
        reference_pcm: Option<(&[f32], u32)>,
    ) -> Result<(Vec<f32>, u32), WorkerError> {
        let (reference_pcm_b64, reference_sample_rate) = match reference_pcm {
            Some((samples, sr)) => (Some(encode_f32_le_b64(samples)), Some(sr)),
            None => (None, None),
        };
        let resp = self
            .call(&WorkerRequest::Decode {
                tokens,
                embedding,
                reference_pcm_b64,
                reference_sample_rate,
            })
            .await?;
        let sr = resp.sample_rate.unwrap_or(crate::audio::CODEC_SAMPLE_RATE);
        let b64 = resp.pcm_f32_b64.ok_or_else(|| {
            WorkerError::Failed("worker decode reply missing pcm_f32_b64".to_owned())
        })?;
        let pcm = decode_f32_le_b64(&b64)
            .map_err(|e| WorkerError::Failed(format!("invalid worker pcm_f32_b64: {e}")))?;
        Ok((pcm, sr))
    }

    pub async fn encode_speaker(
        &mut self,
        reference_pcm: &[f32],
        sample_rate: u32,
    ) -> Result<Vec<f32>, WorkerError> {
        let resp = self
            .call(&WorkerRequest::EncodeSpeaker {
                reference_pcm_b64: encode_f32_le_b64(reference_pcm),
                reference_sample_rate: sample_rate,
            })
            .await?;
        resp.embedding
            .ok_or_else(|| WorkerError::Failed("worker encode reply missing embedding".to_owned()))
    }
}

#[must_use]
pub fn encode_f32_le_b64(samples: &[f32]) -> String {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for &s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    BASE64.encode(bytes)
}

pub fn decode_f32_le_b64(encoded: &str) -> Result<Vec<f32>, String> {
    let bytes = BASE64
        .decode(encoded)
        .map_err(|e| format!("base64 decode error: {e}"))?;
    if !bytes.len().is_multiple_of(4) {
        return Err(format!(
            "pcm byte length {} not divisible by 4",
            bytes.len()
        ));
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect())
}
