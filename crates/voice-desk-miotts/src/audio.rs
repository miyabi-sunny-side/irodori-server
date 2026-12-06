//! Pure Rust 44.1 kHz WAV encoding and reference audio decoding (Symphonia + Rubato, with short-lived ffmpeg pipe fallback).

use std::io::Cursor;

use rubato::{
    Async, FixedAsync, Resampler as _, SincInterpolationParameters, SincInterpolationType,
    WindowFunction, audioadapter_buffers::direct::InterleavedSlice,
};
use symphonia::core::{
    codecs::audio::AudioDecoderOptions,
    errors::Error as SymphoniaError,
    formats::{FormatOptions, TrackType, probe::Hint},
    io::MediaSourceStream,
    meta::MetadataOptions,
};

pub const CODEC_SAMPLE_RATE: u32 = 44_100;
pub const ALLOWED_UPLOAD_EXTS: &[&str] = &[
    ".wav", ".flac", ".ogg", ".mp3", ".m4a", ".aac", ".webm", ".opus",
];

#[derive(Debug)]
pub enum AudioError {
    BadInput(String),
    Decode(String),
}

impl std::fmt::Display for AudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadInput(msg) | Self::Decode(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for AudioError {}

/// Checks if an uploaded filename extension (when present) is in the allowed list.
pub fn validate_upload_extension(filename: Option<&str>) -> Result<(), AudioError> {
    let Some(name) = filename else {
        return Ok(());
    };
    let Some(ext) = std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
    else {
        return Ok(());
    };
    let dotted = format!(".{}", ext.to_ascii_lowercase());
    if ALLOWED_UPLOAD_EXTS.contains(&dotted.as_str()) {
        Ok(())
    } else {
        Err(AudioError::BadInput(format!(
            "未対応の音声形式です: {dotted}"
        )))
    }
}

/// Encodes mono f32 samples in `[-1.0, 1.0]` as a 16-bit PCM WAV byte vector.
#[must_use]
pub fn encode_wav_pcm16(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_bytes = u32::try_from(samples.len().saturating_mul(2)).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44 + usize::try_from(data_bytes).unwrap_or(0));
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&data_bytes.saturating_add(36).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&sample_rate.saturating_mul(2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    let max_samples = usize::try_from(data_bytes / 2).unwrap_or(samples.len());
    for &sample in samples.iter().take(max_samples) {
        let clamped = if sample.is_finite() {
            sample.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        #[allow(clippy::cast_possible_truncation)]
        let pcm = (clamped * 32767.0).round() as i16;
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    out
}

/// Decodes audio bytes via pure Rust Symphonia into mono f32 and returns `(samples, sample_rate)`.
pub fn decode_with_symphonia(
    bytes: &[u8],
    extension_hint: Option<&str>,
) -> Result<(Vec<f32>, u32), AudioError> {
    let cursor = Cursor::new(bytes.to_vec());
    let mss = MediaSourceStream::new(
        Box::new(cursor),
        symphonia::core::io::MediaSourceStreamOptions::default(),
    );
    let mut hint = Hint::new();
    if let Some(ext) = extension_hint
        .map(|e| e.trim_start_matches('.'))
        .filter(|e| !e.is_empty())
    {
        hint.with_extension(ext);
    }

    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| AudioError::Decode(format!("symphonia probe failed: {e}")))?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| AudioError::Decode("no audio track found".to_owned()))?;
    let track_id = track.id;
    let audio_params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| AudioError::Decode("missing audio codec parameters".to_owned()))?;
    let mut sample_rate = audio_params.sample_rate.unwrap_or(0);
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(audio_params, &AudioDecoderOptions::default())
        .map_err(|e| AudioError::Decode(format!("unsupported audio codec: {e}")))?;

    let mut mono = Vec::new();
    let mut scratch = Vec::<f32>::new();

    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => {
                return Err(AudioError::Decode(format!("packet read error: {err}")));
            }
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(audio_buf) => {
                let spec = audio_buf.spec();
                let channels = spec.channels().count().max(1);
                if sample_rate == 0 {
                    sample_rate = spec.rate();
                }
                let total = audio_buf.samples_interleaved();
                if total == 0 {
                    continue;
                }
                scratch.resize(total, 0.0);
                audio_buf.copy_to_slice_interleaved(&mut scratch);
                if channels == 1 {
                    mono.extend_from_slice(&scratch);
                } else {
                    #[allow(clippy::cast_precision_loss)]
                    let inv = 1.0 / (channels as f32);
                    for frame in scratch.chunks_exact(channels) {
                        let sum: f32 = frame.iter().copied().sum();
                        mono.push(sum * inv);
                    }
                }
            }
            Err(SymphoniaError::DecodeError(_)) => {}
            Err(err) => {
                return Err(AudioError::Decode(format!("decode error: {err}")));
            }
        }
    }

    if sample_rate == 0 || mono.is_empty() {
        return Err(AudioError::Decode("decoded audio is empty".to_owned()));
    }
    Ok((mono, sample_rate))
}

