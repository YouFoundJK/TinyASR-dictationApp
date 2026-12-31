//! Pure-Rust frequency-domain acoustic echo canceller (two-path overlap-save PBFDAF)
//! plus a 16-subband residual echo suppressor and lock-free SPSC loopback ring.
//!
//! Zero external crates, zero `unsafe`, ~132 KB filter state, zero steady-state heap
//! allocations, and zero FFT CPU when speakers are silent.

use std::f32::consts::PI;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

pub const AEC_HOP: usize = 256; // 16 ms @ 16 kHz (CHUNK_SAMPLES = 512 = 2 * AEC_HOP)
pub const FFT_LEN: usize = 512;
pub const BINS: usize = FFT_LEN / 2 + 1; // 257
pub const NUM_PARTITIONS: usize = 20; // 20 * 256 = 5120 samples = 320 ms echo tail
pub const NUM_BANDS: usize = 16;

/// Perceptual subband edges across positive FFT bins `1..257` (31.25 Hz/bin @ 16 kHz).
pub const BAND_EDGES: [usize; NUM_BANDS + 1] = [
    1, 4, 8, 12, 16, 24, 32, 44, 56, 72, 88, 108, 128, 156, 184, 216, 257,
];

/// Scales one-sided windowed power spectrum bins so `sum_b P[b] == rms^2`.
/// For `win[n] = sin(pi*(n+0.5)/512)`: `sum(win^2) = 256`, one-sided factor = 2,
/// and `N = 512`, giving `1 / (N * sum(win^2) / 2) = 1 / 65536`.
const NORM_POW: f32 = 1.0 / 65536.0;
/// Scales one-sided unwindowed power spectrum bins so `sum_b P[b] == mean(x_win^2)`.
const NORM_POW_UNWIN: f32 = 1.0 / 131072.0;

const SPK_ACTIVE_RMS: f32 = 0.003;
const NLMS_STEP: f32 = 0.5;
const NLMS_LEAK: f32 = 0.99995;
const NLMS_REG: f32 = 1e-4;
const INIT_COUPLING: f32 = 0.12; // ~0.35x amplitude coupling prior

/// Lock-free single-producer single-consumer sample ring for WASAPI loopback audio.
/// Drops newest samples on overflow rather than blocking or allocating in the audio callback.
pub struct SpkSampleRing {
    buf: Box<[AtomicU32]>,
    mask: usize,
    write_pos: AtomicUsize,
    read_pos: AtomicUsize,
}

impl SpkSampleRing {
    pub fn new(sample_rate: u32) -> Self {
        let cap = (sample_rate as usize)
            .next_power_of_two()
            .clamp(16_384, 131_072);
        let mut v = Vec::with_capacity(cap);
        for _ in 0..cap {
            v.push(AtomicU32::new(0));
        }
        Self {
            buf: v.into_boxed_slice(),
            mask: cap - 1,
            write_pos: AtomicUsize::new(0),
            read_pos: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub fn push_sample(&self, s: f32) -> bool {
        let w = self.write_pos.load(Ordering::Relaxed);
        let r = self.read_pos.load(Ordering::Acquire);
        if w.wrapping_sub(r) >= self.buf.len() {
            return false;
        }
        let clean = if s.is_finite() { s } else { 0.0 };
        self.buf[w & self.mask].store(clean.to_bits(), Ordering::Relaxed);
        self.write_pos.store(w.wrapping_add(1), Ordering::Release);
        true
    }

    pub fn push_mono_f32(&self, data: &[f32], channels: usize) -> f32 {
        if data.is_empty() {
            return 0.0;
        }
        let mut sum_sq = 0.0f32;
        let mut count = 0usize;
        if channels <= 1 {
            for &s in data {
                if s.is_finite() {
                    sum_sq += s * s;
                    count += 1;
                    let _ = self.push_sample(s);
                } else {
                    let _ = self.push_sample(0.0);
                }
            }
        } else {
            let inv = 1.0 / channels as f32;
            for frame in data.chunks_exact(channels) {
                let s = frame.iter().copied().sum::<f32>() * inv;
                if s.is_finite() {
                    sum_sq += s * s;
                    count += 1;
                    let _ = self.push_sample(s);
                } else {
                    let _ = self.push_sample(0.0);
                }
            }
        }
        if count > 0 {
            (sum_sq / count as f32).sqrt()
        } else {
            0.0
        }
    }

    pub fn push_mono_i16(&self, data: &[i16], channels: usize) -> f32 {
        if data.is_empty() {
            return 0.0;
        }
        let scale = 1.0 / (i16::MAX as f32 + 1.0);
        let mut sum_sq = 0.0f32;
        let mut count = 0usize;
        if channels <= 1 {
            for &raw in data {
                let s = raw as f32 * scale;
                sum_sq += s * s;
                count += 1;
                let _ = self.push_sample(s);
            }
        } else {
            let inv = scale / channels as f32;
            for frame in data.chunks_exact(channels) {
                let s = frame.iter().map(|&r| r as f32).sum::<f32>() * inv;
                sum_sq += s * s;
                count += 1;
                let _ = self.push_sample(s);
            }
        }
        if count > 0 {
            (sum_sq / count as f32).sqrt()
        } else {
            0.0
        }
    }

    pub fn push_mono_u16(&self, data: &[u16], channels: usize) -> f32 {
        if data.is_empty() {
            return 0.0;
        }
        let scale = 1.0 / 32768.0;
        let mut sum_sq = 0.0f32;
        let mut count = 0usize;
        if channels <= 1 {
            for &raw in data {
                let s = (raw as f32 - 32768.0) * scale;
                sum_sq += s * s;
                count += 1;
                let _ = self.push_sample(s);
            }
        } else {
            let inv = scale / channels as f32;
            for frame in data.chunks_exact(channels) {
                let s = frame.iter().map(|&r| r as f32 - 32768.0).sum::<f32>() * inv;
                sum_sq += s * s;
                count += 1;
                let _ = self.push_sample(s);
            }
        }
        if count > 0 {
            (sum_sq / count as f32).sqrt()
        } else {
            0.0
        }
    }

    pub fn drain_into(&self, out: &mut Vec<f32>) -> usize {
        let mut r = self.read_pos.load(Ordering::Relaxed);
        let w = self.write_pos.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r);
        if avail == 0 {
            return 0;
        }
        out.reserve(avail);
        for _ in 0..avail {
            let bits = self.buf[r & self.mask].load(Ordering::Relaxed);
            out.push(f32::from_bits(bits));
            r = r.wrapping_add(1);
        }
        self.read_pos.store(r, Ordering::Release);
        avail
    }

    #[allow(dead_code)]
    pub fn clear(&self) {
        let w = self.write_pos.load(Ordering::Acquire);
        self.read_pos.store(w, Ordering::Release);
    }
}

/// Exact 512-point real FFT / IFFT using a 256-point complex radix-2 FFT.
struct Rfft512 {
    /// Twiddle factors for 512-point DFT: `(cos(-2*pi*k/512), sin(-2*pi*k/512))` for `k in 0..256`.
    tw: [(f32, f32); FFT_LEN / 2],
    /// Princen-Bradley sine window (`win[n]^2 + win[n + 256]^2 == 1.0`).
    win: [f32; FFT_LEN],
}

impl Rfft512 {
    fn new() -> Self {
        let mut tw = [(0.0f32, 0.0f32); FFT_LEN / 2];
        for (k, slot) in tw.iter_mut().enumerate() {
            let a = -2.0 * core::f64::consts::PI * k as f64 / FFT_LEN as f64;
            *slot = (a.cos() as f32, a.sin() as f32);
        }
        let mut win = [0.0f32; FFT_LEN];
        for (n, slot) in win.iter_mut().enumerate() {
            *slot = (PI * (n as f32 + 0.5) / FFT_LEN as f32).sin();
        }
        Self { tw, win }
    }

