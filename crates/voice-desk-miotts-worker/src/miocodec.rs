//! Pure Rust `candle` implementation of `MioCodec-25Hz-44.1kHz-v2` (`WaveDecoder` + `GlobalEncoder`).

use std::path::Path;

use candle_core::{D, DType, Device, IndexOp as _, Module as _, Result, Tensor};
use candle_nn::{
    Conv1d, Conv1dConfig, ConvTranspose1d, ConvTranspose1dConfig, GroupNorm, LayerNorm,
    LayerNormConfig, Linear, VarBuilder, linear, linear_no_bias, ops,
};

use crate::istft::Istft;

const SSL_CONV_CONFIG: [(usize, usize); 7] =
    [(10, 5), (3, 2), (3, 2), (3, 2), (3, 2), (2, 2), (2, 2)];
const SSL_SAMPLE_RATE: usize = 16_000;
const SSL_HOP_SIZE: usize = 320;
const ATTN_QUERY_CHUNK: usize = 256;

#[derive(Clone, Debug)]
pub struct MioCodecConfig {
    pub sample_rate: usize,
    pub n_fft: usize,
    pub hop_length: usize,
    pub downsample_factor: usize,
    pub wave_upsample_factor: usize,
    pub wave_decoder_dim: usize,
    pub wave_resnet_num_blocks: usize,
    pub wave_resnet_kernel_size: usize,
    pub wave_resnet_num_groups: usize,
    pub wave_upsampler_factors: Vec<usize>,
    pub wave_upsampler_kernel_sizes: Vec<usize>,
    pub fsq_levels: Vec<u32>,
    pub prenet_dim: usize,
    pub prenet_layers: usize,
    pub prenet_heads: usize,
    pub prenet_window: usize,
    pub decoder_layers: usize,
    pub decoder_heads: usize,
    pub decoder_window: usize,
    pub global_dim: usize,
    pub global_input_channels: usize,
    pub global_backbone_dim: usize,
    pub global_intermediate_dim: usize,
    pub global_num_layers: usize,
}

impl Default for MioCodecConfig {
    fn default() -> Self {
        Self {
            sample_rate: 44_100,
            n_fft: 392,
            hop_length: 98,
            downsample_factor: 2,
            wave_upsample_factor: 2,
            wave_decoder_dim: 512,
            wave_resnet_num_blocks: 2,
            wave_resnet_kernel_size: 3,
            wave_resnet_num_groups: 32,
            wave_upsampler_factors: vec![3, 3],
            wave_upsampler_kernel_sizes: vec![9, 9],
            fsq_levels: vec![8, 8, 8, 5, 5],
            prenet_dim: 768,
            prenet_layers: 6,
            prenet_heads: 12,
            prenet_window: 65,
            decoder_layers: 8,
            decoder_heads: 8,
            decoder_window: 65,
            global_dim: 128,
            global_input_channels: 768,
            global_backbone_dim: 384,
            global_intermediate_dim: 1152,
            global_num_layers: 4,
        }
    }
}

impl MioCodecConfig {
    #[must_use]
    pub fn total_upsampler_factor(&self) -> usize {
        self.wave_upsampler_factors.iter().product::<usize>().max(1)
    }

    /// Minimum 16 kHz input length required by `WavLM` conv stack to yield `desired_output_len` frames.
    #[must_use]
    pub fn ssl_min_input_length(desired_output_len: usize) -> usize {
        let mut len = desired_output_len;
        for &(k, s) in SSL_CONV_CONFIG.iter().rev() {
            len = len.saturating_sub(1) * s + k;
        }
        len
    }

    /// Matches `MioCodecModel._calculate_original_audio_length`.
    #[must_use]
    pub fn original_audio_length(&self, token_length: usize) -> usize {
        let feature_len = token_length * self.downsample_factor;
        let ssl_samples = Self::ssl_min_input_length(feature_len);
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let samples = ((ssl_samples as f64) / (SSL_SAMPLE_RATE as f64) * (self.sample_rate as f64))
            .ceil() as usize;
        samples
    }

    /// Matches `MioCodecModel._calculate_target_stft_length` for `istft_padding == "same"`.
    #[must_use]
    pub fn target_stft_length(&self, audio_length: usize) -> usize {
        let istft_frames = audio_length / self.hop_length;
        istft_frames / self.total_upsampler_factor()
    }

    /// Matches `MioCodecModel._calculate_waveform_padding` (for `ensure_recon_length = false`).
    #[must_use]
    pub fn reference_waveform_padding(&self, audio_length: usize) -> usize {
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let expected_ssl_len = ((audio_length as f64) / (self.sample_rate as f64)
            * (SSL_SAMPLE_RATE as f64)
            / (SSL_HOP_SIZE as f64))
            .ceil() as usize;
        let required_ssl = Self::ssl_min_input_length(expected_ssl_len.max(1));
        #[allow(clippy::cast_precision_loss)]
        let required_sr =
            (required_ssl as f64) / (SSL_SAMPLE_RATE as f64) * (self.sample_rate as f64);
        #[allow(clippy::cast_precision_loss)]
        let diff = (required_sr - (audio_length as f64)) / 2.0;
        if diff <= 0.0 {
            0
        } else {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                diff.ceil() as usize
            }
        }
    }
}

