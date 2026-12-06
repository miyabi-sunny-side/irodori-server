//! Pure Rust `candle` implementation of `WavLM Base Plus` (layers 1 & 2) for `MioCodec` global speaker features.

use std::{collections::HashMap, path::Path};

use candle_core::{D, DType, Device, Module as _, Result, Tensor, pickle::PthTensors};
use candle_nn::{Conv1d, Conv1dConfig, GroupNorm, LayerNorm, Linear, ops};
use rubato::{
    Async, FixedAsync, Resampler as _, SincInterpolationParameters, SincInterpolationType,
    WindowFunction, audioadapter_buffers::direct::InterleavedSlice,
};

const WAVLM_CONV_LAYERS: [(usize, usize, usize, usize); 7] = [
    (1, 512, 10, 5),
    (512, 512, 3, 2),
    (512, 512, 3, 2),
    (512, 512, 3, 2),
    (512, 512, 3, 2),
    (512, 512, 2, 2),
    (512, 512, 2, 2),
];
const EMBED_DIM: usize = 768;
const NUM_HEADS: usize = 12;
const HEAD_DIM: usize = 64;
const NUM_BUCKETS: usize = 320;
const MAX_DISTANCE: usize = 800;
const POS_CONV_KERNEL: usize = 128;
const POS_CONV_GROUPS: usize = 16;
const SSL_SAMPLE_RATE: u32 = 16_000;

struct WeightStore {
    tensors: HashMap<String, Tensor>,
    device: Device,
}

impl WeightStore {
    fn load(path: &Path, needed_keys: &[String], device: &Device) -> Result<Self> {
        let mut tensors = HashMap::with_capacity(needed_keys.len());
        let is_safetensors = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("safetensors"));
        if is_safetensors {
            let loaded = candle_core::safetensors::load(path, device)?;
            for key in needed_keys {
                let t = loaded
                    .get(key)
                    .ok_or_else(|| candle_core::Error::Msg(format!("missing WavLM tensor: {key}")))?
                    .to_dtype(DType::F32)?;
                tensors.insert(key.clone(), t);
            }
        } else {
            let archive = PthTensors::new(path, None)?;
            for key in needed_keys {
                let t = archive
                    .get(key)?
                    .ok_or_else(|| candle_core::Error::Msg(format!("missing WavLM tensor: {key}")))?
                    .to_dtype(DType::F32)?
                    .to_device(device)?;
                tensors.insert(key.clone(), t);
            }
        }
        Ok(Self {
            tensors,
            device: device.clone(),
        })
    }

    fn get(&self, key: &str) -> Result<Tensor> {
        self.tensors
            .get(key)
            .cloned()
            .ok_or_else(|| candle_core::Error::Msg(format!("missing tensor: {key}")))
    }

    fn linear(&self, prefix: &str) -> Result<Linear> {
        Ok(Linear::new(
            self.get(&format!("{prefix}.weight"))?,
            Some(self.get(&format!("{prefix}.bias"))?),
        ))
    }

    fn layer_norm(&self, prefix: &str) -> Result<LayerNorm> {
        Ok(LayerNorm::new(
            self.get(&format!("{prefix}.weight"))?,
            self.get(&format!("{prefix}.bias"))?,
            1e-5,
        ))
    }
}

fn required_wavlm_keys() -> Vec<String> {
    let mut keys = vec![
        "feature_extractor.conv_layers.0.layer_norm.weight".to_owned(),
        "feature_extractor.conv_layers.0.layer_norm.bias".to_owned(),
        "encoder.feature_projection.layer_norm.weight".to_owned(),
        "encoder.feature_projection.layer_norm.bias".to_owned(),
        "encoder.feature_projection.projection.weight".to_owned(),
        "encoder.feature_projection.projection.bias".to_owned(),
        "encoder.transformer.pos_conv_embed.conv.bias".to_owned(),
        "encoder.transformer.pos_conv_embed.conv.weight_g".to_owned(),
        "encoder.transformer.pos_conv_embed.conv.weight_v".to_owned(),
        "encoder.transformer.layer_norm.weight".to_owned(),
        "encoder.transformer.layer_norm.bias".to_owned(),
        "encoder.transformer.layers.0.attention.rel_attn_embed.weight".to_owned(),
    ];
    for i in 0..7 {
        keys.push(format!("feature_extractor.conv_layers.{i}.conv.weight"));
    }
    for layer in 0..2 {
        let p = format!("encoder.transformer.layers.{layer}");
        for suffix in [
            "attention.attention.in_proj_weight",
            "attention.attention.in_proj_bias",
            "attention.attention.out_proj.weight",
            "attention.attention.out_proj.bias",
            "attention.gru_rel_pos_const",
            "attention.gru_rel_pos_linear.weight",
            "attention.gru_rel_pos_linear.bias",
            "layer_norm.weight",
            "layer_norm.bias",
            "feed_forward.intermediate_dense.weight",
            "feed_forward.intermediate_dense.bias",
            "feed_forward.output_dense.weight",
            "feed_forward.output_dense.bias",
            "final_layer_norm.weight",
            "final_layer_norm.bias",
        ] {
            keys.push(format!("{p}.{suffix}"));
        }
    }
    keys
}