/// Resamples a mono f32 clip from `src_sr` to `dst_sr` using high-quality sinc resampling.
pub fn resample_mono(samples: &[f32], src_sr: u32, dst_sr: u32) -> Result<Vec<f32>, AudioError> {
    if src_sr == dst_sr || samples.is_empty() {
        return Ok(samples.to_vec());
    }
    let ratio = f64::from(dst_sr) / f64::from(src_sr);
    let params = SincInterpolationParameters {
        sinc_len: 128,
        f_cutoff: Some(0.95),
        interpolation: SincInterpolationType::Linear,
        oversampling_factor: 128,
        window: WindowFunction::BlackmanHarris2,
    };
    let chunk_size = samples.len().clamp(64, 1024);
    let mut resampler =
        Async::<f32>::new_sinc(ratio, 1.1, &params, chunk_size, 1, FixedAsync::Input)
            .map_err(|e| AudioError::Decode(format!("resampler init failed: {e}")))?;
    let input = InterleavedSlice::new(samples, 1, samples.len())
        .map_err(|e| AudioError::Decode(format!("resampler input buffer: {e}")))?;
    let output = resampler
        .process_all(&input, samples.len(), None)
        .map_err(|e| AudioError::Decode(format!("resample failed: {e}")))?;
    Ok(output.take_data())
}

/// Falls back to a short-lived `ffmpeg` pipe for formats Symphonia does not decode (e.g. Opus/WebM).
async fn decode_with_ffmpeg_pipe(
    bytes: &[u8],
    target_sr: u32,
) -> Result<(Vec<f32>, u32), AudioError> {
    use tokio::io::AsyncWriteExt as _;
    use tokio::process::Command;

    let mut child = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            "pipe:0",
            "-ac",
            "1",
            "-ar",
            &target_sr.to_string(),
            "-f",
            "wav",
            "pipe:1",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| AudioError::Decode(format!("failed to spawn ffmpeg fallback: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        let data = bytes.to_vec();
        tokio::spawn(async move {
            let _ = stdin.write_all(&data).await;
            let _ = stdin.shutdown().await;
        });
    }

    let output = child
        .wait_with_output()
        .await
        .map_err(|e| AudioError::Decode(format!("ffmpeg fallback failed: {e}")))?;
    if !output.status.success() || output.stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let detail = if stderr.is_empty() {
            "unsupported format".to_owned()
        } else {
            stderr
        };
        return Err(AudioError::BadInput(format!(
            "failed to decode reference audio: {detail}"
        )));
    }
    decode_with_symphonia(&output.stdout, Some("wav"))
}

/// Peak-normalizes waveform to `[-1, 1]` matching `miocodec.util.load_audio`.
pub fn peak_normalize(samples: &mut [f32]) {
    let max_val = samples.iter().fold(0.0_f32, |acc, &s| acc.max(s.abs()));
    let denom = max_val + 1e-8_f32;
    for s in samples {
        *s /= denom;
    }
}