// ---------------------------------------------------------------------------
// FSQ token -> content embedding decoder
// ---------------------------------------------------------------------------

struct FsqDecoder {
    levels: Vec<u32>,
    basis: Vec<u32>,
    proj_out: Linear,
}

impl FsqDecoder {
    fn load(levels: &[u32], output_dim: usize, vb: &VarBuilder<'_>) -> Result<Self> {
        let mut basis = Vec::with_capacity(levels.len());
        let mut prod = 1u32;
        for &l in levels {
            basis.push(prod);
            prod *= l;
        }
        let proj_out = linear(levels.len(), output_dim, vb.pp("proj_out"))?;
        Ok(Self {
            levels: levels.to_vec(),
            basis,
            proj_out,
        })
    }

    fn decode(&self, tokens: &[u32], device: &Device) -> Result<Tensor> {
        let dim = self.levels.len();
        let mut codes = Vec::with_capacity(tokens.len() * dim);
        for &idx in tokens {
            for d in 0..dim {
                let level = self.levels[d];
                let half_w = f32::from(u16::try_from(level / 2).unwrap_or(1));
                let non_centered =
                    f32::from(u16::try_from((idx / self.basis[d]) % level).unwrap_or(0));
                codes.push((non_centered - half_w) / half_w);
            }
        }
        let z_q = Tensor::from_vec(codes, (1, tokens.len(), dim), device)?;
        self.proj_out.forward(&z_q)
    }
}

// ---------------------------------------------------------------------------
// Interleaved RoPE + Windowed Local Attention + AdaLN-Zero Transformer
// ---------------------------------------------------------------------------

fn precompute_rope(
    head_dim: usize,
    seq_len: usize,
    theta: f64,
    device: &Device,
) -> Result<(Tensor, Tensor)> {
    let half = head_dim / 2;
    #[allow(clippy::cast_precision_loss)]
    let inv_freq: Vec<f64> = (0..half)
        .map(|i| 1.0 / theta.powf((2 * i) as f64 / (head_dim as f64)))
        .collect();
    let mut cos_vals = Vec::with_capacity(seq_len * half);
    let mut sin_vals = Vec::with_capacity(seq_len * half);
    for pos in 0..seq_len {
        #[allow(clippy::cast_precision_loss)]
        let p = pos as f64;
        for &f in &inv_freq {
            let angle = p * f;
            #[allow(clippy::cast_possible_truncation)]
            {
                cos_vals.push(angle.cos() as f32);
                sin_vals.push(angle.sin() as f32);
            }
        }
    }
    let cos = Tensor::from_vec(cos_vals, (1, seq_len, 1, half), device)?;
    let sin = Tensor::from_vec(sin_vals, (1, seq_len, 1, half), device)?;
    Ok((cos, sin))
}

/// Applies interleaved complex rotary embeddings matching `miocodec.module.transformer.apply_rotary_emb`.
fn apply_interleaved_rope(x: &Tensor, cos: &Tensor, sin: &Tensor) -> Result<Tensor> {
    let (bsz, seqlen, n_heads, head_dim) = x.dims4()?;
    let half = head_dim / 2;
    let pairs = x.reshape((bsz, seqlen, n_heads, half, 2))?;
    let x0 = pairs.i((.., .., .., .., 0))?;
    let x1 = pairs.i((.., .., .., .., 1))?;
    let out0 = (x0.broadcast_mul(cos)? - x1.broadcast_mul(sin)?)?;
    let out1 = (x0.broadcast_mul(sin)? + x1.broadcast_mul(cos)?)?;
    Tensor::stack(&[&out0, &out1], 4)?.reshape((bsz, seqlen, n_heads, head_dim))
}

fn layer_norm_no_affine(x: &Tensor, eps: f64) -> Result<Tensor> {
    let mean = x.mean_keepdim(D::Minus1)?;
    let centered = x.broadcast_sub(&mean)?;
    let var = centered.sqr()?.mean_keepdim(D::Minus1)?;
    let inv_std = (var + eps)?.sqrt()?;
    centered.broadcast_div(&inv_std)
}

struct AdaLnZero {
    eps: f64,
    return_gate: bool,
    proj: Linear,
}

impl AdaLnZero {
    fn load(
        dim: usize,
        cond_dim: usize,
        eps: f64,
        return_gate: bool,
        vb: &VarBuilder<'_>,
    ) -> Result<Self> {
        let out_dim = if return_gate { 3 * dim } else { 2 * dim };
        let proj = linear(cond_dim, out_dim, vb.pp("condition_proj.1"))?;
        Ok(Self {
            eps,
            return_gate,
            proj,
        })
    }

