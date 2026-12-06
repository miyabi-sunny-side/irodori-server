//! Speaker preset storage in `.safetensors` format, legacy `.pt` migration, and safe CRUD.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Read as _},
    path::{Path, PathBuf},
};

use safetensors::{Dtype, SafeTensors, tensor::TensorView};
use serde::{Deserialize, Serialize};

pub const EMBEDDING_DIM: usize = 128;
pub const EMBEDDING_TENSOR_NAME: &str = "global_embedding";
pub const BUILTIN_PRESETS: &[&str] = &["en_female", "en_male", "jp_female", "jp_male"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetListing {
    pub presets: Vec<String>,
    pub builtin: Vec<String>,
    pub custom: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationReport {
    pub converted: Vec<String>,
    pub skipped: Vec<String>,
    pub removed_pt: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PresetError {
    InvalidId(String),
    BuiltinProtected(String),
    NotFound(String),
    InvalidEmbedding(String),
    Io(String),
}

impl std::fmt::Display for PresetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidId(msg)
            | Self::BuiltinProtected(msg)
            | Self::NotFound(msg)
            | Self::InvalidEmbedding(msg)
            | Self::Io(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for PresetError {}

#[must_use]
pub fn is_builtin(preset_id: &str) -> bool {
    BUILTIN_PRESETS.contains(&preset_id)
}

/// Validates a preset identifier so it cannot escape the presets directory.
pub fn validate_preset_id(raw: &str) -> Result<String, PresetError> {
    let cleaned = raw.trim();
    let bytes = cleaned.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-');
    if !valid {
        return Err(PresetError::InvalidId(
            "preset_id must start with an ASCII letter or digit and use only A-Z, a-z, 0-9, _, - (max 64 chars)".to_owned(),
        ));
    }
    Ok(cleaned.to_owned())
}

/// Lists all available presets (`.safetensors` and legacy `.pt`) split into builtin and custom.
#[must_use]
pub fn list_presets(presets_dir: &Path) -> PresetListing {
    let Ok(entries) = std::fs::read_dir(presets_dir) else {
        return PresetListing {
            presets: Vec::new(),
            builtin: Vec::new(),
            custom: Vec::new(),
        };
    };
    let mut names = BTreeSet::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if matches!(ext.to_ascii_lowercase().as_str(), "safetensors" | "pt")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            && validate_preset_id(stem).is_ok()
        {
            names.insert(stem.to_owned());
        }
    }
    let presets: Vec<String> = names.into_iter().collect();
    let builtin: Vec<String> = presets.iter().filter(|p| is_builtin(p)).cloned().collect();
    let custom: Vec<String> = presets.iter().filter(|p| !is_builtin(p)).cloned().collect();
    PresetListing {
        presets,
        builtin,
        custom,
    }
}

fn validate_embedding(embedding: &[f32]) -> Result<(), PresetError> {
    if embedding.len() != EMBEDDING_DIM {
        return Err(PresetError::InvalidEmbedding(format!(
            "expected {EMBEDDING_DIM}-dim embedding, got {}",
            embedding.len()
        )));
    }
    if !embedding.iter().all(|v| v.is_finite()) {
        return Err(PresetError::InvalidEmbedding(
            "embedding contains non-finite values".to_owned(),
        ));
    }
    Ok(())
}

/// Serializes a 128-dim speaker embedding to `.safetensors` bytes.
pub fn encode_safetensors(embedding: &[f32]) -> Result<Vec<u8>, PresetError> {
    validate_embedding(embedding)?;
    let mut raw = Vec::with_capacity(embedding.len() * 4);
    for &v in embedding {
        raw.extend_from_slice(&v.to_le_bytes());
    }
    let view = TensorView::new(Dtype::F32, vec![embedding.len()], &raw)
        .map_err(|e| PresetError::InvalidEmbedding(format!("tensor view error: {e}")))?;
    let mut tensors = BTreeMap::new();
    tensors.insert(EMBEDDING_TENSOR_NAME.to_owned(), view);
    safetensors::serialize(tensors, None)
        .map_err(|e| PresetError::Io(format!("failed to serialize safetensors: {e}")))
}

/// Deserializes a 128-dim speaker embedding from `.safetensors` bytes.
pub fn decode_safetensors(bytes: &[u8]) -> Result<Vec<f32>, PresetError> {
    let st = SafeTensors::deserialize(bytes)
        .map_err(|e| PresetError::InvalidEmbedding(format!("invalid safetensors: {e}")))?;
    let tensor = st
        .tensor(EMBEDDING_TENSOR_NAME)
        .or_else(|_| st.tensor("embedding"))
        .or_else(|_| {
            let first = st.names().into_iter().next().ok_or(
                safetensors::SafeTensorError::TensorNotFound(EMBEDDING_TENSOR_NAME.to_owned()),
            )?;
            st.tensor(first)
        })
        .map_err(|e| PresetError::InvalidEmbedding(format!("missing embedding tensor: {e}")))?;
    if tensor.dtype() != Dtype::F32 {
        return Err(PresetError::InvalidEmbedding(format!(
            "expected F32 embedding tensor, got {:?}",
            tensor.dtype()
        )));
    }
    let data = tensor.data();
    if data.len() != EMBEDDING_DIM * 4 {
        return Err(PresetError::InvalidEmbedding(format!(
            "expected {} bytes for embedding, got {}",
            EMBEDDING_DIM * 4,
            data.len()
        )));
    }
    let out: Vec<f32> = data
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    validate_embedding(&out)?;
    Ok(out)
}

#[derive(Clone, Copy)]
enum PtStorage {
    F32,
    F64,
    F16,
    Bf16,
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1F);
    let frac = u32::from(bits & 0x03FF);
    let out_bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            // Subnormal half-precision value.
            let mut m = frac;
            let mut e = 127u32 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x03FF) << 13)
        }
    } else if exp == 31 {
        sign | (0xFF << 23) | (frac << 13)
    } else {
        sign | ((exp + 112) << 23) | (frac << 13)
    };
    f32::from_bits(out_bits)
}

