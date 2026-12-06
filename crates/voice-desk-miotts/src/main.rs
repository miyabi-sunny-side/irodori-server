//! `voice-desk-miotts` — lightweight CUDA-independent HTTP supervisor for `MioTTS`.

use std::{error::Error, future::IntoFuture, net::SocketAddr, path::PathBuf, time::Duration};

use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::filter::LevelFilter;
use voice_desk_miotts::{config::SupervisorConfig, http, presets, runtime::MioSupervisor};

const STOP_GRACE: Duration = Duration::from_secs(2);

const USAGE: &str = "usage: voice-desk-miotts
       voice-desk-miotts migrate-presets [--dir DIR] [--remove-pt]
       voice-desk-miotts --version

Environment:
  MIOTTS_HOST                 Bind host (default 127.0.0.1)
  MIOTTS_PORT                 HTTP port (default 7862)
  MIOTTS_LLM_BASE_URL         llama-server OpenAI base URL (default http://127.0.0.1:7864/v1)
  MIOTTS_DEFAULT_MODEL        Default GGUF model id (default MioTTS-1.2B-BF16.gguf)
  MIOTTS_CODEC_MODEL          HuggingFace MioCodec repo id (default Aratako/MioCodec-25Hz-44.1kHz-v2)
  MIOTTS_PRESETS_DIR          Speaker presets directory (default ~/.local/share/mio-tts/presets)
  MIOTTS_IDLE_UNLOAD_SECONDS  Idle worker unload delay in seconds (default 60; 0=immediate; off=disable)
  MIOTTS_WORKER_BIN           Path to voice-desk-miotts-worker binary
  COMFY_ROUTER_URL            Optional comfy-router URL for GPU lease coordination
  COMFY_ROUTER_GPU_GROUP      GPU group name for lease (default rtx3060)
  MIOTTS_SELF_URL             Callback URL sent as free_url to comfy-router
  LOG_LEVEL / MIOTTS_LOG_LEVEL Logging filter (default info)";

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
    tracing_subscriber::fmt().with_max_level(level).init();
}

fn run_migrate_presets(args: &[String]) -> Result<(), Box<dyn Error>> {
    let mut dir: Option<PathBuf> = None;
    let mut remove_pt = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                let val = args.get(i + 1).ok_or("missing directory after --dir")?;
                dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--remove-pt" => {
                remove_pt = true;
                i += 1;
            }
            other => return Err(format!("unexpected argument: {other}").into()),
        }
    }
    let presets_dir = match dir {
        Some(d) => d,
        None => SupervisorConfig::from_env()?.presets_dir,
    };
    let report = presets::migrate_pt_presets(&presets_dir, remove_pt)?;
    println!(
        "migrated {}: converted={} skipped={} removed_pt={}",
        presets_dir.display(),
        report.converted.len(),
        report.skipped.len(),
        report.removed_pt.len()
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "--version" | "-V" if args.len() == 1 => {
                println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" if args.len() == 1 => {
                println!("{USAGE}");
                return Ok(());
            }
            "migrate-presets" => return run_migrate_presets(&args[1..]),
            other => {
                eprintln!("unexpected argument: {other}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    init_logging();
    let config = SupervisorConfig::from_env()?;
    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
    let supervisor = MioSupervisor::new(config);
    let listener = TcpListener::bind(addr).await?;
    info!(%addr, presets = %supervisor.config().presets_dir.display(), "voice-desk-miotts listening");

    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(listener, http::app(supervisor.clone()))
        .with_graceful_shutdown(async {
            let _ = stop_rx.await;
        })
        .into_future();
    tokio::pin!(server);

    tokio::select! {
        result = &mut server => result?,
        () = shutdown_signal() => {
            let _ = stop_tx.send(());
            if tokio::time::timeout(STOP_GRACE, &mut server).await.is_err() {
                info!("forcing close of remaining HTTP connections");
            }
        }
    }

    supervisor.shutdown().await;
    info!("voice-desk-miotts stopped");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl-C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    info!("shutdown signal received");
}