    fn forward(&self, x: &Tensor, condition: &Tensor) -> Result<(Tensor, Option<Tensor>)> {
        let x_norm = layer_norm_no_affine(x, self.eps)?;
        let cond_params = self.proj.forward(&ops::silu(condition)?)?;
        if self.return_gate {
            let chunks = cond_params.chunk(3, D::Minus1)?;
            let modulated = x_norm
                .broadcast_mul(&(chunks[1].clone() + 1.0)?)?
                .broadcast_add(&chunks[0])?;
            Ok((modulated, Some(chunks[2].clone())))
        } else {
            let chunks = cond_params.chunk(2, D::Minus1)?;
            let modulated = x_norm
                .broadcast_mul(&(chunks[1].clone() + 1.0)?)?
                .broadcast_add(&chunks[0])?;
            Ok((modulated, None))
        }
    }
}

enum NormLayer {
    LayerNorm(LayerNorm),
    AdaLnZero(AdaLnZero),
}

impl NormLayer {
    fn forward(&self, x: &Tensor, condition: Option<&Tensor>) -> Result<(Tensor, Option<Tensor>)> {
        match self {
            Self::LayerNorm(ln) => Ok((ln.forward(x)?, None)),
            Self::AdaLnZero(ada) => {
                let cond = condition
                    .ok_or_else(|| candle_core::Error::Msg("AdaLNZero missing condition".into()))?;
                ada.forward(x, cond)
            }
        }
    }
}

struct LocalAttention {
    wq: Linear,
    wk: Linear,
    wv: Linear,
    wo: Linear,
    n_heads: usize,
    head_dim: usize,
    scale: f64,
    window_per_side: usize,
}

impl LocalAttention {
    fn load(dim: usize, n_heads: usize, window_size: usize, vb: &VarBuilder<'_>) -> Result<Self> {
        let head_dim = dim / n_heads;
        #[allow(clippy::cast_precision_loss)]
        let scale = 1.0 / (head_dim as f64).sqrt();
        Ok(Self {
            wq: linear_no_bias(dim, dim, vb.pp("wq"))?,
            wk: linear_no_bias(dim, dim, vb.pp("wk"))?,
            wv: linear_no_bias(dim, dim, vb.pp("wv"))?,
            wo: linear_no_bias(dim, dim, vb.pp("wo"))?,
            n_heads,
            head_dim,
            scale,
            window_per_side: window_size / 2,
        })
    }

    fn forward(&self, input: &Tensor, cos: &Tensor, sin: &Tensor) -> Result<Tensor> {
        let (bsz, seqlen, dim) = input.dims3()?;
        let query = self
            .wq
            .forward(input)?
            .reshape((bsz, seqlen, self.n_heads, self.head_dim))?;
        let key = self
            .wk
            .forward(input)?
            .reshape((bsz, seqlen, self.n_heads, self.head_dim))?;
        let value = self
            .wv
            .forward(input)?
            .reshape((bsz, seqlen, self.n_heads, self.head_dim))?;

        let query = apply_interleaved_rope(&query, cos, sin)?
            .transpose(1, 2)?
            .contiguous()?;
        let key = apply_interleaved_rope(&key, cos, sin)?
            .transpose(1, 2)?
            .contiguous()?;
        let value = value.transpose(1, 2)?.contiguous()?;

        // Chunk queries so peak attention memory stays O(chunk * (chunk + 2*window)).
        let half_win = self.window_per_side;
        let device = input.device();
        let mut chunks = Vec::new();
        let mut q_start = 0usize;
        while q_start < seqlen {
            let q_end = (q_start + ATTN_QUERY_CHUNK).min(seqlen);
            let k_start = q_start.saturating_sub(half_win);
            let k_end = (q_end + half_win).min(seqlen);
            let q_len = q_end - q_start;
            let k_len = k_end - k_start;

            let q_blk = query.narrow(2, q_start, q_len)?;
            let k_blk = key.narrow(2, k_start, k_len)?;
            let v_blk = value.narrow(2, k_start, k_len)?;

            let mut scores = (q_blk.matmul(&k_blk.transpose(2, 3)?)? * self.scale)?;
            let mut mask_vals = Vec::with_capacity(q_len * k_len);
            for qi in 0..q_len {
                let q_pos = q_start + qi;
                for ki in 0..k_len {
                    let k_pos = k_start + ki;
                    if q_pos.abs_diff(k_pos) <= half_win {
                        mask_vals.push(0.0_f32);
                    } else {
                        mask_vals.push(f32::NEG_INFINITY);
                    }
                }
            }
            let mask = Tensor::from_vec(mask_vals, (1, 1, q_len, k_len), device)?;
            scores = scores.broadcast_add(&mask)?;
            let probs = ops::softmax_last_dim(&scores)?;
            chunks.push(probs.matmul(&v_blk)?);
            q_start = q_end;
        }

        let attn_out = if chunks.len() == 1 {
            chunks.remove(0)
        } else {
            Tensor::cat(&chunks, 2)?
        };
        let merged = attn_out
            .transpose(1, 2)?
            .contiguous()?
            .reshape((bsz, seqlen, dim))?;
        self.wo.forward(&merged)
    }
}

struct SwiGluFfn {
    w1: Linear,
    w2: Linear,
    w3: Linear,
}