struct ConvBlock {
    conv: Conv1d,
    group_norm: Option<GroupNorm>,
}

struct WavLmEncoderLayer {
    in_proj_weight: Tensor,
    in_proj_bias: Tensor,
    out_proj: Linear,
    rel_attn_embed: Option<Tensor>,
    gru_rel_pos_const: Tensor,
    gru_rel_pos_linear: Linear,
    layer_norm: LayerNorm,
    ff_inter: Linear,
    ff_out: Linear,
    final_layer_norm: LayerNorm,
}

impl WavLmEncoderLayer {
    fn load(store: &WeightStore, layer_idx: usize) -> Result<Self> {
        let p = format!("encoder.transformer.layers.{layer_idx}");
        let rel_attn_embed = if layer_idx == 0 {
            Some(store.get(&format!("{p}.attention.rel_attn_embed.weight"))?)
        } else {
            None
        };
        Ok(Self {
            in_proj_weight: store.get(&format!("{p}.attention.attention.in_proj_weight"))?,
            in_proj_bias: store.get(&format!("{p}.attention.attention.in_proj_bias"))?,
            out_proj: store.linear(&format!("{p}.attention.attention.out_proj"))?,
            rel_attn_embed,
            gru_rel_pos_const: store.get(&format!("{p}.attention.gru_rel_pos_const"))?,
            gru_rel_pos_linear: store.linear(&format!("{p}.attention.gru_rel_pos_linear"))?,
            layer_norm: store.layer_norm(&format!("{p}.layer_norm"))?,
            ff_inter: store.linear(&format!("{p}.feed_forward.intermediate_dense"))?,
            ff_out: store.linear(&format!("{p}.feed_forward.output_dense"))?,
            final_layer_norm: store.layer_norm(&format!("{p}.final_layer_norm"))?,
        })
    }

