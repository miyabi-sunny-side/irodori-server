mod logging;

use std::{error::Error, future::IntoFuture, net::SocketAddr, path::Path, time::Duration};

use tokio::net::TcpListener;
use tracing::info;
use voice_desk::{cli, config};

/// How long requests in flight get to finish after a stop signal.
const STOP_GRACE: Duration = Duration::from_secs(2);

fn env_var(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

fn load_settings(explicit: Option<&Path>) -> Result<config::Settings, String> {
    let default_path = cli::default_config(
        env_var("XDG_CONFIG_HOME").as_deref(),
        env_var("HOME").as_deref(),
    );
    config::load(explicit, &default_path, env_var)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (config_path, state_dir) = match cli::parse(&args) {
        Ok(cli::Cli::Serve { config, state }) => (config, state),
        Ok(cli::Cli::Check(path)) => match config::read_file(&path) {
            Ok(_) => {
                println!("{}: ok", path.display());
                return Ok(());
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        },
        Ok(cli::Cli::Version) => {
            println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Ok(cli::Cli::Help) => {
            println!("{}", cli::USAGE);
            return Ok(());
        }
        Err(error) => {
            eprintln!("{error}\n\n{}", cli::USAGE);
            std::process::exit(2);
        }
    };

    logging::init();
    let settings = match load_settings(config_path.as_deref()) {
        Ok(settings) => settings,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };
    let state_dir = state_dir.unwrap_or_else(|| {
        cli::default_state(
            env_var("XDG_STATE_HOME").as_deref(),
            env_var("HOME").as_deref(),
        )
    });

    let legacy_dictionary = std::env::current_dir().map_or_else(
        |_| "config/reading_dictionary.json".into(),
        |cwd| cwd.join("config/reading_dictionary.json"),
    );
    let state = voice_desk::AppState::open(voice_desk::Config::from_settings(
        &state_dir,
        &settings,
        legacy_dictionary,
    ))?;

    let bind_addr = SocketAddr::from(([0, 0, 0, 0], settings.port));
    let listener = TcpListener::bind(bind_addr).await?;
    info!(%bind_addr, state = %state_dir.display(), "server listening");

    state.start_queue_worker();
    tokio::spawn({
        let state = state.clone();
        async move { state.warm_up().await }
    });

    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(listener, voice_desk::app(state))
        .with_graceful_shutdown(async {
            let _ = stopped.await;
        })
        .into_future();
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => result?,
        () = shutdown_signal() => {
            let _ = stop.send(());
            if tokio::time::timeout(STOP_GRACE, &mut server).await.is_err() {
                info!("closing the connections that stayed open");
            }
        }
    }

    info!("server stopped");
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