impl SwiGluFfn {
    fn load(dim: usize, multiple_of: usize, vb: &VarBuilder<'_>) -> Result<Self> {
        let mut hidden = (2 * (4 * dim)) / 3;
        hidden = multiple_of * hidden.div_ceil(multiple_of);
        Ok(Self {
            w1: linear_no_bias(dim, hidden, vb.pp("w1"))?,
            w2: linear_no_bias(hidden, dim, vb.pp("w2"))?,
            w3: linear_no_bias(dim, hidden, vb.pp("w3"))?,
        })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let gate = ops::silu(&self.w1.forward(x)?)?;
        let val = self.w3.forward(x)?;
        self.w2.forward(&(gate * val)?)
    }
}

struct TransformerBlock {
    attention: LocalAttention,
    feed_forward: SwiGluFfn,
    attention_norm: NormLayer,
    ffn_norm: NormLayer,
}

impl TransformerBlock {
    fn load(
        dim: usize,
        n_heads: usize,
        window_size: usize,
        cond_dim: Option<usize>,
        vb: &VarBuilder<'_>,
    ) -> Result<Self> {
        let attention = LocalAttention::load(dim, n_heads, window_size, &vb.pp("attention"))?;
        let feed_forward = SwiGluFfn::load(dim, 256, &vb.pp("feed_forward"))?;
        let (attention_norm, ffn_norm) = if let Some(cd) = cond_dim {
            (
                NormLayer::AdaLnZero(AdaLnZero::load(
                    dim,
                    cd,
                    1e-5,
                    true,
                    &vb.pp("attention_norm"),
                )?),
                NormLayer::AdaLnZero(AdaLnZero::load(dim, cd, 1e-5, true, &vb.pp("ffn_norm"))?),
            )
        } else {
            let cfg = LayerNormConfig::from(1e-5);
            (
                NormLayer::LayerNorm(candle_nn::layer_norm(dim, cfg, vb.pp("attention_norm"))?),
                NormLayer::LayerNorm(candle_nn::layer_norm(dim, cfg, vb.pp("ffn_norm"))?),
            )
        };
        Ok(Self {
            attention,
            feed_forward,
            attention_norm,
            ffn_norm,
        })
    }

    fn forward(
        &self,
        x: &Tensor,
        cos: &Tensor,
        sin: &Tensor,
        condition: Option<&Tensor>,
    ) -> Result<Tensor> {
        let (normed, gate) = self.attention_norm.forward(x, condition)?;
        let attn = self.attention.forward(&normed, cos, sin)?;
        let h = match gate {
            Some(g) => (x + g.broadcast_mul(&attn)?)?,
            None => (x + attn)?,
        };
        let (ffn_normed, ffn_gate) = self.ffn_norm.forward(&h, condition)?;
        let ffn_out = self.feed_forward.forward(&ffn_normed)?;
        match ffn_gate {
            Some(g) => &h + g.broadcast_mul(&ffn_out)?,
            None => &h + ffn_out,
        }
    }
}

struct MioTransformer {
    layers: Vec<TransformerBlock>,
    norm: NormLayer,
    output_proj: Option<Linear>,
    head_dim: usize,
    rope_theta: f64,
}

impl MioTransformer {
    #[allow(clippy::too_many_arguments)]
    fn load(
        dim: usize,
        output_dim: Option<usize>,
        n_layers: usize,
        n_heads: usize,
        window_size: usize,
        cond_dim: Option<usize>,
        vb: &VarBuilder<'_>,
    ) -> Result<Self> {
        let mut layers = Vec::with_capacity(n_layers);
        for i in 0..n_layers {
            layers.push(TransformerBlock::load(
                dim,
                n_heads,
                window_size,
                cond_dim,
                &vb.pp(format!("layers.{i}")),
            )?);
        }
        let norm = if let Some(cd) = cond_dim {
            NormLayer::AdaLnZero(AdaLnZero::load(dim, cd, 1e-5, false, &vb.pp("norm"))?)
        } else {
            NormLayer::LayerNorm(candle_nn::layer_norm(
                dim,
                LayerNormConfig::from(1e-5),
                vb.pp("norm"),
            )?)
        };
        let output_proj = match output_dim {
            Some(od) => Some(linear(dim, od, vb.pp("output_proj"))?),
            None => None,
        };
        Ok(Self {
            layers,
            norm,
            output_proj,
            head_dim: dim / n_heads,
            rope_theta: 10_000.0,
        })
    }

    fn forward(&self, mut x: Tensor, condition: Option<&Tensor>) -> Result<Tensor> {
        let seqlen = x.dim(1)?;
        let (cos, sin) = precompute_rope(self.head_dim, seqlen, self.rope_theta, x.device())?;
        for layer in &self.layers {
            x = layer.forward(&x, &cos, &sin, condition)?;
        }
        let (x, _) = self.norm.forward(&x, condition)?;
        match &self.output_proj {
            Some(proj) => proj.forward(&x),
            None => Ok(x),
        }
    }
}

// ---------------------------------------------------------------------------
// ResNetStack + SnakeBeta + Weight-Normed UpSamplerBlock
// ---------------------------------------------------------------------------