    fn compute_position_bias(&self, seq_len: usize, device: &Device) -> Result<Tensor> {
        let embed = self
            .rel_attn_embed
            .as_ref()
            .ok_or_else(|| candle_core::Error::Msg("rel_attn_embed missing on layer 0".into()))?;
        let half_buckets = NUM_BUCKETS / 2;
        let max_exact = half_buckets / 2;
        #[allow(clippy::cast_precision_loss)]
        let log_denom = ((MAX_DISTANCE as f64) / (max_exact as f64)).ln();

        let mut bucket_ids = Vec::with_capacity(seq_len * seq_len);
        for q in 0..seq_len {
            for k in 0..seq_len {
                let rel = isize::try_from(k).unwrap_or(0) - isize::try_from(q).unwrap_or(0);
                let mut bucket = if rel > 0 { half_buckets } else { 0 };
                let dist = rel.unsigned_abs();
                if dist < max_exact {
                    bucket += dist;
                } else {
                    #[allow(
                        clippy::cast_precision_loss,
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss
                    )]
                    let scaled = max_exact
                        + (((dist as f64) / (max_exact as f64)).ln() / log_denom
                            * ((half_buckets - max_exact) as f64))
                            as usize;
                    bucket += scaled.min(half_buckets - 1);
                }
                bucket_ids.push(u32::try_from(bucket).unwrap_or(0));
            }
        }
        let idx = Tensor::from_vec(bucket_ids, seq_len * seq_len, device)?;
        let values = embed
            .index_select(&idx, 0)?
            .reshape((seq_len, seq_len, NUM_HEADS))?;
        // (1, num_heads, seq_len, seq_len)
        values.permute((2, 0, 1))?.unsqueeze(0)?.contiguous()
    }

    fn forward(&self, input: &Tensor, position_bias: Option<Tensor>) -> Result<(Tensor, Tensor)> {
        let (bsz, seq_len, _) = input.dims3()?;
        let pos_bias = match position_bias {
            Some(pb) => pb,
            None => self.compute_position_bias(seq_len, input.device())?,
        };

        // Gated relative position bias (`gru_rel_pos = True`).
        let q_for_gate = input
            .reshape((bsz, seq_len, NUM_HEADS, HEAD_DIM))?
            .transpose(1, 2)?
            .contiguous()?;
        let gate_proj = self
            .gru_rel_pos_linear
            .forward(&q_for_gate)?
            .reshape((bsz, NUM_HEADS, seq_len, 2, 4))?
            .sum(D::Minus1)?;
        let gates = ops::sigmoid(&gate_proj)?.chunk(2, D::Minus1)?;
        let gate_a = &gates[0];
        let gate_b = &gates[1];
        let gate_a_1 = (gate_a
            .broadcast_mul(&(gate_b.broadcast_mul(&self.gru_rel_pos_const)? - 1.0)?)?
            + 2.0)?;
        let attn_bias = gate_a_1
            .reshape((bsz, NUM_HEADS, seq_len, 1))?
            .broadcast_mul(&pos_bias)?;

        // QKV projection (in_proj_weight: [2304, 768], in_proj_bias: [2304]).
        let qkv = input
            .broadcast_matmul(&self.in_proj_weight.t()?)?
            .broadcast_add(&self.in_proj_bias)?;
        let qkv_parts = qkv.chunk(3, D::Minus1)?;
        let query = qkv_parts[0]
            .contiguous()?
            .reshape((bsz, seq_len, NUM_HEADS, HEAD_DIM))?
            .transpose(1, 2)?
            .contiguous()?;
        let key = qkv_parts[1]
            .contiguous()?
            .reshape((bsz, seq_len, NUM_HEADS, HEAD_DIM))?
            .transpose(1, 2)?
            .contiguous()?;
        let value = qkv_parts[2]
            .contiguous()?
            .reshape((bsz, seq_len, NUM_HEADS, HEAD_DIM))?
            .transpose(1, 2)?
            .contiguous()?;

        #[allow(clippy::cast_precision_loss)]
        let scale = 1.0 / (HEAD_DIM as f64).sqrt();
        let scores = ((query.matmul(&key.transpose(2, 3)?)? * scale)? + attn_bias)?;
        let probs = ops::softmax_last_dim(&scores)?;
        let attn = probs
            .matmul(&value)?
            .transpose(1, 2)?
            .contiguous()?
            .reshape((bsz, seq_len, EMBED_DIM))?;
        let attn = self.out_proj.forward(&attn)?;

        // Post-LayerNorm (`layer_norm_first = False`).
        let hidden = self.layer_norm.forward(&(input + attn)?)?;
        let ff = self
            .ff_out
            .forward(&self.ff_inter.forward(&hidden)?.gelu_erf()?)?;
        let out = self.final_layer_norm.forward(&(&hidden + ff)?)?;
        Ok((out, pos_bias))
    }
}

/// Minimal `WavLM Base Plus` feature extractor loading only layers 0 & 1 for `MioCodec` global embeddings.
pub struct WavLmGlobalExtractor {
    device: Device,
    conv_layers: Vec<ConvBlock>,
    fp_norm: LayerNorm,
    fp_proj: Linear,
    pos_conv: Conv1d,
    pre_layer_norm: LayerNorm,
    layers: [WavLmEncoderLayer; 2],
}

