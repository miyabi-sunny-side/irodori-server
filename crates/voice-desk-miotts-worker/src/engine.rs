//! Lazy inference engine combining `WaveDecoder` and `WavLmGlobalExtractor` + `GlobalEncoder`.

use candle_core::{Device, Error as CandleError};
use tracing::info;

use crate::{
    miocodec::{GlobalEncoder, MioCodecConfig, WaveDecoder},
    paths::{ModelPaths, device_label},
    wavlm::WavLmGlobalExtractor,
};

pub struct MioWorkerEngine {
    paths: ModelPaths,
    config: MioCodecConfig,
    device: Device,
    decoder: Option<WaveDecoder>,
    speaker_encoder: Option<(WavLmGlobalExtractor, GlobalEncoder)>,
}

impl MioWorkerEngine {
    pub fn new(paths: ModelPaths, device: Device) -> Self {
        Self {
            paths,
            config: MioCodecConfig::default(),
            device,
            decoder: None,
            speaker_encoder: None,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        u32::try_from(self.config.sample_rate).unwrap_or(44_100)
    }

    pub fn device_name(&self) -> &'static str {
        device_label(&self.device)
    }

    fn ensure_decoder(&mut self) -> Result<&WaveDecoder, CandleError> {
        if self.decoder.is_none() {
            info!(
                device = self.device_name(),
                weights = %self.paths.codec_weights.display(),
                "loading MioCodec WaveDecoder"
            );
            let dec =
                WaveDecoder::load(&self.paths.codec_weights, self.config.clone(), &self.device)?;
            self.decoder = Some(dec);
        }
        self.decoder
            .as_ref()
            .ok_or_else(|| CandleError::Msg("decoder not initialized".into()))
    }

    fn ensure_speaker_encoder(
        &mut self,
    ) -> Result<&(WavLmGlobalExtractor, GlobalEncoder), CandleError> {
        if self.speaker_encoder.is_none() {
            let wavlm_path = self.paths.wavlm_weights.as_ref().ok_or_else(|| {
                CandleError::Msg(
                    "WavLM weights not found; set MIOTTS_WAVLM_PATH or cache ~/.cache/torch/hub/checkpoints/wavlm_base_plus.pth"
                        .into(),
                )
            })?;
            info!(
                device = self.device_name(),
                wavlm = %wavlm_path.display(),
                codec = %self.paths.codec_weights.display(),
                "loading WavLM (layers 1..2) + GlobalEncoder"
            );
            let wavlm = WavLmGlobalExtractor::load(wavlm_path, &self.device)?;
            let global =
                GlobalEncoder::load(&self.paths.codec_weights, &self.config, &self.device)?;
            self.speaker_encoder = Some((wavlm, global));
        }
        self.speaker_encoder
            .as_ref()
            .ok_or_else(|| CandleError::Msg("speaker encoder not initialized".into()))
    }

    pub fn encode_speaker(
        &mut self,
        reference_pcm: &[f32],
        sample_rate: u32,
    ) -> Result<Vec<f32>, CandleError> {
        let pad = self.config.reference_waveform_padding(reference_pcm.len());
        let (wavlm, global) = self.ensure_speaker_encoder()?;
        let ssl_features = wavlm.extract_global_features(reference_pcm, sample_rate, pad)?;
        global.forward(&ssl_features)
    }

    pub fn decode(
        &mut self,
        tokens: &[u32],
        embedding: Option<&[f32]>,
        reference: Option<(&[f32], u32)>,
    ) -> Result<(Vec<f32>, u32), CandleError> {
        let computed_emb;
        let emb_slice = if let Some(emb) = embedding {
            emb
        } else if let Some((ref_pcm, ref_sr)) = reference {
            computed_emb = self.encode_speaker(ref_pcm, ref_sr)?;
            &computed_emb
        } else {
            return Err(CandleError::Msg(
                "either embedding or reference audio is required".into(),
            ));
        };
        let dec = self.ensure_decoder()?;
        let sr = dec.sample_rate();
        let pcm = dec.decode(tokens, emb_slice)?;
        Ok((pcm, sr))
    }
}

/// Returns `true` if a `candle` error indicates CUDA out-of-memory.
#[must_use]
pub fn is_oom_error(err: &CandleError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("out of memory") || lower.contains("cuda_error_out_of_memory")
}