struct ResNetBlock {
    norm1: GroupNorm,
    conv1: Conv1d,
    norm2: GroupNorm,
    conv2: Conv1d,
}

impl ResNetBlock {
    fn load(
        channels: usize,
        kernel_size: usize,
        num_groups: usize,
        vb: &VarBuilder<'_>,
    ) -> Result<Self> {
        let padding = (kernel_size - 1) / 2;
        let conv_cfg = Conv1dConfig {
            padding,
            ..Default::default()
        };
        let norm1 = GroupNorm::new(
            vb.get(channels, "norm1.weight")?,
            vb.get(channels, "norm1.bias")?,
            channels,
            num_groups,
            1e-6,
        )?;
        let conv1 = candle_nn::conv1d(channels, channels, kernel_size, conv_cfg, vb.pp("conv1"))?;
        let norm2 = GroupNorm::new(
            vb.get(channels, "norm2.weight")?,
            vb.get(channels, "norm2.bias")?,
            channels,
            num_groups,
            1e-6,
        )?;
        let conv2 = candle_nn::conv1d(channels, channels, kernel_size, conv_cfg, vb.pp("conv2"))?;
        Ok(Self {
            norm1,
            conv1,
            norm2,
            conv2,
        })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let h = ops::silu(&self.norm1.forward(x)?)?;
        let h = self.conv1.forward(&h)?;
        let h = ops::silu(&self.norm2.forward(&h)?)?;
        let h = self.conv2.forward(&h)?;
        x + h
    }
}

struct ResNetStack {
    blocks: Vec<ResNetBlock>,
}

impl ResNetStack {
    fn load(
        channels: usize,
        num_blocks: usize,
        kernel_size: usize,
        num_groups: usize,
        vb: &VarBuilder<'_>,
    ) -> Result<Self> {
        let mut blocks = Vec::with_capacity(num_blocks);
        for i in 0..num_blocks {
            blocks.push(ResNetBlock::load(
                channels,
                kernel_size,
                num_groups,
                &vb.pp(format!("blocks.{i}")),
            )?);
        }
        Ok(Self { blocks })
    }

    fn forward(&self, mut x: Tensor) -> Result<Tensor> {
        for block in &self.blocks {
            x = block.forward(&x)?;
        }
        Ok(x)
    }
}

struct SnakeBeta {
    alpha_exp: Tensor,
    inv_beta: Tensor,
}

impl SnakeBeta {
    fn load(channels: usize, vb: &VarBuilder<'_>) -> Result<Self> {
        let alpha = vb
            .get(channels, "alpha")?
            .reshape((1, channels, 1))?
            .exp()?;
        let beta = vb.get(channels, "beta")?.reshape((1, channels, 1))?.exp()?;
        let inv_beta = (beta + 1e-9)?.recip()?;
        Ok(Self {
            alpha_exp: alpha,
            inv_beta,
        })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let sin_sq = x.broadcast_mul(&self.alpha_exp)?.sin()?.sqr()?;
        x + sin_sq.broadcast_mul(&self.inv_beta)?
    }
}

fn load_weight_norm_conv_transpose1d(
    c_in: usize,
    c_out: usize,
    kernel_size: usize,
    stride: usize,
    padding: usize,
    vb: &VarBuilder<'_>,
) -> Result<ConvTranspose1d> {
    let weight = if vb.contains_tensor("parametrizations.weight.original0") {
        let g = vb.get((c_in, 1, 1), "parametrizations.weight.original0")?;
        let v = vb.get(
            (c_in, c_out, kernel_size),
            "parametrizations.weight.original1",
        )?;
        let norm = v
            .sqr()?
            .sum_keepdim((1, 2))?
            .sqrt()?
            .clamp(1e-12, f64::INFINITY)?;
        v.broadcast_div(&norm)?.broadcast_mul(&g)?.contiguous()?
    } else {
        vb.get((c_in, c_out, kernel_size), "weight")?
    };
    let bias = vb.get(c_out, "bias")?;
    let cfg = ConvTranspose1dConfig {
        padding,
        stride,
        ..Default::default()
    };
    Ok(ConvTranspose1d::new(weight, Some(bias), cfg))
}

struct UpSamplerStage {
    up: ConvTranspose1d,
    snake: SnakeBeta,
    resnet: ResNetBlock,
}

struct UpSamplerBlock {
    stages: Vec<UpSamplerStage>,
    out_proj: Linear,
    out_snake: SnakeBeta,
}

impl UpSamplerBlock {
    fn load(
        in_channels: usize,
        factors: &[usize],
        kernels: &[usize],
        num_groups: usize,
        vb: &VarBuilder<'_>,
    ) -> Result<Self> {
        let mut stages = Vec::with_capacity(factors.len());
        let mut c_in = in_channels;
        for (i, (&u, &k)) in factors.iter().zip(kernels.iter()).enumerate() {
            let c_out = c_in / 2;
            let up = load_weight_norm_conv_transpose1d(
                c_in,
                c_out,
                k,
                u,
                (k - u) / 2,
                &vb.pp(format!("upsample_layers.{i}")),
            )?;
            let snake = SnakeBeta::load(c_out, &vb.pp(format!("snake_activations.{i}")))?;
            let resnet = ResNetBlock::load(
                c_out,
                3,
                num_groups.min(c_out),
                &vb.pp(format!("resnet_blocks.{i}")),
            )?;
            stages.push(UpSamplerStage { up, snake, resnet });
            c_in = c_out;
        }
        let out_proj = linear(c_in, in_channels, vb.pp("out_proj"))?;
        let out_snake = SnakeBeta::load(in_channels, &vb.pp("out_snake"))?;
        Ok(Self {
            stages,
            out_proj,
            out_snake,
        })
    }

