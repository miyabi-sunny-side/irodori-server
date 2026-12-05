//! YAML configuration for `voice-desk`.

use std::path::Path;

use serde::Deserialize;

use crate::engine::DEFAULT_URL as DEFAULT_IRODORI_URL;

pub const DEFAULT_PORT: u16 = 7860;
const INVALID_PORT: &str = "PORT must be a decimal TCP port from 1 to 65535";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineEndpoint {
    pub url: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub port: u16,
    pub irodori: EngineEndpoint,
    pub mio_tts: Option<EngineEndpoint>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            irodori: EngineEndpoint {
                url: DEFAULT_IRODORI_URL.to_owned(),
                enabled: true,
            },
            mio_tts: None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    port: Option<u16>,
    #[serde(default)]
    engines: RawEngines,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEngines {
    irodori: Option<RawEndpoint>,
    #[serde(rename = "mio-tts", alias = "mio_tts")]
    mio_tts: Option<RawEndpoint>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEndpoint {
    url: String,
    #[serde(default = "default_true")]
    enabled: bool,
}

const fn default_true() -> bool {
    true
}

/// Parses and validates a YAML configuration string. Unknown keys are rejected.
pub fn parse(yaml: &str) -> Result<Settings, String> {
    let raw: RawConfig = if yaml.trim().is_empty() {
        RawConfig::default()
    } else {
        serde_norway::from_str(yaml).map_err(|error| format!("invalid config YAML: {error}"))?
    };

    let mut settings = Settings::default();
    if let Some(port) = raw.port {
        if port == 0 {
            return Err("port must be from 1 to 65535".to_owned());
        }
        settings.port = port;
    }
    if let Some(irodori) = raw.engines.irodori {
        validate_url(&irodori.url, "engines.irodori.url")?;
        irodori
            .url
            .trim_end_matches('/')
            .clone_into(&mut settings.irodori.url);
        settings.irodori.enabled = irodori.enabled;
    }
    if let Some(mio) = raw.engines.mio_tts {
        validate_url(&mio.url, "engines.mio-tts.url")?;
        settings.mio_tts = Some(EngineEndpoint {
            url: mio.url.trim_end_matches('/').to_owned(),
            enabled: mio.enabled,
        });
    }
    Ok(settings)
}

/// Applies environment variable overrides (`PORT`, `IRODORI_ENGINE_URL`, `MIO_TTS_URL`).
pub fn apply_env<F>(settings: &mut Settings, mut env: F) -> Result<(), String>
where
    F: FnMut(&str) -> Option<String>,
{
    if let Some(port) = env("PORT") {
        settings.port = parse_port(&port)?;
    }
    if let Some(url) = env("IRODORI_ENGINE_URL") {
        validate_url(&url, "IRODORI_ENGINE_URL")?;
        url.trim_end_matches('/')
            .clone_into(&mut settings.irodori.url);
        settings.irodori.enabled = true;
    }
    if let Some(url) = env("MIO_TTS_URL") {
        validate_url(&url, "MIO_TTS_URL")?;
        settings.mio_tts = Some(EngineEndpoint {
            url: url.trim_end_matches('/').to_owned(),
            enabled: true,
        });
    }
    Ok(())
}

/// Loads configuration from an explicit `--config` path (must exist), or from
/// `default_path` if present, otherwise defaults. Then applies env overrides.
pub fn load<F>(explicit: Option<&Path>, default_path: &Path, env: F) -> Result<Settings, String>
where
    F: FnMut(&str) -> Option<String>,
{
    let mut settings = match explicit {
        Some(path) => read_file(path)?,
        None if default_path.exists() => read_file(default_path)?,
        None => Settings::default(),
    };
    apply_env(&mut settings, env)?;
    Ok(settings)
}

/// Reads and validates a specific configuration file (used by `--check` and `--config`).
pub fn read_file(path: &Path) -> Result<Settings, String> {
    let yaml =
        std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    parse(&yaml).map_err(|error| format!("{}: {error}", path.display()))
}

fn parse_port(value: &str) -> Result<u16, String> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(INVALID_PORT.to_owned());
    }
    value
        .parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| INVALID_PORT.to_owned())
}

fn validate_url(url: &str, field: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        || trimmed.len() <= "https://".len()
    {
        return Err(format!("{field} must be an http:// or https:// URL"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_yaml_with_both_engines() {
        let s = parse("").unwrap();
        assert_eq!(s, Settings::default());

        let s = parse(
            "port: 7863
engines:
  irodori:
    url: http://127.0.0.1:7861/
    enabled: true
  mio-tts:
    url: http://127.0.0.1:7862/
    enabled: true
",
        )
        .unwrap();
        assert_eq!(s.port, 7863);
        assert_eq!(s.irodori.url, "http://127.0.0.1:7861");
        assert!(s.irodori.enabled);
        assert_eq!(
            s.mio_tts,
            Some(EngineEndpoint {
                url: "http://127.0.0.1:7862".into(),
                enabled: true,
            })
        );
    }

    #[test]
    fn rejects_unknown_fields_and_invalid_values() {
        assert!(parse("unknown_key: 1\n").is_err(), "unknown top-level key");
        assert!(
            parse("engines:\n  typo:\n    url: http://127.0.0.1:1\n").is_err(),
            "unknown engine key"
        );
        assert!(parse("port: 0\n").is_err(), "port 0");
        assert!(
            parse("engines:\n  irodori:\n    url: ftp://127.0.0.1:7861\n").is_err(),
            "non-http url"
        );
        assert!(
            parse("engines:\n  mio-tts:\n    url: bad\n").is_err(),
            "invalid mio-tts url"
        );
    }

    #[test]
    fn env_overrides_port_and_engine_urls() {
        let mut s = Settings::default();
        apply_env(&mut s, |key| match key {
            "PORT" => Some("8080".into()),
            "IRODORI_ENGINE_URL" => Some("http://192.168.1.10:7861/".into()),
            "MIO_TTS_URL" => Some("http://192.168.1.10:7862/".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(s.port, 8080);
        assert_eq!(s.irodori.url, "http://192.168.1.10:7861");
        assert_eq!(
            s.mio_tts.as_ref().map(|m| m.url.as_str()),
            Some("http://192.168.1.10:7862")
        );

        assert!(
            apply_env(&mut s, |key| (key == "PORT").then(|| "0".into())).is_err(),
            "invalid PORT env"
        );
    }
}