impl WavLmGlobalExtractor {
    pub fn load(weights_path: &Path, device: &Device) -> Result<Self> {
        let keys = required_wavlm_keys();
        let store = WeightStore::load(weights_path, &keys, device)?;

        let mut conv_layers = Vec::with_capacity(WAVLM_CONV_LAYERS.len());
        for (i, &(_, c_out, _, stride)) in WAVLM_CONV_LAYERS.iter().enumerate() {
            let weight = store.get(&format!("feature_extractor.conv_layers.{i}.conv.weight"))?;
            let conv = Conv1d::new(
                weight,
                None,
                Conv1dConfig {
                    stride,
                    ..Default::default()
                },
            );
            let group_norm = if i == 0 {
                Some(GroupNorm::new(
                    store.get("feature_extractor.conv_layers.0.layer_norm.weight")?,
                    store.get("feature_extractor.conv_layers.0.layer_norm.bias")?,
                    c_out,
                    c_out,
                    1e-5,
                )?)
            } else {
                None
            };
            conv_layers.push(ConvBlock { conv, group_norm });
        }

        let fp_norm = store.layer_norm("encoder.feature_projection.layer_norm")?;
        let fp_proj = store.linear("encoder.feature_projection.projection")?;

        // Weight norm along dim=2 (`weight_g: [1, 1, 128]`, `weight_v: [768, 48, 128]`).
        let wg = store.get("encoder.transformer.pos_conv_embed.conv.weight_g")?;
        let wv = store.get("encoder.transformer.pos_conv_embed.conv.weight_v")?;
        let wbias = store.get("encoder.transformer.pos_conv_embed.conv.bias")?;
        let norm = wv
            .sqr()?
            .sum_keepdim((0, 1))?
            .sqrt()?
            .clamp(1e-12, f64::INFINITY)?;
        let pos_weight = wv.broadcast_div(&norm)?.broadcast_mul(&wg)?.contiguous()?;
        let pos_conv = Conv1d::new(
            pos_weight,
            Some(wbias),
            Conv1dConfig {
                padding: POS_CONV_KERNEL / 2,
                groups: POS_CONV_GROUPS,
                ..Default::default()
            },
        );

        let pre_layer_norm = store.layer_norm("encoder.transformer.layer_norm")?;
        let layer0 = WavLmEncoderLayer::load(&store, 0)?;
        let layer1 = WavLmEncoderLayer::load(&store, 1)?;

        Ok(Self {
            device: store.device,
            conv_layers,
            fp_norm,
            fp_proj,
            pos_conv,
            pre_layer_norm,
            layers: [layer0, layer1],
        })
    }

    /// Extracts `(1, T, 768)` global SSL features (mean of layers 1 and 2) from a padded 44.1 kHz (or arbitrary SR) mono waveform.
    pub fn extract_global_features(
        &self,
        waveform: &[f32],
        input_sample_rate: u32,
        pad_samples: usize,
    ) -> Result<Tensor> {
        let mut padded = Vec::with_capacity(waveform.len() + pad_samples * 2);
        padded.resize(pad_samples, 0.0_f32);
        padded.extend_from_slice(waveform);
        padded.resize(padded.len() + pad_samples, 0.0_f32);

        let wav_16k = if input_sample_rate == SSL_SAMPLE_RATE {
            padded
        } else {
            resample_to_16k(&padded, input_sample_rate)?
        };
        self.forward_16k(&wav_16k)
    }

    pub fn forward_16k(&self, wav_16k: &[f32]) -> Result<Tensor> {
        if wav_16k.len() < 400 {
            candle_core::bail!(
                "reference audio too short for WavLM ({} samples)",
                wav_16k.len()
            );
        }
        let mut x = Tensor::from_slice(wav_16k, (1, 1, wav_16k.len()), &self.device)?;
        for block in &self.conv_layers {
            x = block.conv.forward(&x)?;
            if let Some(gn) = &block.group_norm {
                x = gn.forward(&x)?;
            }
            x = x.gelu_erf()?;
        }
        let x = x.transpose(1, 2)?.contiguous()?;
        let x = self.fp_proj.forward(&self.fp_norm.forward(&x)?)?;

        let t_len = x.dim(1)?;
        let pos = self.pos_conv.forward(&x.transpose(1, 2)?.contiguous()?)?;
        let pos = pos.narrow(2, 0, t_len)?.gelu_erf()?.transpose(1, 2)?;
        let x = self.pre_layer_norm.forward(&(x + pos)?)?;

        let (feat1, pos_bias) = self.layers[0].forward(&x, None)?;
        let (feat2, _) = self.layers[1].forward(&feat1, Some(pos_bias))?;
        (&feat1 + &feat2)? * 0.5
    }
}

fn resample_to_16k(samples: &[f32], src_sr: u32) -> Result<Vec<f32>> {
    let ratio = f64::from(SSL_SAMPLE_RATE) / f64::from(src_sr);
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
            .map_err(|e| candle_core::Error::Msg(format!("rubato init: {e}")))?;
    let input = InterleavedSlice::new(samples, 1, samples.len())
        .map_err(|e| candle_core::Error::Msg(format!("rubato input: {e}")))?;
    let output = resampler
        .process_all(&input, samples.len(), None)
        .map_err(|e| candle_core::Error::Msg(format!("rubato process: {e}")))?;
    Ok(output.take_data())
}