/// Decodes reference audio bytes to normalized mono f32 at `target_sr`, enforcing duration limits.
pub async fn decode_reference_waveform(
    bytes: &[u8],
    extension_hint: Option<&str>,
    target_sr: u32,
    max_seconds: f64,
) -> Result<Vec<f32>, AudioError> {
    if bytes.is_empty() {
        return Err(AudioError::BadInput("参照音声が空です。".to_owned()));
    }
    let decoded = match decode_with_symphonia(bytes, extension_hint) {
        Ok(ok) => ok,
        Err(_) => decode_with_ffmpeg_pipe(bytes, target_sr).await?,
    };
    let (raw_samples, src_sr) = decoded;
    let mut samples = if src_sr == target_sr {
        raw_samples
    } else {
        resample_mono(&raw_samples, src_sr, target_sr)?
    };
    if samples.is_empty() {
        return Err(AudioError::BadInput("reference audio is empty".to_owned()));
    }
    #[allow(clippy::cast_precision_loss)]
    let duration = (samples.len() as f64) / f64::from(target_sr);
    if duration > max_seconds {
        return Err(AudioError::BadInput(format!(
            "reference audio is too long ({duration:.1}s; max {max_seconds:.0}s)"
        )));
    }
    peak_normalize(&mut samples);
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_wav_roundtrip() {
        let sr = CODEC_SAMPLE_RATE;
        let samples: Vec<f32> = (0..4410)
            .map(|i| {
                #[allow(clippy::cast_precision_loss)]
                let t = (i as f32) / (sr as f32);
                (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5
            })
            .collect();
        let wav = encode_wav_pcm16(&samples, sr);
        assert!(wav.starts_with(b"RIFF"), "RIFF header");
        assert_eq!(&wav[8..12], b"WAVE", "WAVE header");
        assert_eq!(wav.len(), 44 + samples.len() * 2, "exact PCM16 length");

        let (decoded, decoded_sr) = decode_with_symphonia(&wav, Some("wav")).unwrap();
        assert_eq!(decoded_sr, sr, "sample rate preserved");
        assert_eq!(decoded.len(), samples.len(), "sample count preserved");
        let max_err = samples
            .iter()
            .zip(&decoded)
            .fold(0.0_f32, |acc, (a, b)| acc.max((a - b).abs()));
        assert!(max_err < 1e-3, "PCM16 quantization error small: {max_err}");
    }

    #[tokio::test]
    async fn resamples_and_enforces_reference_duration() {
        // 1 second of 16 kHz sine wave -> resampled to 44.1 kHz.
        let src: Vec<f32> = (0..16_000)
            .map(|i| {
                #[allow(clippy::cast_precision_loss)]
                let t = (i as f32) / 16_000.0;
                (2.0 * std::f32::consts::PI * 220.0 * t).sin() * 0.25
            })
            .collect();
        let wav = encode_wav_pcm16(&src, 16_000);
        let resampled = decode_reference_waveform(&wav, Some("wav"), CODEC_SAMPLE_RATE, 20.0)
            .await
            .unwrap();
        assert!(
            (43_800..=44_400).contains(&resampled.len()),
            "1s resampled near 44100 samples, got {}",
            resampled.len()
        );
        let peak = resampled.iter().fold(0.0_f32, |a, &b| a.max(b.abs()));
        assert!(
            (0.95..=1.01).contains(&peak),
            "peak normalized near 1.0, got {peak}"
        );

        let too_long = decode_reference_waveform(&wav, Some("wav"), CODEC_SAMPLE_RATE, 0.5).await;
        assert!(
            matches!(too_long, Err(AudioError::BadInput(_))),
            "rejects audio exceeding max_seconds"
        );
    }

    #[test]
    fn validates_upload_extensions() {
        assert!(validate_upload_extension(None).is_ok(), "no filename ok");
        assert!(
            validate_upload_extension(Some("voice.WAV")).is_ok(),
            "case insensitive"
        );
        assert!(
            validate_upload_extension(Some("voice.opus")).is_ok(),
            "opus allowed"
        );
        assert!(
            validate_upload_extension(Some("notes.txt")).is_err(),
            "txt rejected"
        );
    }
}