fn bf16_to_f32(bits: u16) -> f32 {
    f32::from_bits(u32::from(bits) << 16)
}

fn decode_pt_storage(raw: &[u8], storage_type: PtStorage, byteorder_big: bool) -> Vec<f32> {
    match storage_type {
        PtStorage::F32 => raw
            .chunks_exact(4)
            .map(|c| {
                let arr = [c[0], c[1], c[2], c[3]];
                if byteorder_big {
                    f32::from_be_bytes(arr)
                } else {
                    f32::from_le_bytes(arr)
                }
            })
            .collect(),
        PtStorage::F64 => raw
            .chunks_exact(8)
            .map(|c| {
                let arr = [c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]];
                let val = if byteorder_big {
                    f64::from_be_bytes(arr)
                } else {
                    f64::from_le_bytes(arr)
                };
                #[allow(clippy::cast_possible_truncation)]
                {
                    val as f32
                }
            })
            .collect(),
        PtStorage::F16 => raw
            .chunks_exact(2)
            .map(|c| {
                let bits = if byteorder_big {
                    u16::from_be_bytes([c[0], c[1]])
                } else {
                    u16::from_le_bytes([c[0], c[1]])
                };
                f16_to_f32(bits)
            })
            .collect(),
        PtStorage::Bf16 => raw
            .chunks_exact(2)
            .map(|c| {
                let bits = if byteorder_big {
                    u16::from_be_bytes([c[0], c[1]])
                } else {
                    u16::from_le_bytes([c[0], c[1]])
                };
                bf16_to_f32(bits)
            })
            .collect(),
    }
}

fn detect_pt_storage(pkl_bytes: &[u8]) -> PtStorage {
    if pkl_bytes
        .windows(b"BFloat16Storage".len())
        .any(|w| w == b"BFloat16Storage")
    {
        PtStorage::Bf16
    } else if pkl_bytes
        .windows(b"HalfStorage".len())
        .any(|w| w == b"HalfStorage")
    {
        PtStorage::F16
    } else if pkl_bytes
        .windows(b"DoubleStorage".len())
        .any(|w| w == b"DoubleStorage")
    {
        PtStorage::F64
    } else {
        PtStorage::F32
    }
}

