//! `voice-desk-miotts-worker` — short-lived `candle` inference worker over NDJSON stdin/stdout.

use std::io::{BufRead as _, Write};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use tracing::error;
use tracing_subscriber::filter::LevelFilter;
use voice_desk_miotts_worker::{
    engine::{MioWorkerEngine, is_oom_error},
    paths::{resolve_model_paths, select_device},
};

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Request {
    Ping,
    Decode {
        tokens: Vec<u32>,
        embedding: Option<Vec<f32>>,
        reference_pcm_b64: Option<String>,
        reference_sample_rate: Option<u32>,
    },
    EncodeSpeaker {
        reference_pcm_b64: String,
        reference_sample_rate: u32,
    },
    Shutdown,
}

#[derive(Debug, Serialize)]
struct Response {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pcm_f32_b64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    embedding: Option<Vec<f32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Response {
    fn ok_ping(sample_rate: u32, device: &'static str) -> Self {
        Self {
            ok: true,
            sample_rate: Some(sample_rate),
            device: Some(device),
            pcm_f32_b64: None,
            embedding: None,
            error_kind: None,
            error: None,
        }
    }

    fn ok_pcm(pcm: &[f32], sample_rate: u32) -> Self {
        let mut bytes = Vec::with_capacity(pcm.len() * 4);
        for &s in pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        Self {
            ok: true,
            sample_rate: Some(sample_rate),
            device: None,
            pcm_f32_b64: Some(BASE64.encode(bytes)),
            embedding: None,
            error_kind: None,
            error: None,
        }
    }

    fn ok_embedding(embedding: Vec<f32>) -> Self {
        Self {
            ok: true,
            sample_rate: None,
            device: None,
            pcm_f32_b64: None,
            embedding: Some(embedding),
            error_kind: None,
            error: None,
        }
    }

    fn ok_empty() -> Self {
        Self {
            ok: true,
            sample_rate: None,
            device: None,
            pcm_f32_b64: None,
            embedding: None,
            error_kind: None,
            error: None,
        }
    }

    fn err(kind: &'static str, msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            sample_rate: None,
            device: None,
            pcm_f32_b64: None,
            embedding: None,
            error_kind: Some(kind),
            error: Some(msg.into()),
        }
    }
}

fn decode_f32_b64(encoded: &str) -> Result<Vec<f32>, String> {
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

fn write_reply(stdout: &mut impl Write, resp: &Response) {
    if let Ok(line) = serde_json::to_string(resp) {
        let _ = writeln!(stdout, "{line}");
        let _ = stdout.flush();
    }
}

fn init_logging() {
    let raw = std::env::var("LOG_LEVEL")
        .or_else(|_| std::env::var("MIOTTS_LOG_LEVEL"))
        .unwrap_or_else(|_| "info".to_owned());
    let level = match raw.trim().to_ascii_lowercase().as_str() {
        "off" => LevelFilter::OFF,
        "error" => LevelFilter::ERROR,
        "warn" => LevelFilter::WARN,
        "debug" => LevelFilter::DEBUG,
        "trace" => LevelFilter::TRACE,
        _ => LevelFilter::INFO,
    };
    // Always write logs to stderr so stdout stays strictly NDJSON IPC.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(level)
        .init();
}

fn handle_request(engine: &mut MioWorkerEngine, req: Request) -> (Response, bool) {
    match req {
        Request::Ping => (
            Response::ok_ping(engine.sample_rate(), engine.device_name()),
            false,
        ),
        Request::Shutdown => (Response::ok_empty(), true),
        Request::EncodeSpeaker {
            reference_pcm_b64,
            reference_sample_rate,
        } => {
            let pcm = match decode_f32_b64(&reference_pcm_b64) {
                Ok(p) => p,
                Err(e) => return (Response::err("bad_input", e), false),
            };
            match engine.encode_speaker(&pcm, reference_sample_rate) {
                Ok(emb) => (Response::ok_embedding(emb), false),
                Err(err) if is_oom_error(&err) => (Response::err("oom", err.to_string()), true),
                Err(err) => (Response::err("internal", err.to_string()), false),
            }
        }
        Request::Decode {
            tokens,
            embedding,
            reference_pcm_b64,
            reference_sample_rate,
        } => {
            let ref_pcm = match reference_pcm_b64 {
                Some(b64) => match decode_f32_b64(&b64) {
                    Ok(p) => Some((p, reference_sample_rate.unwrap_or(44_100))),
                    Err(e) => return (Response::err("bad_input", e), false),
                },
                None => None,
            };
            let ref_arg = ref_pcm.as_ref().map(|(p, sr)| (p.as_slice(), *sr));
            match engine.decode(&tokens, embedding.as_deref(), ref_arg) {
                Ok((pcm, sr)) => (Response::ok_pcm(&pcm, sr), false),
                Err(err) if is_oom_error(&err) => (Response::err("oom", err.to_string()), true),
                Err(err) => (Response::err("internal", err.to_string()), false),
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 1 && matches!(args[0].as_str(), "--version" | "-V") {
        let backend = if cfg!(feature = "cuda") {
            "cuda"
        } else {
            "cpu"
        };
        println!(
            "{} {} ({backend})",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION")
        );
        return;
    }

    init_logging();

    let paths = match resolve_model_paths() {
        Ok(p) => p,
        Err(err) => {
            error!(%err, "failed to resolve MioCodec model paths");
            let mut stdout = std::io::stdout().lock();
            write_reply(&mut stdout, &Response::err("internal", err));
            std::process::exit(1);
        }
    };
    let requested_dev = std::env::var("MIOTTS_DEVICE").ok();
    let device = match select_device(requested_dev.as_deref()) {
        Ok(dev) => dev,
        Err(err) => {
            error!(%err, "failed to initialize compute device");
            let mut stdout = std::io::stdout().lock();
            write_reply(&mut stdout, &Response::err("internal", err.to_string()));
            std::process::exit(1);
        }
    };

    let mut engine = MioWorkerEngine::new(paths, device);
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();

    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(&line) {
            Ok(req) => req,
            Err(err) => {
                write_reply(
                    &mut stdout,
                    &Response::err("bad_input", format!("invalid JSON request: {err}")),
                );
                continue;
            }
        };
        let (reply, should_exit) = handle_request(&mut engine, req);
        write_reply(&mut stdout, &reply);
        if should_exit {
            break;
        }
    }
}
