//! Command line interface for `voice-desk`.

use std::path::PathBuf;

pub const USAGE: &str = "usage: voice-desk [--config FILE] [--state DIR]
       voice-desk --check FILE
       voice-desk --version

  --config FILE   YAML configuration file (default:
                  $XDG_CONFIG_HOME/voice-desk/config.yaml, or ~/.config/voice-desk/config.yaml)
  --state DIR     where the database and audio files are kept (default:
                  $XDG_STATE_HOME/voice-desk, or ~/.local/state/voice-desk)
  --check FILE    validate the configuration file and exit
  --version, -V   print version and exit
  --help, -h      print this message and exit

Environment:
  PORT                HTTP port (overrides config.yaml; default 7860)
  IRODORI_ENGINE_URL  override engines.irodori.url (ComfyUI / comfy-router; default http://127.0.0.1:8187)
  MIO_TTS_URL         override engines.mio-tts.url
  LOG_LEVEL           off, error, warn, info, debug or trace (default info)";

#[derive(Debug, PartialEq, Eq)]
pub enum Cli {
    Serve {
        config: Option<PathBuf>,
        state: Option<PathBuf>,
    },
    Check(PathBuf),
    Version,
    Help,
}

pub fn parse(args: &[String]) -> Result<Cli, String> {
    let mut config: Option<PathBuf> = None;
    let mut state: Option<PathBuf> = None;
    let mut check: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--version" | "-V" if args.len() == 1 => return Ok(Cli::Version),
            "--help" | "-h" if args.len() == 1 => return Ok(Cli::Help),
            "--check" => {
                let value = args
                    .get(i + 1)
                    .filter(|v| !v.starts_with('-'))
                    .ok_or_else(|| "missing file for --check".to_owned())?;
                if check.is_some() {
                    return Err("duplicate --check".to_owned());
                }
                check = Some(PathBuf::from(value));
                i += 2;
            }
            "--config" => {
                let value = args
                    .get(i + 1)
                    .filter(|v| !v.starts_with('-'))
                    .ok_or_else(|| "missing file for --config".to_owned())?;
                if config.is_some() {
                    return Err("duplicate --config".to_owned());
                }
                config = Some(PathBuf::from(value));
                i += 2;
            }
            "--state" => {
                let value = args
                    .get(i + 1)
                    .filter(|v| !v.starts_with('-'))
                    .ok_or_else(|| "missing directory for --state".to_owned())?;
                if state.is_some() {
                    return Err("duplicate --state".to_owned());
                }
                state = Some(PathBuf::from(value));
                i += 2;
            }
            other => return Err(format!("unexpected argument: {other}")),
        }
    }

    if let Some(path) = check {
        if config.is_some() || state.is_some() {
            return Err("--check cannot be combined with --config or --state".to_owned());
        }
        return Ok(Cli::Check(path));
    }

    Ok(Cli::Serve { config, state })
}

/// Default config file path when `--config` is omitted.
#[must_use]
pub fn default_config(xdg_config_home: Option<&str>, home: Option<&str>) -> PathBuf {
    match (xdg_config_home.filter(|v| !v.is_empty()), home) {
        (Some(dir), _) => PathBuf::from(dir).join("voice-desk/config.yaml"),
        (None, Some(home)) => PathBuf::from(home).join(".config/voice-desk/config.yaml"),
        (None, None) => PathBuf::from("voice-desk.yaml"),
    }
}

/// Default state directory when `--state` is omitted.
#[must_use]
pub fn default_state(xdg_state_home: Option<&str>, home: Option<&str>) -> PathBuf {
    match (xdg_state_home.filter(|v| !v.is_empty()), home) {
        (Some(dir), _) => PathBuf::from(dir).join("voice-desk"),
        (None, Some(home)) => PathBuf::from(home).join(".local/state/voice-desk"),
        (None, None) => PathBuf::from("voice-desk-state"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn serve_accepts_optional_config_and_state() {
        assert_eq!(
            parse(&args(&[])),
            Ok(Cli::Serve {
                config: None,
                state: None,
            })
        );
        assert_eq!(
            parse(&args(&["--config", "c.yaml"])),
            Ok(Cli::Serve {
                config: Some("c.yaml".into()),
                state: None,
            })
        );
        assert_eq!(
            parse(&args(&["--state", "/s", "--config", "c.yaml"])),
            Ok(Cli::Serve {
                config: Some("c.yaml".into()),
                state: Some("/s".into()),
            })
        );
    }

    #[test]
    fn check_version_and_help_are_parsed() {
        assert_eq!(
            parse(&args(&["--check", "c.yaml"])),
            Ok(Cli::Check("c.yaml".into()))
        );
        assert_eq!(parse(&args(&["--version"])), Ok(Cli::Version));
        assert_eq!(parse(&args(&["-V"])), Ok(Cli::Version));
        assert_eq!(parse(&args(&["--help"])), Ok(Cli::Help));
        assert_eq!(parse(&args(&["-h"])), Ok(Cli::Help));
    }

    #[test]
    fn invalid_arguments_are_rejected() {
        for bad in [
            &["--config"][..],
            &["--state"],
            &["--check"],
            &["--check", "a.yaml", "--state", "/s"],
            &["--config", "a.yaml", "--config", "b.yaml"],
            &["unknown"],
        ] {
            assert!(parse(&args(bad)).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn default_paths_follow_xdg() {
        assert_eq!(
            default_config(Some("/xc"), Some("/h")),
            PathBuf::from("/xc/voice-desk/config.yaml")
        );
        assert_eq!(
            default_config(None, Some("/h")),
            PathBuf::from("/h/.config/voice-desk/config.yaml")
        );
        assert_eq!(
            default_state(Some("/xs"), Some("/h")),
            PathBuf::from("/xs/voice-desk")
        );
        assert_eq!(
            default_state(None, Some("/h")),
            PathBuf::from("/h/.local/state/voice-desk")
        );
        assert_eq!(
            default_state(Some(""), Some("/h")),
            PathBuf::from("/h/.local/state/voice-desk")
        );
    }
}