/// Pure-Rust reader for legacy `PyTorch` `.pt` ZIP files containing a 128-dim speaker embedding tensor.
pub fn read_pt_embedding(bytes: &[u8]) -> Result<Vec<f32>, PresetError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| PresetError::InvalidEmbedding(format!("invalid .pt zip archive: {e}")))?;

    let mut pkl_bytes = Vec::new();
    let mut byteorder_big = false;
    let mut data_entries: Vec<(String, Vec<u8>)> = Vec::new();

    for idx in 0..archive.len() {
        let mut file = archive
            .by_index(idx)
            .map_err(|e| PresetError::InvalidEmbedding(format!("zip entry error: {e}")))?;
        let name = file
            .name()
            .map_err(|e| PresetError::InvalidEmbedding(format!("zip entry name error: {e}")))?
            .into_owned();
        if name.ends_with("/data.pkl") || name == "data.pkl" {
            file.read_to_end(&mut pkl_bytes)
                .map_err(|e| PresetError::Io(format!("read data.pkl: {e}")))?;
        } else if name.ends_with("/byteorder") || name == "byteorder" {
            let mut bo = String::new();
            file.read_to_string(&mut bo)
                .map_err(|e| PresetError::Io(format!("read byteorder: {e}")))?;
            byteorder_big = bo.trim().eq_ignore_ascii_case("big");
        } else if name.contains("/data/") || name.starts_with("data/") {
            let mut buf = Vec::new();
            file.read_to_end(&mut buf)
                .map_err(|e| PresetError::Io(format!("read {name}: {e}")))?;
            data_entries.push((name, buf));
        }
    }

    if data_entries.is_empty() {
        return Err(PresetError::InvalidEmbedding(
            ".pt archive contains no tensor storage".to_owned(),
        ));
    }

    let storage_type = detect_pt_storage(&pkl_bytes);
    let expected_bytes = match storage_type {
        PtStorage::F32 => EMBEDDING_DIM * 4,
        PtStorage::F64 => EMBEDDING_DIM * 8,
        PtStorage::F16 | PtStorage::Bf16 => EMBEDDING_DIM * 2,
    };

    let (_, raw) = data_entries
        .iter()
        .find(|(name, buf)| {
            (name.ends_with("/data/0") || name == "data/0") && buf.len() == expected_bytes
        })
        .or_else(|| {
            data_entries
                .iter()
                .find(|(_, buf)| buf.len() == expected_bytes)
        })
        .ok_or_else(|| {
            PresetError::InvalidEmbedding(format!(
                ".pt archive has no {expected_bytes}-byte tensor storage"
            ))
        })?;

    let values = decode_pt_storage(raw, storage_type, byteorder_big);
    validate_embedding(&values)?;
    Ok(values)
}

