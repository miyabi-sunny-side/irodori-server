//! Inverse STFT with `"same"` padding matching `miocodec.module.istft_head.ISTFT`.

use std::sync::Arc;

use rustfft::{Fft, FftPlanner, num_complex::Complex};

pub struct Istft {
    n_fft: usize,
    hop_length: usize,
    win_length: usize,
    window: Vec<f32>,
    ifft: Arc<dyn Fft<f32>>,
}

impl Istft {
    pub fn new(n_fft: usize, hop_length: usize) -> Self {
        let win_length = n_fft;
        // PyTorch `torch.hann_window(N)` defaults to `periodic=True`.
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        let window: Vec<f32> = (0..win_length)
            .map(|n| {
                let phase = 2.0 * std::f64::consts::PI * (n as f64) / (win_length as f64);
                (0.5 * (1.0 - phase.cos())) as f32
            })
            .collect();
        let mut planner = FftPlanner::<f32>::new();
        let ifft = planner.plan_fft_inverse(n_fft);
        Self {
            n_fft,
            hop_length,
            win_length,
            window,
            ifft,
        }
    }

    /// Synthesizes waveform from complex spectrogram frames `(real, imag)` laid out as
    /// `[n_bins, frames]` where `n_bins = n_fft / 2 + 1`.
    pub fn synthesize(&self, real: &[f32], imag: &[f32], frames: usize) -> Vec<f32> {
        let n_bins = self.n_fft / 2 + 1;
        debug_assert_eq!(
            real.len(),
            n_bins * frames,
            "real spectrogram length mismatch"
        );
        debug_assert_eq!(
            imag.len(),
            n_bins * frames,
            "imag spectrogram length mismatch"
        );
        if frames == 0 {
            return Vec::new();
        }

        let pad = (self.win_length - self.hop_length) / 2;
        let output_size = (frames - 1) * self.hop_length + self.win_length;
        let mut y = vec![0.0_f32; output_size];
        let mut env = vec![0.0_f32; output_size];
        let mut spectrum = vec![Complex::new(0.0_f32, 0.0_f32); self.n_fft];

        #[allow(clippy::cast_precision_loss)]
        let inv_n = 1.0_f32 / (self.n_fft as f32);

        for t in 0..frames {
            // Fill positive frequencies [0..n_bins].
            for (k, bin) in spectrum.iter_mut().enumerate().take(n_bins) {
                let idx = k * frames + t;
                *bin = Complex::new(real[idx], imag[idx]);
            }
            // Hermitian conjugate symmetry for real-valued inverse FFT.
            for k in 1..=(self.n_fft - n_bins) {
                let src = n_bins - 1 - k;
                spectrum[n_bins - 1 + k] = spectrum[src].conj();
            }
            self.ifft.process(&mut spectrum);

            let offset = t * self.hop_length;
            for n in 0..self.win_length {
                let w = self.window[n];
                let sample = spectrum[n].re * inv_n * w;
                y[offset + n] += sample;
                env[offset + n] += w * w;
            }
        }

        let end = output_size.saturating_sub(pad);
        let mut out = Vec::with_capacity(end.saturating_sub(pad));
        for i in pad..end {
            let denom = env[i];
            if denom > 1e-11 {
                out.push(y[i] / denom);
            } else {
                out.push(0.0);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconstructs_dc_signal_with_same_padding() {
        let n_fft = 392;
        let hop = 98;
        let istft = Istft::new(n_fft, hop);
        let frames = 20;
        let n_bins = n_fft / 2 + 1;

        // Forward STFT of a constant 1.0 signal with periodic Hann window:
        // hann[n] = 0.5 - 0.5 * cos(2*pi*n/N) => bin 0 = N/2, bin 1 = -N/4.
        let mut real = vec![0.0_f32; n_bins * frames];
        let imag = vec![0.0_f32; n_bins * frames];
        #[allow(clippy::cast_precision_loss)]
        let n_f = n_fft as f32;
        for t in 0..frames {
            real[t] = n_f * 0.5;
            real[frames + t] = -n_f * 0.25;
        }

        let wave = istft.synthesize(&real, &imag, frames);
        assert_eq!(
            wave.len(),
            frames * hop,
            "same padding outputs frames * hop"
        );
        for (idx, &v) in wave.iter().enumerate() {
            assert!((v - 1.0).abs() < 1e-5, "sample {idx} expected 1.0, got {v}");
        }
    }
}