    fn fft_256(&self, re: &mut [f32; FFT_LEN / 2], im: &mut [f32; FFT_LEN / 2]) {
        const H: usize = FFT_LEN / 2;
        let mut j = 0usize;
        for i in 1..H {
            let mut bit = H >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j |= bit;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2usize;
        while len <= H {
            let step = FFT_LEN / len;
            for s in (0..H).step_by(len) {
                for k in 0..len / 2 {
                    let (c, d) = self.tw[k * step];
                    let (a, b) = (s + k, s + k + len / 2);
                    let (xr, xi) = (re[b] * c - im[b] * d, re[b] * d + im[b] * c);
                    re[b] = re[a] - xr;
                    im[b] = im[a] - xi;
                    re[a] += xr;
                    im[a] += xi;
                }
            }
            len <<= 1;
        }
    }

    fn rfft(&self, input: &[f32; FFT_LEN], out: &mut [(f32, f32); BINS]) {
        const H: usize = FFT_LEN / 2;
        let mut re = [0.0f32; H];
        let mut im = [0.0f32; H];
        for m in 0..H {
            re[m] = input[2 * m];
            im[m] = input[2 * m + 1];
        }
        self.fft_256(&mut re, &mut im);
        out[0] = (re[0] + im[0], 0.0);
        out[H] = (re[0] - im[0], 0.0);
        for k in 1..H {
            let nk = H - k;
            let (zr, zi) = (re[k], im[k]);
            let (znr, zni) = (re[nk], im[nk]);
            let er = 0.5 * (zr + znr);
            let ei = 0.5 * (zi - zni);
            let or = 0.5 * (zi + zni);
            let oi = 0.5 * (znr - zr);
            let (c, s) = self.tw[k];
            let tr = or * c - oi * s;
            let ti = or * s + oi * c;
            out[k] = (er + tr, ei + ti);
        }
    }

    fn irfft(&self, spec: &[(f32, f32); BINS], out: &mut [f32; FFT_LEN]) {
        const H: usize = FFT_LEN / 2;
        let mut re = [0.0f32; H];
        let mut im = [0.0f32; H];
        re[0] = 0.5 * (spec[0].0 + spec[H].0);
        im[0] = 0.5 * (spec[0].0 - spec[H].0);
        for k in 1..H {
            let nk = H - k;
            let (sr, si) = spec[k];
            let (snr, sni) = spec[nk];
            let er = 0.5 * (sr + snr);
            let ei = 0.5 * (si - sni);
            let tr = 0.5 * (sr - snr);
            let ti = 0.5 * (si + sni);
            let (c, s) = self.tw[k];
            let or = tr * c + ti * s;
            let oi = ti * c - tr * s;
            re[k] = er - oi;
            im[k] = ei + or;
        }
        // Inverse 256-point complex FFT: conjugate -> forward FFT -> conjugate * (1/256).
        for v in &mut im {
            *v = -*v;
        }
        self.fft_256(&mut re, &mut im);
        let inv_h = 1.0 / H as f32;
        for m in 0..H {
            out[2 * m] = re[m] * inv_h;
            out[2 * m + 1] = -im[m] * inv_h;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AecMetrics {
    pub raw_mic_rms: f32,
    pub lin_rms: f32,
    pub clean_rms: f32,
    pub spk_rms: f32,
    pub spk_env: f32,
    pub erle_db: f32,
    pub nearend_bands: u8,
}

impl AecMetrics {
    #[inline]
    pub fn nearend_dominant(&self) -> bool {
        self.clean_rms >= self.raw_mic_rms * 0.42 && self.nearend_bands >= 3
    }
}

#[inline]
fn rms_slice(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0f32;
    for &s in x {
        sum_sq += s * s;
    }
    (sum_sq / x.len() as f32).sqrt()
}

#[inline]
fn mean_sq_slice(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0f32;
    for &s in x {
        sum_sq += s * s;
    }
    sum_sq / x.len() as f32
}

#[inline]
fn compute_band_powers(spec: &[(f32, f32); BINS], scale: f32, out: &mut [f32; NUM_BANDS]) {
    for b in 0..NUM_BANDS {
        let lo = BAND_EDGES[b];
        let hi = BAND_EDGES[b + 1];
        let mut sum = 0.0f32;
        for &(re, im) in &spec[lo..hi] {
            sum += re * re + im * im;
        }
        out[b] = sum * scale;
    }
}

/// Two-path overlap-save Partitioned Block Frequency-Domain Adaptive Filter (PBFDAF)
/// paired with a 16-subband Residual Echo Suppressor (RES).
pub struct AecProcessor {
    fft: Rfft512,
    x_hist: Vec<[(f32, f32); BINS]>,
    w_fg: Vec<[(f32, f32); BINS]>,
    w_bg: Vec<[(f32, f32); BINS]>,
    head: usize,
    constraint_idx: usize,
    bg_better: u8,
    bg_worse: u8,
    spk_band_hist: [[f32; NUM_BANDS]; NUM_PARTITIONS],
    spk_rms_hist: [f32; NUM_PARTITIONS],
    raw_band_coupling: [f32; NUM_BANDS],
    res_band_coupling: [f32; NUM_BANDS],
    prev_s_res: [f32; NUM_BANDS],
    band_gain: [f32; NUM_BANDS],
    prev_spk: [f32; AEC_HOP],
    prev_e_lin: [f32; AEC_HOP],
    prev_d_rem: [f32; AEC_HOP],
    prev_mic_ola: [f32; AEC_HOP],
    ola_tail: [f32; AEC_HOP],
    was_active: bool,
    fg_promoted: bool,
}

impl Default for AecProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl AecProcessor {
    pub fn new() -> Self {
        let zero_spec = [(0.0f32, 0.0f32); BINS];
        Self {
            fft: Rfft512::new(),
            x_hist: vec![zero_spec; NUM_PARTITIONS],
            w_fg: vec![zero_spec; NUM_PARTITIONS],
            w_bg: vec![zero_spec; NUM_PARTITIONS],
            head: 0,
            constraint_idx: 0,
            bg_better: 0,
            bg_worse: 0,
            spk_band_hist: [[0.0; NUM_BANDS]; NUM_PARTITIONS],
            spk_rms_hist: [0.0; NUM_PARTITIONS],
            raw_band_coupling: [INIT_COUPLING; NUM_BANDS],
            res_band_coupling: [INIT_COUPLING; NUM_BANDS],
            prev_s_res: [0.0; NUM_BANDS],
            band_gain: [1.0; NUM_BANDS],
            prev_spk: [0.0; AEC_HOP],
            prev_e_lin: [0.0; AEC_HOP],
            prev_d_rem: [0.0; AEC_HOP],
            prev_mic_ola: [0.0; AEC_HOP],
            ola_tail: [0.0; AEC_HOP],
            was_active: false,
            fg_promoted: false,
        }
    }

    pub fn reset(&mut self) {
        let zero_spec = [(0.0f32, 0.0f32); BINS];
        for p in &mut self.x_hist {
            *p = zero_spec;
        }
        for p in &mut self.w_fg {
            *p = zero_spec;
        }
        for p in &mut self.w_bg {
            *p = zero_spec;
        }
        self.head = 0;
        self.constraint_idx = 0;
        self.bg_better = 0;
        self.bg_worse = 0;
        self.spk_band_hist = [[0.0; NUM_BANDS]; NUM_PARTITIONS];
        self.spk_rms_hist = [0.0; NUM_PARTITIONS];
        self.raw_band_coupling = [INIT_COUPLING; NUM_BANDS];
        self.res_band_coupling = [INIT_COUPLING; NUM_BANDS];
        self.prev_s_res = [0.0; NUM_BANDS];
        self.band_gain = [1.0; NUM_BANDS];
        self.prev_spk = [0.0; AEC_HOP];
        self.prev_e_lin = [0.0; AEC_HOP];
        self.prev_d_rem = [0.0; AEC_HOP];
        self.prev_mic_ola = [0.0; AEC_HOP];
        self.ola_tail = [0.0; AEC_HOP];
        self.was_active = false;
        self.fg_promoted = false;
    }

    fn process_hop(
        &mut self,
        mic_hop_in: &[f32],
        spk_hop_in: &[f32],
        speaking_hint: bool,
        out_hop: &mut [f32],
    ) -> (f32, f32, f32, f32, f32, u8) {
        let mut mic_hop = [0.0f32; AEC_HOP];
        let mut spk_hop = [0.0f32; AEC_HOP];
        for i in 0..AEC_HOP {
            let m = mic_hop_in[i];
            let s = spk_hop_in[i];
            mic_hop[i] = if m.is_finite() { m } else { 0.0 };
            spk_hop[i] = if s.is_finite() { s } else { 0.0 };
        }

        let spk_rms = rms_slice(&spk_hop);
        let raw_mic_rms = rms_slice(&mic_hop);

        self.spk_rms_hist[self.head] = spk_rms;
        let mut spk_env = 0.0f32;
        for &r in &self.spk_rms_hist {
            if r > spk_env {
                spk_env = r;
            }
        }
        let spk_active = spk_env > SPK_ACTIVE_RMS;

        // Always keep the overlap-save speaker frame current.
        let mut x_win = [0.0f32; FFT_LEN];
        x_win[..AEC_HOP].copy_from_slice(&self.prev_spk);
        x_win[AEC_HOP..].copy_from_slice(&spk_hop);
        self.prev_spk = spk_hop;

        if !spk_active {
            self.x_hist[self.head] = [(0.0, 0.0); BINS];
            self.spk_band_hist[self.head] = [0.0; NUM_BANDS];
            self.head = (self.head + 1) % NUM_PARTITIONS;
            self.prev_s_res = [0.0; NUM_BANDS];
            self.band_gain = [1.0; NUM_BANDS];
            self.bg_better = 0;
            self.bg_worse = 0;

            if self.was_active {
                // One final unity-gain OLA hop to flush `ola_tail` seamlessly.
                let mut frame = [0.0f32; FFT_LEN];
                for i in 0..AEC_HOP {
                    frame[i] = self.prev_e_lin[i] * self.fft.win[i];
                    frame[AEC_HOP + i] = mic_hop[i] * self.fft.win[AEC_HOP + i];
                }
                for i in 0..AEC_HOP {
                    out_hop[i] = self.ola_tail[i] + frame[i] * self.fft.win[i];
                    self.ola_tail[i] = frame[AEC_HOP + i] * self.fft.win[AEC_HOP + i];
                }
                self.was_active = false;
            } else {
                // Exact 1-hop group-delay identity with zero FFTs.
                for i in 0..AEC_HOP {
                    let w0 = self.fft.win[i];
                    let w1 = self.fft.win[AEC_HOP + i];
                    out_hop[i] = self.ola_tail[i] + (w0 * w0) * self.prev_e_lin[i];
                    self.ola_tail[i] = (w1 * w1) * mic_hop[i];
                }
            }
            self.prev_e_lin = mic_hop;
            self.prev_mic_ola = mic_hop;
            self.prev_d_rem = [0.0; AEC_HOP];
            let clean_rms = rms_slice(&out_hop[..AEC_HOP]);
            return (raw_mic_rms, raw_mic_rms, clean_rms, spk_rms, spk_env, 0);
        }

        self.was_active = true;
        let head = self.head;
        self.fft.rfft(&x_win, &mut self.x_hist[head]);
        let mut x_band = [0.0f32; NUM_BANDS];
        compute_band_powers(&self.x_hist[head], NORM_POW_UNWIN, &mut x_band);
        self.spk_band_hist[head] = x_band;

        // Partitioned frequency-domain convolution for foreground and background filters.
        let mut d_fg_spec = [(0.0f32, 0.0f32); BINS];
        let mut d_bg_spec = [(0.0f32, 0.0f32); BINS];
        let mut x_pow_sum = [0.0f32; BINS];
        for m in 0..NUM_PARTITIONS {
            let idx = (head + NUM_PARTITIONS - m) % NUM_PARTITIONS;
            let xm = &self.x_hist[idx];
            let wfg = &self.w_fg[m];
            let wbg = &self.w_bg[m];
            for k in 0..BINS {
                let (xr, xi) = xm[k];
                x_pow_sum[k] += xr * xr + xi * xi;
                let (fgr, fgi) = wfg[k];
                d_fg_spec[k].0 += fgr * xr - fgi * xi;
                d_fg_spec[k].1 += fgr * xi + fgi * xr;
                let (bgr, bgi) = wbg[k];
                d_bg_spec[k].0 += bgr * xr - bgi * xi;
                d_bg_spec[k].1 += bgr * xi + bgi * xr;
            }
        }

        let mut d_fg_time = [0.0f32; FFT_LEN];
        let mut d_bg_time = [0.0f32; FFT_LEN];
        self.fft.irfft(&d_fg_spec, &mut d_fg_time);
        self.fft.irfft(&d_bg_spec, &mut d_bg_time);

        // Valid second half of overlap-save convolution.
        let mut e_fg = [0.0f32; AEC_HOP];
        let mut e_bg = [0.0f32; AEC_HOP];
        for i in 0..AEC_HOP {
            e_fg[i] = mic_hop[i] - d_fg_time[AEC_HOP + i];
            e_bg[i] = mic_hop[i] - d_bg_time[AEC_HOP + i];
        }

        let p_mic = mean_sq_slice(&mic_hop);
        let mut p_fg = mean_sq_slice(&e_fg);
        let p_bg = mean_sq_slice(&e_bg);

        // NLMS update on background filter using raw `e_bg` (never post-RES audio).
        let mut e_pad = [0.0f32; FFT_LEN];
        e_pad[AEC_HOP..].copy_from_slice(&e_bg);
        let mut e_bg_spec = [(0.0f32, 0.0f32); BINS];
        self.fft.rfft(&e_pad, &mut e_bg_spec);

        let mut mu_norm = [0.0f32; BINS];
        for k in 0..BINS {
            let (er, ei) = e_bg_spec[k];
            let e_pow = er * er + ei * ei;
            mu_norm[k] = NLMS_STEP / (x_pow_sum[k] + (NUM_PARTITIONS as f32) * e_pow + NLMS_REG);
        }
        for m in 0..NUM_PARTITIONS {
            let idx = (head + NUM_PARTITIONS - m) % NUM_PARTITIONS;
            let xm = &self.x_hist[idx];
            let wbg = &mut self.w_bg[m];
            for k in 0..BINS {
                let (xr, xi) = xm[k];
                let (er, ei) = e_bg_spec[k];
                let mu = mu_norm[k];
                // E_bg * conj(X_m) = (er + j*ei) * (xr - j*xi)
                let gr = er * xr + ei * xi;
                let gi = ei * xr - er * xi;
                wbg[k].0 = wbg[k].0 * NLMS_LEAK + mu * gr;
                wbg[k].1 = wbg[k].1 * NLMS_LEAK + mu * gi;
            }
        }

        // Constrain 1 rotating background partition per hop (keeps CPU tiny).
        let p_rot = self.constraint_idx;
        self.constraint_idx = (self.constraint_idx + 1) % NUM_PARTITIONS;
        let mut w_time = [0.0f32; FFT_LEN];
        self.fft.irfft(&self.w_bg[p_rot], &mut w_time);
        w_time[AEC_HOP..].fill(0.0);
        self.fft.rfft(&w_time, &mut self.w_bg[p_rot]);

        // Two-path promotion / reset.
        if p_bg < 0.88 * p_fg && p_bg < 0.92 * p_mic {
            self.bg_better = self.bg_better.saturating_add(1);
            if self.bg_better >= 2 {
                for m in 0..NUM_PARTITIONS {
                    self.w_fg[m] = self.w_bg[m];
                }
                p_fg = p_bg;
                e_fg = e_bg;
                self.bg_better = 0;
                self.fg_promoted = true;
            }
        } else {
            self.bg_better = 0;
        }
        if p_bg > 1.6 * p_fg.min(p_mic) && p_bg > 1e-6 {
            self.bg_worse = self.bg_worse.saturating_add(1);
            if self.bg_worse >= 4 {
                for m in 0..NUM_PARTITIONS {
                    self.w_bg[m] = self.w_fg[m];
                }
                self.bg_worse = 0;
            }
        } else {
            self.bg_worse = 0;
        }

        // Choose lowest-energy linear output so an unconverged filter never amplifies energy.
        let e_lin = if p_fg <= p_bg && p_fg <= p_mic {
            e_fg
        } else if p_bg <= p_mic {
            e_bg
        } else {
            mic_hop
        };
        let mut d_rem = [0.0f32; AEC_HOP];
        for i in 0..AEC_HOP {
            d_rem[i] = mic_hop[i] - e_lin[i];
        }
        let lin_rms = rms_slice(&e_lin);

        // 16-subband Residual Echo Suppressor (RES) using windowed OLA frames.
        let mut e_win = [0.0f32; FFT_LEN];
        let mut d_win = [0.0f32; FFT_LEN];
        let mut y_win = [0.0f32; FFT_LEN];
        for i in 0..AEC_HOP {
            let w0 = self.fft.win[i];
            let w1 = self.fft.win[AEC_HOP + i];
            e_win[i] = self.prev_e_lin[i] * w0;
            e_win[AEC_HOP + i] = e_lin[i] * w1;
            d_win[i] = self.prev_d_rem[i] * w0;
            d_win[AEC_HOP + i] = d_rem[i] * w1;
            y_win[i] = self.prev_mic_ola[i] * w0;
            y_win[AEC_HOP + i] = mic_hop[i] * w1;
        }
        self.prev_e_lin = e_lin;
        self.prev_d_rem = d_rem;
        self.prev_mic_ola = mic_hop;

        let mut e_spec = [(0.0f32, 0.0f32); BINS];
        let mut d_spec = [(0.0f32, 0.0f32); BINS];
        let mut y_spec = [(0.0f32, 0.0f32); BINS];
        self.fft.rfft(&e_win, &mut e_spec);
        self.fft.rfft(&d_win, &mut d_spec);
        self.fft.rfft(&y_win, &mut y_spec);

        let mut p_e = [0.0f32; NUM_BANDS];
        let mut p_d = [0.0f32; NUM_BANDS];
        let mut p_y = [0.0f32; NUM_BANDS];
        compute_band_powers(&e_spec, NORM_POW, &mut p_e);
        compute_band_powers(&d_spec, NORM_POW, &mut p_d);
        compute_band_powers(&y_spec, NORM_POW, &mut p_y);

        let mut spk_band_env = [0.0f32; NUM_BANDS];
        for m in 0..NUM_PARTITIONS {
            for b in 0..NUM_BANDS {
                if self.spk_band_hist[m][b] > spk_band_env[b] {
                    spk_band_env[b] = self.spk_band_hist[m][b];
                }
            }
        }

        // Count vocal subbands (b in 1..14, ~94 Hz..5.75 kHz) with strong near-end energy.
        let mut nearend_bands = 0u8;
        for b in 1..14 {
            let expected_res =
                (self.res_band_coupling[b] * spk_band_env[b]).max(0.18 * p_d[b]);
            let res_ok = p_e[b] > (expected_res * 3.0).max(1.5e-6);
            let raw_ok = self.fg_promoted
                || p_y[b] > (self.raw_band_coupling[b] * spk_band_env[b] * 2.0).max(1.5e-6);
            if res_ok && raw_ok {
                nearend_bands = nearend_bands.saturating_add(1);
            }
        }

        // Adapt per-band coupling priors only on speaker-only frames.
        if nearend_bands < 3 {
            for b in 0..NUM_BANDS {
                let s_env = spk_band_env[b];
                if s_env > 4e-6 {
                    let raw_r = (p_y[b] / s_env).clamp(0.025, 0.45);
                    if raw_r > self.raw_band_coupling[b] {
                        self.raw_band_coupling[b] =
                            self.raw_band_coupling[b] * 0.75 + raw_r * 0.25;
                    } else {
                        self.raw_band_coupling[b] = (self.raw_band_coupling[b] * 0.9995).max(0.025);
                    }

                    let res_r = (p_e[b] / s_env).clamp(0.003, 0.36);
                    if res_r > self.res_band_coupling[b] {
                        self.res_band_coupling[b] =
                            self.res_band_coupling[b] * 0.75 + res_r * 0.25;
                    } else if self.fg_promoted {
                        let target_res = (res_r * 1.35).max(0.004);
                        self.res_band_coupling[b] =
                            self.res_band_coupling[b] * 0.96 + target_res * 0.04;
                    } else {
                        self.res_band_coupling[b] = (self.res_band_coupling[b] * 0.998).max(0.03);
                    }
                }
            }
        }

        let (beta, g_min) = if nearend_bands >= 3 || (speaking_hint && nearend_bands >= 2) {
            (1.0f32, 0.35f32)
        } else {
            (2.0f32, 0.02f32)
        };

        for b in 0..NUM_BANDS {
            let inst_res =
                (0.22 * p_d[b]).max(1.25 * self.res_band_coupling[b] * spk_band_env[b]);
            let s_res = inst_res.max(0.55 * self.prev_s_res[b]);
            self.prev_s_res[b] = s_res;

            let target = ((p_e[b] - beta * s_res) / (p_e[b] + 1e-12)).clamp(g_min, 1.0);
            let alpha = if target > self.band_gain[b] { 0.75 } else { 0.35 };
            self.band_gain[b] += alpha * (target - self.band_gain[b]);
        }

        e_spec[0] = (0.0, 0.0);
        for b in 0..NUM_BANDS {
            let g = self.band_gain[b];
            for bin in &mut e_spec[BAND_EDGES[b]..BAND_EDGES[b + 1]] {
                bin.0 *= g;
                bin.1 *= g;
            }
        }

        let mut clean_win = [0.0f32; FFT_LEN];
        self.fft.irfft(&e_spec, &mut clean_win);
        for i in 0..AEC_HOP {
            out_hop[i] = self.ola_tail[i] + clean_win[i] * self.fft.win[i];
            self.ola_tail[i] = clean_win[AEC_HOP + i] * self.fft.win[AEC_HOP + i];
        }

        self.head = (self.head + 1) % NUM_PARTITIONS;
        let clean_rms = rms_slice(&out_hop[..AEC_HOP]);
        (raw_mic_rms, lin_rms, clean_rms, spk_rms, spk_env, nearend_bands)
    }

    /// Processes one 512-sample (32 ms @ 16 kHz) chunk as two 256-sample AEC hops.
    pub fn process_chunk(
        &mut self,
        mic_512: &[f32],
        spk_512: &[f32],
        speaking_hint: bool,
        out_512: &mut [f32],
    ) -> AecMetrics {
        debug_assert_eq!(mic_512.len(), FFT_LEN);
        debug_assert_eq!(spk_512.len(), FFT_LEN);
        debug_assert_eq!(out_512.len(), FFT_LEN);

        let (raw0, lin0, cln0, spk0, env0, nb0) = self.process_hop(
            &mic_512[..AEC_HOP],
            &spk_512[..AEC_HOP],
            speaking_hint,
            &mut out_512[..AEC_HOP],
        );
        let (raw1, lin1, cln1, spk1, env1, nb1) = self.process_hop(
            &mic_512[AEC_HOP..],
            &spk_512[AEC_HOP..],
            speaking_hint,
            &mut out_512[AEC_HOP..],
        );

        let raw_mic_rms = ((raw0 * raw0 + raw1 * raw1) * 0.5).sqrt();
        let lin_rms = ((lin0 * lin0 + lin1 * lin1) * 0.5).sqrt();
        let clean_rms = ((cln0 * cln0 + cln1 * cln1) * 0.5).sqrt();
        let spk_rms = ((spk0 * spk0 + spk1 * spk1) * 0.5).sqrt();
        let spk_env = env0.max(env1);
        let erle_db = if raw_mic_rms > 1e-5 {
            (20.0 * (raw_mic_rms / clean_rms.max(1e-6)).log10()).clamp(-10.0, 60.0)
        } else {
            0.0
        };

        AecMetrics {
            raw_mic_rms,
            lin_rms,
            clean_rms,
            spk_rms,
            spk_env,
            erle_db,
            nearend_bands: nb0.max(nb1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waveform_corr(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len());
        if n == 0 {
            return 0.0;
        }
        let mut num = 0.0f32;
        let mut da = 0.0f32;
        let mut db = 0.0f32;
        for i in 0..n {
            num += a[i] * b[i];
            da += a[i] * a[i];
            db += b[i] * b[i];
        }
        let den = (da * db).sqrt();
        if den > 1e-9 { num / den } else { 0.0 }
    }

    fn make_speech_like_signal(n: usize, seed: u32, amp: f32) -> Vec<f32> {
        let mut out = vec![0.0f32; n];
        let mut state = seed;
        let mut next_rand = || -> f32 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            ((state >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0
        };
        let sr = 16_000.0f32;
        let mut phase = 0.0f32;
        let f_base = 115.0 + (seed % 70) as f32;
        let mut lp = 0.0f32;
        for (i, slot) in out.iter_mut().enumerate() {
            let t = i as f32 / sr;
            // Syllable-like AM envelope with pauses
            let env_syll = ((2.0 * PI * 3.4 * t + seed as f32).sin() * 0.5 + 0.5).powf(1.6);
            let env_phrase = ((2.0 * PI * 0.45 * t).sin() + 0.35).clamp(0.0, 1.0);
            let f0 = f_base * (1.0 + 0.14 * (2.0 * PI * 1.1 * t).sin());
            phase += 2.0 * PI * f0 / sr;
            let harmonic = 0.50 * phase.sin()
                + 0.32 * (2.0 * phase).sin()
                + 0.22 * (3.0 * phase).sin()
                + 0.14 * (5.0 * phase).sin()
                + 0.09 * (8.0 * phase).sin();
            let noise = next_rand();
            lp = lp * 0.8 + noise * 0.2;
            *slot = (harmonic * 0.78 + lp * 0.35) * env_syll * env_phrase * amp;
        }
        out
    }

    #[test]
    fn rfft_irfft_roundtrip_and_ola_perfect_reconstruction() {
        let fft = Rfft512::new();
        let mut input = [0.0f32; FFT_LEN];
        for (i, v) in input.iter_mut().enumerate() {
            let t = i as f32 / FFT_LEN as f32;
            *v = 0.6 * (2.0 * PI * 7.0 * t).sin()
                + 0.3 * (2.0 * PI * 31.0 * t).cos()
                - 0.2 * (2.0 * PI * 113.0 * t).sin();
        }
        let mut spec = [(0.0f32, 0.0f32); BINS];
        let mut recon = [0.0f32; FFT_LEN];
        fft.rfft(&input, &mut spec);
        fft.irfft(&spec, &mut recon);

        let mut max_err = 0.0f32;
        for i in 0..FFT_LEN {
            max_err = max_err.max((input[i] - recon[i]).abs());
        }
        assert!(max_err < 1e-5, "rfft/irfft max_err too high: {max_err}");

        // Verify silent-speaker OLA identity matches input shifted by exactly 1 hop (256 samples).
        let mut aec = AecProcessor::new();
        let sig = make_speech_like_signal(FFT_LEN * 8, 42, 0.5);
        let zero = [0.0f32; FFT_LEN];
        let mut out = vec![0.0f32; sig.len()];
        for off in (0..sig.len()).step_by(FFT_LEN) {
            let _ = aec.process_chunk(&sig[off..off + FFT_LEN], &zero, false, &mut out[off..off + FFT_LEN]);
        }
        let mut ola_err = 0.0f32;
        for i in AEC_HOP..sig.len() {
            ola_err = ola_err.max((out[i] - sig[i - AEC_HOP]).abs());
        }
        assert!(ola_err < 1e-5, "silent OLA identity max_err too high: {ola_err}");
    }

    #[test]
    fn cancels_delayed_multi_tap_resonant_distorted_echo() {
        let sr = 16_000usize;
        let len = sr * 6; // 6 seconds
        let spk = make_speech_like_signal(len, 7, 0.50);

        // Multi-tap room reflection (68 ms direct + 140 ms wall) + 8% cubic speaker THD
        // + resonant vocal boost so raw mic RMS ~0.05+.
        let d1 = (sr * 68) / 1000;
        let d2 = (sr * 140) / 1000;
        let mut mic = vec![0.0f32; len];
        let mut r1_lp = 0.0f32;
        let mut r2_lp = 0.0f32;
        for i in 0..len {
            let s1 = if i >= d1 { spk[i - d1] } else { 0.0 };
            let s2 = if i >= d2 { spk[i - d2] } else { 0.0 };
            // Simple resonant coloring
            r1_lp = r1_lp * 0.65 + s1 * 0.35;
            r2_lp = r2_lp * 0.80 + s2 * 0.20;
            let raw = s1 * 0.32 + r1_lp * 0.22 + r2_lp * 0.14;
            // 8% soft-clipping cubic speaker distortion
            let dist = raw - 0.08 * raw * raw * raw * 10.0;
            mic[i] = dist;
        }

        let mut aec = AecProcessor::new();
        let mut out = vec![0.0f32; FFT_LEN];
        let mut tail_raw_sq = 0.0f32;
        let mut tail_cln_sq = 0.0f32;
        let mut tail_n = 0usize;
        let mut nearend_hits = 0usize;

        let total_chunks = len / FFT_LEN;
        for ci in 0..total_chunks {
            let off = ci * FFT_LEN;
            let m = aec.process_chunk(&mic[off..off + FFT_LEN], &spk[off..off + FFT_LEN], false, &mut out);
            // Evaluate steady state (last 3 seconds)
            if off >= sr * 3 {
                tail_raw_sq += m.raw_mic_rms * m.raw_mic_rms;
                tail_cln_sq += m.clean_rms * m.clean_rms;
                tail_n += 1;
                if m.nearend_dominant() {
                    nearend_hits += 1;
                }
            }
        }
        let avg_raw = (tail_raw_sq / tail_n as f32).sqrt();
        let avg_cln = (tail_cln_sq / tail_n as f32).sqrt();
        let supp_db = 20.0 * (avg_raw / avg_cln.max(1e-7)).log10();

        assert!(avg_raw > 0.03, "expected substantial echo in mic, got {avg_raw:.4}");
        assert!(
            avg_cln < 0.004 && supp_db >= 20.0,
            "echo suppression insufficient: raw={avg_raw:.4} clean={avg_cln:.4} supp={supp_db:.1} dB"
        );
        assert_eq!(
            nearend_hits, 0,
            "speaker-only steady state must never flag nearend_dominant (got {nearend_hits})"
        );
    }

    #[test]
    fn preserves_human_barge_in_while_subtracting_speaker_echo() {
        let sr = 16_000usize;
        let len = sr * 6;
        let spk = make_speech_like_signal(len, 19, 0.42);
        let voice = make_speech_like_signal(len, 101, 0.14);

        let d1 = (sr * 64) / 1000;
        let d2 = (sr * 112) / 1000;
        let mut mic = vec![0.0f32; len];
        let mut voice_only = vec![0.0f32; len];
        for i in 0..len {
            let echo = (if i >= d1 { spk[i - d1] * 0.18 } else { 0.0 })
                + (if i >= d2 { spk[i - d2] * 0.06 } else { 0.0 });
            let v = if i >= sr * 3 && i < sr * 5 { voice[i] } else { 0.0 };
            voice_only[i] = v;
            mic[i] = echo + v;
        }

        let mut aec = AecProcessor::new();
        let mut clean_all = vec![0.0f32; len];
        let mut barge_clean_max = 0.0f32;
        let mut nearend_chunks = 0usize;

        let total_chunks = len / FFT_LEN;
        for ci in 0..total_chunks {
            let off = ci * FFT_LEN;
            let m = aec.process_chunk(
                &mic[off..off + FFT_LEN],
                &spk[off..off + FFT_LEN],
                false,
                &mut clean_all[off..off + FFT_LEN],
            );
            if off >= sr * 3 && off < sr * 5 {
                if m.clean_rms > barge_clean_max {
                    barge_clean_max = m.clean_rms;
                }
                if m.nearend_dominant() {
                    nearend_chunks += 1;
                }
            }
        }

        let a = sr * 3 + AEC_HOP;
        let b = sr * 5;
        let corr_raw = waveform_corr(&mic[sr * 3..b - AEC_HOP], &voice_only[sr * 3..b - AEC_HOP]).abs();
        let corr_cln = waveform_corr(&clean_all[a..b], &voice_only[sr * 3..b - AEC_HOP]).abs();

        assert!(
            barge_clean_max >= 0.030,
            "barge-in voice attenuated too aggressively: max clean_rms={barge_clean_max:.4}"
        );
        assert!(
            nearend_chunks >= 8,
            "expected sustained nearend_dominant detections during barge-in, got {nearend_chunks}"
        );
        assert!(
            corr_cln >= 0.80,
            "AEC must preserve correlation with clean user voice: raw={corr_raw:.3} clean={corr_cln:.3}"
        );
    }

    #[test]
    fn spk_ring_handles_wraparound_and_overflow_safely() {
        let ring = SpkSampleRing::new(16_000);
        let mut out = Vec::new();

        // Push/drain across wraparound boundary multiple times.
        let block = vec![0.25f32; 5_000];
        for _ in 0..8 {
            let rms = ring.push_mono_f32(&block, 1);
            assert!((rms - 0.25).abs() < 1e-4);
            out.clear();
            let n = ring.drain_into(&mut out);
            assert_eq!(n, 5_000);
            assert_eq!(out[0], 0.25);
            assert_eq!(out[4_999], 0.25);
        }

        // Overflow must drop newest samples without panicking or corrupting older ones.
        let huge = vec![0.5f32; 25_000];
        let _ = ring.push_mono_f32(&huge, 1);
        out.clear();
        let n = ring.drain_into(&mut out);
        assert_eq!(n, 16_384);
        assert_eq!(out[0], 0.5);
    }
}