fn atomic_write_safetensors(
    presets_dir: &Path,
    cleaned_id: &str,
    embedding: &[f32],
) -> Result<PathBuf, PresetError> {
    std::fs::create_dir_all(presets_dir)
        .map_err(|e| PresetError::Io(format!("create presets dir: {e}")))?;
    let payload = encode_safetensors(embedding)?;
    let dest = presets_dir.join(format!("{cleaned_id}.safetensors"));
    let tmp = presets_dir.join(format!(
        ".{cleaned_id}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    if let Err(err) = std::fs::write(&tmp, &payload) {
        let _ = std::fs::remove_file(&tmp);
        return Err(PresetError::Io(format!("write temp preset: {err}")));
    }
    if let Err(err) = std::fs::rename(&tmp, &dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(PresetError::Io(format!("rename preset: {err}")));
    }
    Ok(dest)
}

/// Saves a custom speaker preset as `.safetensors` atomically. Rejects builtin presets and invalid IDs.
pub fn save_custom_preset(
    presets_dir: &Path,
    preset_id: &str,
    embedding: &[f32],
) -> Result<PathBuf, PresetError> {
    let cleaned = validate_preset_id(preset_id)?;
    if is_builtin(&cleaned) {
        return Err(PresetError::BuiltinProtected(format!(
            "既定プリセット {cleaned} は上書きできません。"
        )));
    }
    atomic_write_safetensors(presets_dir, &cleaned, embedding)
}

fn resolve_contained_file(
    presets_dir: &Path,
    filename: &str,
) -> Result<Option<PathBuf>, PresetError> {
    if !presets_dir.exists() {
        return Ok(None);
    }
    let root = presets_dir
        .canonicalize()
        .map_err(|e| PresetError::Io(format!("canonicalize presets dir: {e}")))?;
    let candidate = root.join(filename);
    if !candidate.exists() {
        return Ok(None);
    }
    let resolved = candidate
        .canonicalize()
        .map_err(|e| PresetError::Io(format!("canonicalize preset path: {e}")))?;
    if resolved.parent() != Some(root.as_path()) || !resolved.is_file() {
        return Err(PresetError::InvalidId(format!(
            "unsafe preset path: {filename}"
        )));
    }
    Ok(Some(resolved))
}

/// Loads a preset embedding (preferring `.safetensors`, falling back to legacy `.pt`).
pub fn load_preset_embedding(presets_dir: &Path, preset_id: &str) -> Result<Vec<f32>, PresetError> {
    let cleaned = validate_preset_id(preset_id)?;
    if let Some(st_path) = resolve_contained_file(presets_dir, &format!("{cleaned}.safetensors"))? {
        let bytes = std::fs::read(&st_path)
            .map_err(|e| PresetError::Io(format!("read {}: {e}", st_path.display())))?;
        return decode_safetensors(&bytes);
    }
    if let Some(pt_path) = resolve_contained_file(presets_dir, &format!("{cleaned}.pt"))? {
        let bytes = std::fs::read(&pt_path)
            .map_err(|e| PresetError::Io(format!("read {}: {e}", pt_path.display())))?;
        return read_pt_embedding(&bytes);
    }
    Err(PresetError::NotFound(format!(
        "プリセットが見つかりません: {cleaned}"
    )))
}

/// Deletes a custom preset (`.safetensors` and any legacy `.pt`). Rejects builtin presets and invalid IDs.
pub fn delete_preset(presets_dir: &Path, preset_id: &str) -> Result<PathBuf, PresetError> {
    let cleaned = validate_preset_id(preset_id)?;
    if is_builtin(&cleaned) {
        return Err(PresetError::BuiltinProtected(format!(
            "既定プリセット {cleaned} は削除できません。"
        )));
    }
    let mut removed: Option<PathBuf> = None;
    for ext in ["safetensors", "pt"] {
        if let Some(path) = resolve_contained_file(presets_dir, &format!("{cleaned}.{ext}"))? {
            std::fs::remove_file(&path)
                .map_err(|e| PresetError::Io(format!("delete {}: {e}", path.display())))?;
            if removed.is_none() {
                removed = Some(path);
            }
        }
    }
    removed.ok_or_else(|| PresetError::NotFound(format!("プリセットが見つかりません: {cleaned}")))
}

/// Converts legacy `.pt` presets under `presets_dir` to `.safetensors` atomically.
pub fn migrate_pt_presets(
    presets_dir: &Path,
    remove_pt: bool,
) -> Result<MigrationReport, PresetError> {
    let mut report = MigrationReport {
        converted: Vec::new(),
        skipped: Vec::new(),
        removed_pt: Vec::new(),
    };
    if !presets_dir.exists() {
        return Ok(report);
    }
    let mut pt_files: Vec<(String, PathBuf)> = Vec::new();
    let entries = std::fs::read_dir(presets_dir)
        .map_err(|e| PresetError::Io(format!("read presets dir: {e}")))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !ext.eq_ignore_ascii_case("pt") {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            && let Ok(cleaned) = validate_preset_id(stem)
        {
            pt_files.push((cleaned, path));
        }
    }
    pt_files.sort_by(|a, b| a.0.cmp(&b.0));

    for (id, pt_path) in pt_files {
        let st_path = presets_dir.join(format!("{id}.safetensors"));
        if st_path.exists() {
            report.skipped.push(id.clone());
            if remove_pt {
                std::fs::remove_file(&pt_path)
                    .map_err(|e| PresetError::Io(format!("remove {}: {e}", pt_path.display())))?;
                report.removed_pt.push(id);
            }
            continue;
        }
        let bytes = std::fs::read(&pt_path)
            .map_err(|e| PresetError::Io(format!("read {}: {e}", pt_path.display())))?;
        let embedding = read_pt_embedding(&bytes)?;
        let written = atomic_write_safetensors(presets_dir, &id, &embedding)?;
        // Verify round-trip before optionally removing the source .pt file.
        let verify = std::fs::read(&written)
            .map_err(|e| PresetError::Io(format!("verify {}: {e}", written.display())))?;
        let decoded = decode_safetensors(&verify)?;
        if decoded != embedding {
            return Err(PresetError::InvalidEmbedding(format!(
                "safetensors round-trip mismatch for {id}"
            )));
        }
        report.converted.push(id.clone());
        if remove_pt {
            std::fs::remove_file(&pt_path)
                .map_err(|e| PresetError::Io(format!("remove {}: {e}", pt_path.display())))?;
            report.removed_pt.push(id);
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn sample_embedding(seed: f32) -> Vec<f32> {
        (0..EMBEDDING_DIM)
            .map(|i| seed + f32::from(u16::try_from(i).unwrap()) * 0.01)
            .collect()
    }

    fn fake_pt_bytes(name: &str, values: &[f32]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zip.start_file(format!("{name}/byteorder"), opts).unwrap();
            zip.write_all(b"little").unwrap();
            zip.start_file(format!("{name}/data.pkl"), opts).unwrap();
            zip.write_all(b"ctorch\nFloatStorage\n").unwrap();
            zip.start_file(format!("{name}/data/0"), opts).unwrap();
            for v in values {
                zip.write_all(&v.to_le_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn validates_preset_ids_and_blocks_traversal() {
        assert_eq!(
            validate_preset_id("  voice_01-a  "),
            Ok("voice_01-a".to_owned()),
            "accepts valid trimmed id"
        );
        for bad in [
            "",
            "   ",
            ".",
            "..",
            "../evil",
            "a/b",
            "a\\b",
            "-leading-dash",
            "_leading_underscore",
            "日本語",
            &"a".repeat(65),
        ] {
            assert!(
                matches!(validate_preset_id(bad), Err(PresetError::InvalidId(_))),
                "must reject {bad:?}"
            );
        }
    }

    #[test]
    fn crud_protects_builtins_and_roundtrips_safetensors() {
        let dir = tempfile::tempdir().unwrap();
        let emb = sample_embedding(0.25);

        // Create builtin directly to simulate shipped presets.
        atomic_write_safetensors(dir.path(), "jp_female", &emb).unwrap();

        // Saving over builtin fails with BuiltinProtected.
        assert!(
            matches!(
                save_custom_preset(dir.path(), "jp_female", &emb),
                Err(PresetError::BuiltinProtected(_))
            ),
            "cannot overwrite builtin"
        );

        // Save custom preset.
        let path = save_custom_preset(dir.path(), "hero_voice", &emb).unwrap();
        assert!(
            path.ends_with("hero_voice.safetensors"),
            "saves .safetensors"
        );

        let listing = list_presets(dir.path());
        assert_eq!(listing.builtin, vec!["jp_female"], "builtin listed");
        assert_eq!(listing.custom, vec!["hero_voice"], "custom listed");
        assert_eq!(
            listing.presets,
            vec!["hero_voice", "jp_female"],
            "all presets sorted"
        );

        let loaded = load_preset_embedding(dir.path(), "hero_voice").unwrap();
        assert_eq!(loaded, emb, "embedding round-trips bit-for-bit");

        // Deleting builtin fails.
        assert!(
            matches!(
                delete_preset(dir.path(), "jp_female"),
                Err(PresetError::BuiltinProtected(_))
            ),
            "cannot delete builtin"
        );

        // Deleting custom succeeds, second delete returns NotFound.
        delete_preset(dir.path(), "hero_voice").unwrap();
        assert!(
            matches!(
                delete_preset(dir.path(), "hero_voice"),
                Err(PresetError::NotFound(_))
            ),
            "missing custom preset returns NotFound"
        );
    }

    #[test]
    fn rejects_symlink_escaping_presets_dir() {
        let outer = tempfile::tempdir().unwrap();
        let presets = tempfile::tempdir().unwrap();
        let outside_file = outer.path().join("secret.safetensors");
        std::fs::write(
            &outside_file,
            encode_safetensors(&sample_embedding(1.0)).unwrap(),
        )
        .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside_file, presets.path().join("escape.safetensors"))
            .unwrap();

        #[cfg(unix)]
        {
            assert!(
                matches!(
                    load_preset_embedding(presets.path(), "escape"),
                    Err(PresetError::InvalidId(_))
                ),
                "symlink outside presets dir is rejected on load"
            );
            assert!(
                matches!(
                    delete_preset(presets.path(), "escape"),
                    Err(PresetError::InvalidId(_))
                ),
                "symlink outside presets dir is rejected on delete"
            );
            assert!(outside_file.exists(), "outside file must not be deleted");
        }
    }

    #[test]
    fn migrates_legacy_pt_presets_to_safetensors() {
        let dir = tempfile::tempdir().unwrap();
        let emb = sample_embedding(-0.5);
        std::fs::write(
            dir.path().join("jp_female.pt"),
            fake_pt_bytes("jp_female", &emb),
        )
        .unwrap();

        // Can read directly from .pt even before migration.
        assert_eq!(
            load_preset_embedding(dir.path(), "jp_female").unwrap(),
            emb,
            "loads legacy .pt directly"
        );

        let report = migrate_pt_presets(dir.path(), true).unwrap();
        assert_eq!(report.converted, vec!["jp_female"], "converted jp_female");
        assert_eq!(report.removed_pt, vec!["jp_female"], "removed legacy .pt");
        assert!(
            dir.path().join("jp_female.safetensors").is_file(),
            "safetensors written"
        );
        assert!(
            !dir.path().join("jp_female.pt").exists(),
            "source .pt removed"
        );
        assert_eq!(
            load_preset_embedding(dir.path(), "jp_female").unwrap(),
            emb,
            "loads migrated safetensors identically"
        );
    }
}
