//! Configuration parsing for `voice-desk-miotts` from environment variables.

use std::path::PathBuf;

use crate::models::DEFAULT_MODEL_NAME;

pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 7862;
pub const DEFAULT_LLM_BASE_URL: &str = "http://127.0.0.1:7864/v1";
pub const DEFAULT_LLM_TIMEOUT_SECS: f64 = 120.0;
pub const DEFAULT_MAX_TEXT_LENGTH: usize = 600;
pub const DEFAULT_MAX_REFERENCE_MB: usize = 20;
pub const DEFAULT_MAX_REFERENCE_SECONDS: f64 = 20.0;
pub const DEFAULT_IDLE_UNLOAD_SECONDS: f64 = 60.0;
pub const DEFAULT_GPU_GROUP: &str = "rtx3060";
pub const DEFAULT_LEASE_HOLDER: &str = "mio-tts";
pub const DEFAULT_LEASE_TTL_SECS: u64 = 300;
pub const DEFAULT_LEASE_WAIT_SECS: u64 = 120;
pub const DEFAULT_CODEC_MODEL: &str = "Aratako/MioCodec-25Hz-44.1kHz-v2";

#[derive(Clone, Debug, PartialEq)]
pub struct LlmDefaults {
    pub temperature: f64,
    pub top_p: f64,
    pub max_tokens: u32,
    pub repetition_penalty: f64,
    pub presence_penalty: f64,
    pub frequency_penalty: f64,
}

impl Default for LlmDefaults {
    fn default() -> Self {
        Self {
            temperature: 0.8,
            top_p: 1.0,
            max_tokens: 700,
            repetition_penalty: 1.0,
            presence_penalty: 0.0,
            frequency_penalty: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseConfig {
    pub router_url: String,
    pub gpu_group: String,
    pub holder: String,
    pub ttl_secs: u64,
    pub wait_secs: u64,
    pub free_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SupervisorConfig {
    pub host: String,
    pub port: u16,
    pub llm_base_url: String,
    pub llm_api_key: Option<String>,
    pub llm_timeout_secs: f64,
    pub default_model: String,
    pub codec_model: String,
    pub presets_dir: PathBuf,
    pub max_text_length: usize,
    pub max_reference_mb: usize,
    pub max_reference_seconds: f64,
    pub idle_unload_seconds: Option<f64>,
    pub llm_defaults: LlmDefaults,
    pub lease: Option<LeaseConfig>,
    pub worker_bin: PathBuf,
    pub worker_args: Vec<String>,
}

/// Parses `MIOTTS_IDLE_UNLOAD_SECONDS`: blank -> `Some(60.0)`, `off`/`none`/`false`/`<0` -> `None`, `>=0` -> `Some(secs)`.
pub fn parse_idle_unload_seconds(raw: Option<&str>) -> Result<Option<f64>, String> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Some(DEFAULT_IDLE_UNLOAD_SECONDS));
    };
    let lower = text.to_ascii_lowercase();
    if matches!(lower.as_str(), "off" | "none" | "false") {
        return Ok(None);
    }
    let val: f64 = text
        .parse()
        .map_err(|_| format!("invalid MIOTTS_IDLE_UNLOAD_SECONDS: {text:?}"))?;
    if !val.is_finite() {
        return Err(format!("invalid MIOTTS_IDLE_UNLOAD_SECONDS: {text:?}"));
    }
    if val < 0.0 {
        return Ok(None);
    }
    Ok(Some(val))
}

fn default_worker_bin() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("voice-desk-miotts-worker");
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from("voice-desk-miotts-worker")
}

fn default_presets_dir(home: Option<&str>) -> PathBuf {
    match home.filter(|h| !h.is_empty()) {
        Some(h) => PathBuf::from(h).join(".local/share/mio-tts/presets"),
        None => PathBuf::from("presets"),
    }
}

fn parse_env_f64<F: FnMut(&str) -> Option<String>>(env: &mut F, key: &str, default: f64) -> f64 {
    env(key)
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

fn parse_env_usize<F: FnMut(&str) -> Option<String>>(
    env: &mut F,
    key: &str,
    default: usize,
) -> usize {
    env(key)
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(default)
}

fn parse_env_u32<F: FnMut(&str) -> Option<String>>(env: &mut F, key: &str, default: u32) -> u32 {
    env(key)
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(default)
}

fn parse_env_u64<F: FnMut(&str) -> Option<String>>(env: &mut F, key: &str, default: u64) -> u64 {
    env(key)
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

fn parse_lease_config<F: FnMut(&str) -> Option<String>>(
    env: &mut F,
    port: u16,
) -> Option<LeaseConfig> {
    let router_url = env("COMFY_ROUTER_URL")
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())?;
    let gpu_group = env("COMFY_ROUTER_GPU_GROUP")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GPU_GROUP.to_owned());
    let holder = env("COMFY_ROUTER_LEASE_HOLDER")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_LEASE_HOLDER.to_owned());
    let ttl_secs = parse_env_u64(env, "COMFY_ROUTER_LEASE_TTL_SECS", DEFAULT_LEASE_TTL_SECS);
    let wait_secs = parse_env_u64(env, "COMFY_ROUTER_LEASE_WAIT_SECS", DEFAULT_LEASE_WAIT_SECS);
    let free_url = match env("MIOTTS_SELF_URL").map(|s| s.trim().to_owned()) {
        None => Some(format!("http://127.0.0.1:{port}/unload")),
        Some(raw) if raw.is_empty() => Some(format!("http://127.0.0.1:{port}/unload")),
        Some(raw) if matches!(raw.to_ascii_lowercase().as_str(), "off" | "none" | "false") => None,
        Some(raw) => {
            let base = raw.trim_end_matches('/');
            if base.ends_with("/unload") || base.ends_with("/free") {
                Some(base.to_owned())
            } else {
                Some(format!("{base}/unload"))
            }
        }
    };
    Some(LeaseConfig {
        router_url,
        gpu_group,
        holder,
        ttl_secs,
        wait_secs,
        free_url,
    })
}