    fn forward(&self, mut x: Tensor) -> Result<Tensor> {
        for stage in &self.stages {
            x = stage.up.forward(&x)?;
            x = stage.snake.forward(&x)?;
            x = stage.resnet.forward(&x)?;
        }
        let x = self.out_proj.forward(&x.transpose(1, 2)?)?;
        let x = self.out_snake.forward(&x.transpose(1, 2)?)?;
        x.transpose(1, 2)
    }
}

/// 1D linear interpolation matching `torch.nn.functional.interpolate(mode="linear", align_corners=False)`.
fn linear_interpolate_1d(x: &Tensor, target_len: usize) -> Result<Tensor> {
    let (_b, _c, src_len) = x.dims3()?;
    if src_len == target_len {
        return Ok(x.clone());
    }
    if src_len <= 1 || target_len == 0 {
        return x.broadcast_as((x.dim(0)?, x.dim(1)?, target_len));
    }
    #[allow(clippy::cast_precision_loss)]
    let scale = (src_len as f64) / (target_len as f64);
    let mut idx0 = Vec::with_capacity(target_len);
    let mut idx1 = Vec::with_capacity(target_len);
    let mut w1 = Vec::with_capacity(target_len);
    let max_idx = src_len - 1;
    for i in 0..target_len {
        #[allow(clippy::cast_precision_loss)]
        let pos = ((i as f64 + 0.5) * scale - 0.5).clamp(0.0, max_idx as f64);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lo = pos.floor() as usize;
        let hi = (lo + 1).min(max_idx);
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        let frac = (pos - lo as f64) as f32;
        idx0.push(u32::try_from(lo).unwrap_or(0));
        idx1.push(u32::try_from(hi).unwrap_or(0));
        w1.push(frac);
    }
    let device = x.device();
    let t_idx0 = Tensor::from_vec(idx0, target_len, device)?;
    let t_idx1 = Tensor::from_vec(idx1, target_len, device)?;
    let t_w1 = Tensor::from_vec(w1, (1, 1, target_len), device)?;
    let t_w0 = (1.0 - &t_w1)?;
    let v0 = x.index_select(&t_idx0, 2)?;
    let v1 = x.index_select(&t_idx1, 2)?;
    v0.broadcast_mul(&t_w0)? + v1.broadcast_mul(&t_w1)?
}

// ---------------------------------------------------------------------------
// WaveDecoder (tokens + 128-dim speaker embedding -> 44.1 kHz waveform)
// ---------------------------------------------------------------------------

pub struct WaveDecoder {
    config: MioCodecConfig,
    device: Device,
    quantizer: FsqDecoder,
    prenet: MioTransformer,
    conv_upsample: ConvTranspose1d,
    prior_net: ResNetStack,
    decoder: MioTransformer,
    post_net: ResNetStack,
    upsampler: UpSamplerBlock,
    istft_out: Linear,
    istft: Istft,
}

