//! Model asset path resolution (`HuggingFace` cache + `PyTorch` cache) and device selection.

use std::path::{Path, PathBuf};

use candle_core::{Device, Result as CandleResult};

pub const DEFAULT_CODEC_MODEL: &str = "Aratako/MioCodec-25Hz-44.1kHz-v2";

#[derive(Clone, Debug)]
pub struct ModelPaths {
    pub codec_weights: PathBuf,
    pub codec_config: Option<PathBuf>,
    pub wavlm_weights: Option<PathBuf>,
}

fn hf_hub_cache_dir<F: Fn(&str) -> Option<String>>(env: &F) -> Option<PathBuf> {
    if let Some(dir) = env("HF_HUB_CACHE").filter(|s| !s.trim().is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(home) = env("HF_HOME").filter(|s| !s.trim().is_empty()) {
        return Some(PathBuf::from(home).join("hub"));
    }
    env("HOME")
        .filter(|s| !s.trim().is_empty())
        .map(|h| PathBuf::from(h).join(".cache/huggingface/hub"))
}

fn resolve_hf_snapshot(hub_dir: &Path, repo_id: &str) -> Option<PathBuf> {
    let repo_dir = hub_dir.join(format!("models--{}", repo_id.replace('/', "--")));
    let refs_main = repo_dir.join("refs/main");
    if let Ok(rev) = std::fs::read_to_string(&refs_main) {
        let rev = rev.trim();
        if !rev.is_empty() {
            let snap = repo_dir.join("snapshots").join(rev);
            if snap.is_dir() {
                return Some(snap);
            }
        }
    }
    let snapshots = repo_dir.join("snapshots");
    let entries = std::fs::read_dir(snapshots).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.join("model.safetensors").is_file() {
            return Some(path);
        }
    }
    None
}

fn resolve_wavlm_path<F: Fn(&str) -> Option<String>>(env: &F) -> Option<PathBuf> {
    if let Some(explicit) = env("MIOTTS_WAVLM_PATH").filter(|s| !s.trim().is_empty()) {
        return Some(PathBuf::from(explicit));
    }
    let torch_home = env("TORCH_HOME")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env("HOME")
                .filter(|s| !s.trim().is_empty())
                .map(|h| PathBuf::from(h).join(".cache/torch"))
        });
    if let Some(root) = torch_home {
        for name in ["wavlm_base_plus.safetensors", "wavlm_base_plus.pth"] {
            let candidate = root.join("hub/checkpoints").join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolves `MioCodec` `model.safetensors`, optional `config.yaml`, and optional `WavLM` weights.
pub fn resolve_model_paths() -> Result<ModelPaths, String> {
    resolve_model_paths_with(|k| std::env::var(k).ok())
}

pub fn resolve_model_paths_with<F: Fn(&str) -> Option<String>>(
    env: F,
) -> Result<ModelPaths, String> {
    let wavlm_weights = resolve_wavlm_path(&env);

    if let Some(weights) = env("MIOTTS_CODEC_WEIGHTS").filter(|s| !s.trim().is_empty()) {
        let weights_path = PathBuf::from(weights);
        let config_path = env("MIOTTS_CODEC_CONFIG")
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                let sibling = weights_path.parent()?.join("config.yaml");
                sibling.is_file().then_some(sibling)
            });
        return Ok(ModelPaths {
            codec_weights: weights_path,
            codec_config: config_path,
            wavlm_weights,
        });
    }

    if let Some(dir) = env("MIOTTS_CODEC_DIR").filter(|s| !s.trim().is_empty()) {
        let root = PathBuf::from(dir);
        let weights_path = root.join("model.safetensors");
        let config_path = root.join("config.yaml");
        return Ok(ModelPaths {
            codec_weights: weights_path,
            codec_config: config_path.is_file().then_some(config_path),
            wavlm_weights,
        });
    }

    let model_id = env("MIOTTS_CODEC_MODEL")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CODEC_MODEL.to_owned());

    let local_dir = PathBuf::from(&model_id);
    if local_dir.join("model.safetensors").is_file() {
        let cfg = local_dir.join("config.yaml");
        return Ok(ModelPaths {
            codec_weights: local_dir.join("model.safetensors"),
            codec_config: cfg.is_file().then_some(cfg),
            wavlm_weights,
        });
    }

    if let Some(hub_dir) = hf_hub_cache_dir(&env)
        && let Some(snap) = resolve_hf_snapshot(&hub_dir, &model_id)
    {
        let weights_path = snap.join("model.safetensors");
        if weights_path.is_file() {
            let cfg = snap.join("config.yaml");
            return Ok(ModelPaths {
                codec_weights: weights_path,
                codec_config: cfg.is_file().then_some(cfg),
                wavlm_weights,
            });
        }
    }

    Err(format!(
        "MioCodec weights not found for {model_id:?}; set MIOTTS_CODEC_WEIGHTS or cache model.safetensors in HuggingFace hub"
    ))
}

/// Selects the compute device (`cuda` when built with `--features cuda`, otherwise `cpu`).
pub fn select_device(requested: Option<&str>) -> CandleResult<Device> {
    let spec = requested
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    match spec.as_deref() {
        Some("cpu") => Ok(Device::Cpu),
        Some(s) if s == "cuda" || s.starts_with("cuda:") => {
            let ordinal = s
                .strip_prefix("cuda:")
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(0);
            select_cuda_or_err(ordinal)
        }
        Some(other) => candle_core::bail!("unsupported MIOTTS_DEVICE: {other}"),
        None => Ok(default_device()),
    }
}

#[cfg(feature = "cuda")]
fn select_cuda_or_err(ordinal: usize) -> CandleResult<Device> {
    Device::new_cuda(ordinal)
}

#[cfg(not(feature = "cuda"))]
fn select_cuda_or_err(_ordinal: usize) -> CandleResult<Device> {
    candle_core::bail!(
        "worker was built without --features cuda; set MIOTTS_DEVICE=cpu or rebuild with --features cuda"
    )
}

#[cfg(feature = "cuda")]
fn default_device() -> Device {
    Device::new_cuda(0).unwrap_or(Device::Cpu)
}

#[cfg(not(feature = "cuda"))]
fn default_device() -> Device {
    Device::Cpu
}

#[must_use]
pub fn device_label(device: &Device) -> &'static str {
    if device.is_cuda() { "cuda" } else { "cpu" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_hf_snapshot_from_refs_main() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("models--Aratako--MioCodec-25Hz-44.1kHz-v2");
        let snap = repo.join("snapshots/abc123");
        std::fs::create_dir_all(repo.join("refs")).unwrap();
        std::fs::create_dir_all(&snap).unwrap();
        std::fs::write(repo.join("refs/main"), "abc123\n").unwrap();
        std::fs::write(snap.join("model.safetensors"), b"stub").unwrap();
        std::fs::write(snap.join("config.yaml"), b"stub").unwrap();

        let resolved = resolve_model_paths_with(|k| match k {
            "HF_HUB_CACHE" => Some(dir.path().to_string_lossy().into_owned()),
            _ => None,
        })
        .unwrap();
        assert_eq!(
            resolved.codec_weights,
            snap.join("model.safetensors"),
            "resolved snapshot weights"
        );
        assert_eq!(
            resolved.codec_config,
            Some(snap.join("config.yaml")),
            "resolved snapshot config"
        );
    }

    #[test]
    fn selects_cpu_explicitly() {
        let dev = select_device(Some("cpu")).unwrap();
        assert_eq!(device_label(&dev), "cpu", "explicit cpu selected");
    }
}