impl SupervisorConfig {
    pub fn from_env_fn<F>(mut env: F) -> Result<Self, String>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let host = env("MIOTTS_HOST")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_HOST.to_owned());
        let port = match env("MIOTTS_PORT") {
            Some(raw) if !raw.trim().is_empty() => raw
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| format!("invalid MIOTTS_PORT: {raw:?}"))?,
            _ => DEFAULT_PORT,
        };
        let llm_base_url = env("MIOTTS_LLM_BASE_URL")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_LLM_BASE_URL.to_owned());
        let llm_api_key = env("MIOTTS_LLM_API_KEY").filter(|s| !s.trim().is_empty());
        let llm_timeout_secs =
            parse_env_f64(&mut env, "MIOTTS_LLM_TIMEOUT", DEFAULT_LLM_TIMEOUT_SECS);
        let default_model = env("MIOTTS_DEFAULT_MODEL")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL_NAME.to_owned());
        let codec_model = env("MIOTTS_CODEC_MODEL")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_CODEC_MODEL.to_owned());
        let home = env("HOME");
        let presets_dir = env("MIOTTS_PRESETS_DIR")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map_or_else(|| default_presets_dir(home.as_deref()), PathBuf::from);
        let max_text_length =
            parse_env_usize(&mut env, "MIOTTS_MAX_TEXT_LENGTH", DEFAULT_MAX_TEXT_LENGTH);
        let max_reference_mb = parse_env_usize(
            &mut env,
            "MIOTTS_MAX_REFERENCE_MB",
            DEFAULT_MAX_REFERENCE_MB,
        );
        let max_reference_seconds = parse_env_f64(
            &mut env,
            "MIOTTS_MAX_REFERENCE_SECONDS",
            DEFAULT_MAX_REFERENCE_SECONDS,
        );
        let idle_raw = env("MIOTTS_IDLE_UNLOAD_SECONDS");
        let idle_unload_seconds = parse_idle_unload_seconds(idle_raw.as_deref())?;

        let defaults = LlmDefaults::default();
        let llm_defaults = LlmDefaults {
            temperature: parse_env_f64(&mut env, "MIOTTS_LLM_TEMPERATURE", defaults.temperature),
            top_p: parse_env_f64(&mut env, "MIOTTS_LLM_TOP_P", defaults.top_p),
            max_tokens: parse_env_u32(&mut env, "MIOTTS_LLM_MAX_TOKENS", defaults.max_tokens),
            repetition_penalty: parse_env_f64(
                &mut env,
                "MIOTTS_LLM_REPETITION_PENALTY",
                defaults.repetition_penalty,
            ),
            presence_penalty: parse_env_f64(
                &mut env,
                "MIOTTS_LLM_PRESENCE_PENALTY",
                defaults.presence_penalty,
            ),
            frequency_penalty: parse_env_f64(
                &mut env,
                "MIOTTS_LLM_FREQUENCY_PENALTY",
                defaults.frequency_penalty,
            ),
        };
        let lease = parse_lease_config(&mut env, port);
        let worker_bin = env("MIOTTS_WORKER_BIN")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map_or_else(default_worker_bin, PathBuf::from);

        Ok(Self {
            host,
            port,
            llm_base_url,
            llm_api_key,
            llm_timeout_secs,
            default_model,
            codec_model,
            presets_dir,
            max_text_length,
            max_reference_mb,
            max_reference_seconds,
            idle_unload_seconds,
            llm_defaults,
            lease,
            worker_bin,
            worker_args: Vec::new(),
        })
    }

    pub fn from_env() -> Result<Self, String> {
        Self::from_env_fn(|k| std::env::var(k).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_idle_unload_seconds_variants() {
        assert_eq!(
            parse_idle_unload_seconds(None),
            Ok(Some(60.0)),
            "default 60s"
        );
        assert_eq!(
            parse_idle_unload_seconds(Some("")),
            Ok(Some(60.0)),
            "blank 60s"
        );
        assert_eq!(
            parse_idle_unload_seconds(Some("0")),
            Ok(Some(0.0)),
            "zero immediate"
        );
        assert_eq!(
            parse_idle_unload_seconds(Some("off")),
            Ok(None),
            "off disables"
        );
        assert_eq!(
            parse_idle_unload_seconds(Some("-1")),
            Ok(None),
            "negative disables"
        );
        assert!(
            parse_idle_unload_seconds(Some("NaN")).is_err(),
            "NaN rejected"
        );
    }

    #[test]
    fn parses_lease_and_self_url_from_env() {
        let cfg = SupervisorConfig::from_env_fn(|k| match k {
            "MIOTTS_PORT" => Some("7862".into()),
            "COMFY_ROUTER_URL" => Some("http://127.0.0.1:8187/".into()),
            "MIOTTS_SELF_URL" => Some("http://127.0.0.1:7862".into()),
            "MIOTTS_IDLE_UNLOAD_SECONDS" => Some("0".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(cfg.idle_unload_seconds, Some(0.0), "immediate unload");
        let lease = cfg.lease.expect("lease configured");
        assert_eq!(
            lease.router_url, "http://127.0.0.1:8187",
            "router url trimmed"
        );
        assert_eq!(
            lease.free_url.as_deref(),
            Some("http://127.0.0.1:7862/unload"),
            "appends /unload to self url"
        );
    }
}