impl WaveDecoder {
    pub fn load(weights_path: &Path, config: MioCodecConfig, device: &Device) -> Result<Self> {
        // SAFETY: safetensors file is read-only immutable model weights on disk.
        let vb =
            unsafe { VarBuilder::from_mmaped_safetensors(&[weights_path], DType::F32, device)? };

        let quantizer = FsqDecoder::load(
            &config.fsq_levels,
            config.prenet_dim,
            &vb.pp("local_quantizer"),
        )?;
        let prenet = MioTransformer::load(
            config.prenet_dim,
            Some(config.wave_decoder_dim),
            config.prenet_layers,
            config.prenet_heads,
            config.prenet_window,
            None,
            &vb.pp("wave_prenet"),
        )?;
        let conv_upsample = candle_nn::conv_transpose1d(
            config.wave_decoder_dim,
            config.wave_decoder_dim,
            config.wave_upsample_factor,
            ConvTranspose1dConfig {
                stride: config.wave_upsample_factor,
                ..Default::default()
            },
            vb.pp("wave_conv_upsample"),
        )?;
        let prior_net = ResNetStack::load(
            config.wave_decoder_dim,
            config.wave_resnet_num_blocks,
            config.wave_resnet_kernel_size,
            config.wave_resnet_num_groups,
            &vb.pp("wave_prior_net"),
        )?;
        let decoder = MioTransformer::load(
            config.wave_decoder_dim,
            None,
            config.decoder_layers,
            config.decoder_heads,
            config.decoder_window,
            Some(config.global_dim),
            &vb.pp("wave_decoder"),
        )?;
        let post_net = ResNetStack::load(
            config.wave_decoder_dim,
            config.wave_resnet_num_blocks,
            config.wave_resnet_kernel_size,
            config.wave_resnet_num_groups,
            &vb.pp("wave_post_net"),
        )?;
        let upsampler = UpSamplerBlock::load(
            config.wave_decoder_dim,
            &config.wave_upsampler_factors,
            &config.wave_upsampler_kernel_sizes,
            config.wave_resnet_num_groups,
            &vb.pp("wave_upsampler"),
        )?;
        let istft_out = linear(
            config.wave_decoder_dim,
            config.n_fft + 2,
            vb.pp("istft_head.out"),
        )?;
        let istft = Istft::new(config.n_fft, config.hop_length);

        Ok(Self {
            config,
            device: device.clone(),
            quantizer,
            prenet,
            conv_upsample,
            prior_net,
            decoder,
            post_net,
            upsampler,
            istft_out,
            istft,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        u32::try_from(self.config.sample_rate).unwrap_or(44_100)
    }

    pub fn config(&self) -> &MioCodecConfig {
        &self.config
    }

    /// Synthesizes 44.1 kHz mono f32 waveform from speech tokens and a 128-dim speaker embedding.
    pub fn decode(&self, tokens: &[u32], global_embedding: &[f32]) -> Result<Vec<f32>> {
        if tokens.is_empty() {
            candle_core::bail!("tokens must not be empty");
        }
        if global_embedding.len() != self.config.global_dim {
            candle_core::bail!(
                "expected {}-dim global_embedding, got {}",
                self.config.global_dim,
                global_embedding.len()
            );
        }

        let target_audio_len = self.config.original_audio_length(tokens.len());
        let stft_length = self.config.target_stft_length(target_audio_len);

        let content_emb = self.quantizer.decode(tokens, &self.device)?;
        let cond = Tensor::from_slice(
            global_embedding,
            (1, 1, self.config.global_dim),
            &self.device,
        )?;

        let x = self.prenet.forward(content_emb, None)?;
        let x = self
            .conv_upsample
            .forward(&x.transpose(1, 2)?.contiguous()?)?;
        let x = linear_interpolate_1d(&x, stft_length)?;
        let x = self.prior_net.forward(x)?;
        let x = self
            .decoder
            .forward(x.transpose(1, 2)?.contiguous()?, Some(&cond))?;
        let x = self.post_net.forward(x.transpose(1, 2)?.contiguous()?)?;
        let x = self.upsampler.forward(x)?;

        let spec = self.istft_out.forward(&x)?.transpose(1, 2)?.contiguous()?;
        let chunks = spec.chunk(2, 1)?;
        let mag = chunks[0].exp()?.clamp(0.0_f32, 100.0_f32)?;
        let phase = &chunks[1];
        let real = (&mag * phase.cos()?)?.squeeze(0)?.to_device(&Device::Cpu)?;
        let imag = (&mag * phase.sin()?)?.squeeze(0)?.to_device(&Device::Cpu)?;

        let (_, frames) = real.dims2()?;
        let real_vec: Vec<f32> = real.flatten_all()?.to_vec1()?;
        let imag_vec: Vec<f32> = imag.flatten_all()?.to_vec1()?;
        Ok(self.istft.synthesize(&real_vec, &imag_vec, frames))
    }
}

// ---------------------------------------------------------------------------
// GlobalEncoder (ConvNeXt backbone + AttentiveStatsPool -> 128-dim embedding)
// ---------------------------------------------------------------------------

struct ConvNeXtBlock {
    dwconv: Conv1d,
    norm: LayerNorm,
    pwconv1: Linear,
    pwconv2: Linear,
    gamma: Tensor,
}

impl ConvNeXtBlock {
    fn load(dim: usize, intermediate_dim: usize, vb: &VarBuilder<'_>) -> Result<Self> {
        let dwconv = candle_nn::conv1d(
            dim,
            dim,
            7,
            Conv1dConfig {
                padding: 3,
                groups: dim,
                ..Default::default()
            },
            vb.pp("dwconv"),
        )?;
        let norm = candle_nn::layer_norm(dim, LayerNormConfig::from(1e-6), vb.pp("norm"))?;
        let pwconv1 = linear(dim, intermediate_dim, vb.pp("pwconv1"))?;
        let pwconv2 = linear(intermediate_dim, dim, vb.pp("pwconv2"))?;
        let gamma = vb.get(dim, "gamma")?;
        Ok(Self {
            dwconv,
            norm,
            pwconv1,
            pwconv2,
            gamma,
        })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let h = self.dwconv.forward(x)?;
        let h = self.norm.forward(&h.transpose(1, 2)?)?;
        let h = self.pwconv1.forward(&h)?.gelu_erf()?;
        let h = self.pwconv2.forward(&h)?.broadcast_mul(&self.gamma)?;
        x + h.transpose(1, 2)?
    }
}

pub struct GlobalEncoder {
    embed: Conv1d,
    norm: LayerNorm,
    blocks: Vec<ConvNeXtBlock>,
    final_norm: LayerNorm,
    attn_conv1: Conv1d,
    attn_conv2: Conv1d,
    pool_proj: Linear,
    pool_norm: LayerNorm,
}

impl GlobalEncoder {
    pub fn load(weights_path: &Path, config: &MioCodecConfig, device: &Device) -> Result<Self> {
        // SAFETY: safetensors file is read-only immutable model weights on disk.
        let vb =
            unsafe { VarBuilder::from_mmaped_safetensors(&[weights_path], DType::F32, device)? };
        let gvb = vb.pp("global_encoder");
        let bvb = gvb.pp("backbone");
        let dim = config.global_backbone_dim;
        let embed = candle_nn::conv1d(
            config.global_input_channels,
            dim,
            7,
            Conv1dConfig {
                padding: 3,
                ..Default::default()
            },
            bvb.pp("embed"),
        )?;
        let norm = candle_nn::layer_norm(dim, LayerNormConfig::from(1e-6), bvb.pp("norm"))?;
        let mut blocks = Vec::with_capacity(config.global_num_layers);
        for i in 0..config.global_num_layers {
            blocks.push(ConvNeXtBlock::load(
                dim,
                config.global_intermediate_dim,
                &bvb.pp(format!("convnext.{i}")),
            )?);
        }
        let final_norm =
            candle_nn::layer_norm(dim, LayerNormConfig::from(1e-6), bvb.pp("final_layer_norm"))?;

        let pvb = gvb.pp("pooling");
        let attn_conv1 = candle_nn::conv1d(dim, 128, 1, Conv1dConfig::default(), pvb.pp("attn.0"))?;
        let attn_conv2 = candle_nn::conv1d(128, dim, 1, Conv1dConfig::default(), pvb.pp("attn.2"))?;
        let pool_proj = linear(dim * 2, config.global_dim, pvb.pp("proj"))?;
        let pool_norm = candle_nn::layer_norm(
            config.global_dim,
            LayerNormConfig::from(1e-5),
            pvb.pp("norm"),
        )?;

        Ok(Self {
            embed,
            norm,
            blocks,
            final_norm,
            attn_conv1,
            attn_conv2,
            pool_proj,
            pool_norm,
        })
    }

    /// Encodes `(1, T, 768)` global SSL features into a 128-dim speaker embedding vector.
    pub fn forward(&self, ssl_features: &Tensor) -> Result<Vec<f32>> {
        let x = self
            .embed
            .forward(&ssl_features.transpose(1, 2)?.contiguous()?)?;
        let mut x = self
            .norm
            .forward(&x.transpose(1, 2)?)?
            .transpose(1, 2)?
            .contiguous()?;
        for block in &self.blocks {
            x = block.forward(&x)?;
        }
        let features = self
            .final_norm
            .forward(&x.transpose(1, 2)?)?
            .transpose(1, 2)?
            .contiguous()?;

        let attn_logits = self
            .attn_conv2
            .forward(&self.attn_conv1.forward(&features)?.tanh()?)?;
        let alpha = ops::softmax(&attn_logits, 2)?;
        let mean = (&alpha * &features)?.sum(2)?;
        let mean_sq = (&alpha * features.sqr()?)?.sum(2)?;
        let residuals = (mean_sq - mean.sqr()?)?.clamp(1e-4_f32, 1e4_f32)?;
        let std = residuals.sqrt()?;

        let stats = Tensor::cat(&[&mean, &std], 1)?;
        let emb = self.pool_norm.forward(&self.pool_proj.forward(&stats)?)?;
        emb.squeeze(0)?.to_device(&Device::Cpu)?.to_vec1()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_formulas_match_miocodec_v2() {
        let cfg = MioCodecConfig::default();
        assert_eq!(
            MioCodecConfig::ssl_min_input_length(50),
            16_080,
            "50 frames = 16080 ssl samples"
        );
        let audio_len = cfg.original_audio_length(25);
        assert_eq!(audio_len, 44_321, "25 tokens -> 44321 audio samples");
        assert_eq!(
            cfg.target_stft_length(audio_len),
            50,
            "pre-upsampler stft len = 50"
        );
        assert_eq!(
            cfg.reference_waveform_padding(44_100),
            111,
            "1s padding = 111 samples"
        );
    }

    #[test]
    fn linear_interpolate_1d_matches_identity_and_resize() {
        let dev = Device::Cpu;
        let x = Tensor::from_vec(vec![0.0_f32, 1.0, 2.0, 3.0], (1, 1, 4), &dev).unwrap();
        let same = linear_interpolate_1d(&x, 4).unwrap();
        assert_eq!(
            same.flatten_all().unwrap().to_vec1::<f32>().unwrap(),
            vec![0.0, 1.0, 2.0, 3.0],
            "identity length preserves values"
        );
        let up = linear_interpolate_1d(&x, 8).unwrap();
        let vals = up.flatten_all().unwrap().to_vec1::<f32>().unwrap();
        assert_eq!(vals.len(), 8, "upsampled length");
        assert!((vals[0] - 0.0).abs() < 1e-6, "clamped left edge");
        assert!((vals[7] - 3.0).abs() < 1e-6, "clamped right edge");
    }
}
