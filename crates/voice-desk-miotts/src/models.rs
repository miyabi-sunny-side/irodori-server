//! `MioTTS` GGUF model listing, sorting, display labeling, and default resolution.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

pub const DEFAULT_MODEL_NAME: &str = "MioTTS-1.2B-BF16.gguf";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDescriptor {
    pub id: String,
    pub label: String,
    pub default: bool,
}

fn size_note(size_tag: &str) -> Option<&'static str> {
    match size_tag {
        "0.1B" => Some("超軽量"),
        "0.4B" => Some("最速"),
        "0.6B" => Some("軽量・Apache 2.0"),
        "1.2B" => Some("標準バランス"),
        "1.7B" => Some("中規模・Apache 2.0"),
        "2.6B" => Some("高品質"),
        _ => None,
    }
}

/// Extracts the parameter size string (e.g. `"1.2"`) and float value from a model ID.
fn extract_param_size(model_id: &str) -> Option<(String, f64)> {
    let bytes = model_id.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'.' {
                let dot = i;
                i += 1;
                let frac_start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i == frac_start {
                    i = dot;
                }
            }
            if i < bytes.len() && matches!(bytes[i], b'b' | b'B') {
                let after = i + 1;
                let boundary = after == bytes.len()
                    || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
                if boundary {
                    let num_str = &model_id[start..i];
                    if let Ok(val) = num_str.parse::<f64>() {
                        return Some((num_str.to_owned(), val));
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn extract_quant(model_id: &str) -> Option<&'static str> {
    let upper = model_id.to_ascii_uppercase();
    ["BF16", "F16", "Q8_0", "Q6_K", "Q5_K_M", "Q4_K_M"]
        .into_iter()
        .find(|&token| upper.contains(token))
}

#[must_use]
pub fn format_model_label(model_id: &str) -> String {
    let Some((num, _)) = extract_param_size(model_id) else {
        return model_id.to_owned();
    };
    let size_tag = format!("{num}B");
    let quant = extract_quant(model_id);
    let base = match quant {
        Some(q) => format!("MioTTS {size_tag} ({q})"),
        None => format!("MioTTS {size_tag}"),
    };
    match size_note(&size_tag) {
        Some(note) => format!("{base} — {note}"),
        None => base,
    }
}

/// Picks the configured default model from available IDs, matching exact ID or stem without `.gguf`.
#[must_use]
pub fn pick_default_model(model_ids: &[String], configured: Option<&str>) -> Option<String> {
    if model_ids.is_empty() {
        return None;
    }
    if let Some(raw) = configured {
        let want = raw.trim();
        if !want.is_empty() {
            if let Some(exact) = model_ids.iter().find(|id| id.as_str() == want) {
                return Some(exact.clone());
            }
            let want_stem = want.strip_suffix(".gguf").unwrap_or(want);
            if let Some(by_stem) = model_ids
                .iter()
                .find(|id| id.strip_suffix(".gguf").unwrap_or(id.as_str()) == want_stem)
            {
                return Some(by_stem.clone());
            }
        }
    }
    Some(model_ids[0].clone())
}

/// Returns deduplicated model descriptors sorted by parameter size with display labels and default flag.
#[must_use]
pub fn describe_models(model_ids: &[String], default_model: Option<&str>) -> Vec<ModelDescriptor> {
    let mut seen = HashSet::new();
    let mut ordered: Vec<String> = model_ids
        .iter()
        .filter(|id| seen.insert((*id).clone()))
        .cloned()
        .collect();
    ordered.sort_by(|a, b| {
        let sa = extract_param_size(a).map_or(f64::INFINITY, |(_, v)| v);
        let sb = extract_param_size(b).map_or(f64::INFINITY, |(_, v)| v);
        sa.total_cmp(&sb)
            .then_with(|| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()))
    });
    let resolved = pick_default_model(&ordered, default_model);
    ordered
        .into_iter()
        .map(|id| {
            let is_default = resolved.as_deref() == Some(id.as_str());
            let label = format_model_label(&id);
            ModelDescriptor {
                id,
                label,
                default: is_default,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_all_six_models_and_formats_labels() {
        let ids: Vec<String> = [
            "MioTTS-2.6B-Q8_0.gguf",
            "MioTTS-0.1B-BF16.gguf",
            "MioTTS-1.2B-BF16.gguf",
            "MioTTS-0.6B-BF16.gguf",
            "MioTTS-1.7B-Q8_0.gguf",
            "MioTTS-0.4B-BF16.gguf",
            "MioTTS-1.2B-BF16.gguf",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let desc = describe_models(&ids, Some("MioTTS-1.2B-BF16"));
        assert_eq!(desc.len(), 6, "deduplicates 6 models");
        assert_eq!(desc[0].id, "MioTTS-0.1B-BF16.gguf", "0.1B first");
        assert_eq!(desc[0].label, "MioTTS 0.1B (BF16) — 超軽量", "0.1B label");
        assert_eq!(desc[3].id, "MioTTS-1.2B-BF16.gguf", "1.2B fourth");
        assert!(desc[3].default, "stem match sets default");
        assert_eq!(desc[5].id, "MioTTS-2.6B-Q8_0.gguf", "2.6B last");
        assert_eq!(desc[5].label, "MioTTS 2.6B (Q8_0) — 高品質", "2.6B label");
    }

    #[test]
    fn falls_back_to_first_model_when_default_missing() {
        let ids = vec!["custom-model".to_owned()];
        let desc = describe_models(&ids, Some("MioTTS-1.2B-BF16.gguf"));
        assert_eq!(desc.len(), 1, "one model");
        assert!(desc[0].default, "falls back to first");
        assert_eq!(desc[0].label, "custom-model", "keeps raw id when no size");
    }
}
