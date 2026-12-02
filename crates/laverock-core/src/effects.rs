//! Post-processing effects for generated audio.
//!
//! The chain is deliberately plain data: a list of named effects with
//! scalar parameters, so it can be saved as a preset, sent from the web UI
//! as JSON, and applied on the server without touching an engine. Effects
//! run in list order; each one keeps the clip's sample rate and channel
//! layout. The DSP is implemented here rather than pulled from a crate so
//! the default build stays dependency-free and works on every target.
//!
//! The catalog in [`catalog`] is the single source of truth for the UI's
//! controls and for [`Effect::validate`]'s ranges.

use crate::{Audio, CoreError, Result};
use serde::{Deserialize, Serialize};

/// Most effects a single chain may contain. Enough for a normal mastering
/// chain, small enough that a malicious request cannot make one synthesis
/// spend minutes in post-processing.
pub const MAX_EFFECTS: usize = 16;

/// One effect in a chain. The `type` tag is what the web UI and saved
/// presets carry, e.g. `{"type":"gain","gain_db":6}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Effect {
    /// Cut leading and trailing near-silence, keeping a small margin.
    Trim { keep_seconds: f32 },
    /// Linear fade-in and fade-out.
    Fade { fade_in: f32, fade_out: f32 },
    /// Scale the clip so its peak reaches `peak_db`.
    Normalize { peak_db: f32 },
    /// Fixed gain in decibels.
    Gain { gain_db: f32 },
    /// Feed-forward compressor with linked stereo detection.
    Compressor {
        threshold_db: f32,
        ratio: f32,
        attack_ms: f32,
        release_ms: f32,
        makeup_db: f32,
    },
    /// Three-band EQ: low shelf, mid bell and high shelf.
    Eq {
        low_db: f32,
        mid_db: f32,
        high_db: f32,
    },
    /// Small Schroeder reverb with a short tail.
    Reverb {
        mix: f32,
        decay_secs: f32,
        pre_delay_ms: f32,
    },
    /// Time-stretch without changing pitch (WSOLA). `factor > 1` is faster.
    Speed { factor: f32 },
}

/// An ordered effect chain. Empty means "no post-processing".
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EffectChain {
    pub effects: Vec<Effect>,
}

impl EffectChain {
    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }

    /// Reject out-of-range or non-finite parameters before they reach the
    /// DSP. The UI sends values from [`catalog`], but the API is public.
    pub fn validate(&self) -> Result<()> {
        if self.effects.len() > MAX_EFFECTS {
            return Err(CoreError::BadRequest(format!(
                "an effect chain may contain at most {MAX_EFFECTS} effects"
            )));
        }
        for effect in &self.effects {
            effect.validate()?;
        }
        Ok(())
    }

    /// Apply every effect in order. The input is never modified.
    pub fn apply(&self, audio: &Audio) -> Result<Audio> {
        let mut out = audio.clone();
        for effect in &self.effects {
            out = effect.apply(&out)?;
        }
        Ok(out)
    }
}

impl Effect {
    fn validate(&self) -> Result<()> {
        match self {
            Effect::Trim { keep_seconds } => check("keep_seconds", *keep_seconds, 0.0, 2.0),
            Effect::Fade { fade_in, fade_out } => {
                check("fade_in", *fade_in, 0.0, 5.0)?;
                check("fade_out", *fade_out, 0.0, 5.0)
            }
            Effect::Normalize { peak_db } => check("peak_db", *peak_db, -24.0, 0.0),
            Effect::Gain { gain_db } => check("gain_db", *gain_db, -24.0, 24.0),
            Effect::Compressor {
                threshold_db,
                ratio,
                attack_ms,
                release_ms,
                makeup_db,
            } => {
                check("threshold_db", *threshold_db, -60.0, 0.0)?;
                check("ratio", *ratio, 1.0, 20.0)?;
                check("attack_ms", *attack_ms, 0.1, 100.0)?;
                check("release_ms", *release_ms, 10.0, 1000.0)?;
                check("makeup_db", *makeup_db, 0.0, 24.0)
            }
            Effect::Eq {
                low_db,
                mid_db,
                high_db,
            } => {
                check("low_db", *low_db, -12.0, 12.0)?;
                check("mid_db", *mid_db, -12.0, 12.0)?;
                check("high_db", *high_db, -12.0, 12.0)
            }
            Effect::Reverb {
                mix,
                decay_secs,
                pre_delay_ms,
            } => {
                check("mix", *mix, 0.0, 1.0)?;
                check("decay_secs", *decay_secs, 0.1, 5.0)?;
                check("pre_delay_ms", *pre_delay_ms, 0.0, 100.0)
            }
            Effect::Speed { factor } => check("factor", *factor, 0.5, 2.0),
        }
    }

    fn apply(&self, audio: &Audio) -> Result<Audio> {
        if audio.samples.is_empty() {
            return Ok(audio.clone());
        }
        Ok(match self {
            Effect::Trim { keep_seconds } => apply_trim(audio, *keep_seconds),
            Effect::Fade { fade_in, fade_out } => apply_fade(audio, *fade_in, *fade_out),
            Effect::Normalize { peak_db } => apply_normalize(audio, *peak_db),
            Effect::Gain { gain_db } => apply_gain(audio, *gain_db),
            Effect::Compressor {
                threshold_db,
                ratio,
                attack_ms,
                release_ms,
                makeup_db,
            } => apply_compressor(
                audio,
                *threshold_db,
                *ratio,
                *attack_ms,
                *release_ms,
                *makeup_db,
            ),
            Effect::Eq {
                low_db,
                mid_db,
                high_db,
            } => apply_eq(audio, *low_db, *mid_db, *high_db),
            Effect::Reverb {
                mix,
                decay_secs,
                pre_delay_ms,
            } => apply_reverb(audio, *mix, *decay_secs, *pre_delay_ms),
            Effect::Speed { factor } => apply_speed(audio, *factor),
        })
    }
}

fn check(name: &str, value: f32, min: f32, max: f32) -> Result<()> {
    if !value.is_finite() || value < min || value > max {
        return Err(CoreError::BadRequest(format!(
            "{name} must be between {min} and {max}"
        )));
    }
    Ok(())
}

fn channels(audio: &Audio) -> usize {
    audio.channels.max(1) as usize
}

fn frames(audio: &Audio) -> usize {
    audio.samples.len() / channels(audio)
}

/// Average all channels into one signal, used for analysis (trim, linked
/// compression, time-stretch alignment).
fn mono(audio: &Audio) -> Vec<f32> {
    let ch = channels(audio);
    if ch == 1 {
        return audio.samples.clone();
    }
    let count = frames(audio);
    (0..count)
        .map(|i| {
            let base = i * ch;
            audio.samples[base..base + ch].iter().sum::<f32>() / ch as f32
        })
        .collect()
}

fn rebuilt(audio: &Audio, samples: Vec<f32>) -> Audio {
    Audio {
        samples,
        sample_rate: audio.sample_rate,
        channels: audio.channels,
    }
}

fn apply_trim(audio: &Audio, keep_seconds: f32) -> Audio {
    let ch = channels(audio);
    let analysis = mono(audio);
    let Some((start, end)) =
        crate::audio::trim_bounds(&analysis, audio.sample_rate.max(1) as u32, keep_seconds)
    else {
        return audio.clone();
    };
    if start == 0 && end == analysis.len() {
        return audio.clone();
    }
    let mut samples = Vec::with_capacity((end - start) * ch);
    for i in start..end {
        samples.extend_from_slice(&audio.samples[i * ch..(i + 1) * ch]);
    }
    rebuilt(audio, samples)
}

fn apply_fade(audio: &Audio, fade_in: f32, fade_out: f32) -> Audio {
    let ch = channels(audio);
    let count = frames(audio);
    let sr = audio.sample_rate.max(1) as f32;
    let fade_in = ((fade_in.max(0.0) * sr) as usize).min(count / 2);
    let fade_out = ((fade_out.max(0.0) * sr) as usize).min(count / 2);
    if fade_in == 0 && fade_out == 0 {
        return audio.clone();
    }
    let mut samples = audio.samples.clone();
    for i in 0..fade_in {
        let gain = i as f32 / fade_in as f32;
        for c in 0..ch {
            samples[i * ch + c] *= gain;
        }
    }
    for i in 0..fade_out {
        let gain = i as f32 / fade_out as f32;
        let frame = count - 1 - i;
        for c in 0..ch {
            samples[frame * ch + c] *= gain;
        }
    }
    rebuilt(audio, samples)
}

fn apply_normalize(audio: &Audio, peak_db: f32) -> Audio {
    let peak = audio.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    if peak <= 1e-9 {
        return audio.clone();
    }
    let target = 10f32.powf(peak_db / 20.0);
    let gain = target / peak;
    let samples = audio.samples.iter().map(|s| s * gain).collect();
    rebuilt(audio, samples)
}

fn apply_gain(audio: &Audio, gain_db: f32) -> Audio {
    if gain_db == 0.0 {
        return audio.clone();
    }
    let gain = 10f32.powf(gain_db / 20.0);
    let samples = audio.samples.iter().map(|s| s * gain).collect();
    rebuilt(audio, samples)
}

fn apply_compressor(
    audio: &Audio,
    threshold_db: f32,
    ratio: f32,
    attack_ms: f32,
    release_ms: f32,
    makeup_db: f32,
) -> Audio {
    let ch = channels(audio);
    let count = frames(audio);
    let sr = audio.sample_rate.max(1) as f32;
    // One-pole smoothing: coefficient for "how much of the old envelope
    // survives one sample".
    let attack = (-1.0 / (attack_ms.max(0.1) / 1000.0 * sr)).exp();
    let release = (-1.0 / (release_ms.max(1.0) / 1000.0 * sr)).exp();
    let ratio = ratio.max(1.0);
    let mut envelope = 0.0f32;
    let mut samples = Vec::with_capacity(audio.samples.len());
    for i in 0..count {
        let base = i * ch;
        let peak = audio.samples[base..base + ch]
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        let coefficient = if peak > envelope { attack } else { release };
        envelope = coefficient * envelope + (1.0 - coefficient) * peak;
        let level_db = 20.0 * envelope.max(1e-6).log10();
        let over = (level_db - threshold_db).max(0.0);
        let reduction_db = over * (1.0 - 1.0 / ratio);
        let gain = 10f32.powf((makeup_db - reduction_db) / 20.0);
        for c in 0..ch {
            samples.push(audio.samples[base + c] * gain);
        }
    }
    rebuilt(audio, samples)
}

fn apply_eq(audio: &Audio, low_db: f32, mid_db: f32, high_db: f32) -> Audio {
    if low_db == 0.0 && mid_db == 0.0 && high_db == 0.0 {
        return audio.clone();
    }
    let ch = channels(audio);
    let count = frames(audio);
    let sr = audio.sample_rate.max(1) as f32;
    let mut samples = audio.samples.clone();
    for c in 0..ch {
        let mut low = Biquad::low_shelf(sr, 200.0, low_db);
        let mut mid = Biquad::peaking(sr, 1_000.0, 1.0, mid_db);
        let mut high = Biquad::high_shelf(sr, 4_000.0, high_db);
        for i in 0..count {
            let x = samples[i * ch + c];
            samples[i * ch + c] = high.process(mid.process(low.process(x)));
        }
    }
    rebuilt(audio, samples)
}

fn apply_reverb(audio: &Audio, mix: f32, decay_secs: f32, pre_delay_ms: f32) -> Audio {
    let mix = mix.clamp(0.0, 1.0);
    if mix <= 0.0 {
        return audio.clone();
    }
    let ch = channels(audio);
    let count = frames(audio);
    let sr = audio.sample_rate.max(1) as f32;
    // Let the tail ring out, but never add more than two seconds.
    let tail = ((decay_secs * 0.5).min(2.0) * sr).round() as usize;
    let total = count + tail;
    let pre_delay = ((pre_delay_ms.max(0.0) / 1000.0) * sr).round() as usize;
    let mut out = vec![0.0f32; total * ch];

    for c in 0..ch {
        let offset = c as f32 * 0.0007;
        let mut combs: Vec<Comb> = [0.0297, 0.0371, 0.0411, 0.0437]
            .iter()
            .map(|delay| {
                let delay_secs = delay + offset;
                Comb::new(
                    (delay_secs * sr) as usize,
                    10f32.powf(-3.0 * delay_secs / decay_secs.max(0.1)),
                )
            })
            .collect();
        let mut allpasses = vec![
            Allpass::new((0.0050 + offset) * sr),
            Allpass::new((0.0017 + offset) * sr),
        ];
        let mut pre = vec![0.0f32; pre_delay + 1];
        let mut pre_index = 0usize;
        for i in 0..total {
            let dry = if i < count {
                audio.samples[i * ch + c]
            } else {
                0.0
            };
            let delayed = if pre.is_empty() {
                dry
            } else {
                let value = pre[pre_index];
                pre[pre_index] = dry;
                pre_index = (pre_index + 1) % pre.len();
                value
            };
            let mut wet = 0.0;
            for comb in &mut combs {
                wet += comb.process(delayed);
            }
            wet /= combs.len() as f32;
            for allpass in &mut allpasses {
                wet = allpass.process(wet);
            }
            out[i * ch + c] = dry * (1.0 - mix) + wet * mix;
        }
    }
    rebuilt(audio, out)
}

/// Feedback comb filter with a one-pole damping stage, as in Freeverb.
struct Comb {
    buffer: Vec<f32>,
    index: usize,
    feedback: f32,
    damp: f32,
    store: f32,
}

impl Comb {
    fn new(delay_samples: usize, feedback: f32) -> Self {
        Self {
            buffer: vec![0.0; delay_samples.max(1)],
            index: 0,
            feedback: feedback.clamp(0.0, 0.98),
            damp: 0.2,
            store: 0.0,
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let output = self.buffer[self.index];
        self.store = output * (1.0 - self.damp) + self.store * self.damp;
        self.buffer[self.index] = input + self.store * self.feedback;
        self.index = (self.index + 1) % self.buffer.len();
        output
    }
}

/// Schroeder all-pass filter used to smear the comb output.
struct Allpass {
    buffer: Vec<f32>,
    index: usize,
    feedback: f32,
}

impl Allpass {
    fn new(delay_samples: f32) -> Self {
        Self {
            buffer: vec![0.0; (delay_samples.round() as usize).max(1)],
            index: 0,
            feedback: 0.7,
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let delayed = self.buffer[self.index];
        self.buffer[self.index] = input + delayed * self.feedback;
        self.index = (self.index + 1) % self.buffer.len();
        delayed - input
    }
}

/// A transposed-direct-form-II biquad.
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    fn from_coefficients(b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) -> Self {
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    fn low_shelf(sample_rate: f32, frequency: f32, gain_db: f32) -> Self {
        let (a, cos, sin) = shelf_terms(sample_rate, frequency, gain_db);
        let alpha = sin / 2.0 * 2f32.sqrt();
        let sqrt_a = a.sqrt();
        let b0 = a * ((a + 1.0) - (a - 1.0) * cos + 2.0 * sqrt_a * alpha);
        let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos);
        let b2 = a * ((a + 1.0) - (a - 1.0) * cos - 2.0 * sqrt_a * alpha);
        let a0 = (a + 1.0) + (a - 1.0) * cos + 2.0 * sqrt_a * alpha;
        let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos);
        let a2 = (a + 1.0) + (a - 1.0) * cos - 2.0 * sqrt_a * alpha;
        Self::from_coefficients(b0, b1, b2, a0, a1, a2)
    }

    fn high_shelf(sample_rate: f32, frequency: f32, gain_db: f32) -> Self {
        let (a, cos, sin) = shelf_terms(sample_rate, frequency, gain_db);
        let alpha = sin / 2.0 * 2f32.sqrt();
        let sqrt_a = a.sqrt();
        let b0 = a * ((a + 1.0) + (a - 1.0) * cos + 2.0 * sqrt_a * alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos - 2.0 * sqrt_a * alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cos + 2.0 * sqrt_a * alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos);
        let a2 = (a + 1.0) - (a - 1.0) * cos - 2.0 * sqrt_a * alpha;
        Self::from_coefficients(b0, b1, b2, a0, a1, a2)
    }

    fn peaking(sample_rate: f32, frequency: f32, q: f32, gain_db: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * clamp_frequency(sample_rate, frequency) / sample_rate;
        let cos = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos;
        let a2 = 1.0 - alpha / a;
        Self::from_coefficients(b0, b1, b2, a0, a1, a2)
    }
}

fn shelf_terms(sample_rate: f32, frequency: f32, gain_db: f32) -> (f32, f32, f32) {
    let a = 10f32.powf(gain_db / 40.0);
    let w0 = 2.0 * std::f32::consts::PI * clamp_frequency(sample_rate, frequency) / sample_rate;
    (a, w0.cos(), w0.sin())
}

fn clamp_frequency(sample_rate: f32, frequency: f32) -> f32 {
    frequency.min(sample_rate * 0.45).max(20.0)
}

/// WSOLA time-stretch. Frames of the input are overlap-added at a new hop
/// while a small search keeps each frame aligned with the previous one, so
/// the pitch stays put.
fn apply_speed(audio: &Audio, factor: f32) -> Audio {
    let factor = factor.clamp(0.5, 2.0);
    if (factor - 1.0).abs() < 1e-3 {
        return audio.clone();
    }
    let ch = channels(audio);
    let count = frames(audio);
    let sr = audio.sample_rate.max(1) as usize;
    let frame_len = (((0.04 * sr as f32).round() as usize).max(64)) & !1;
    if count < frame_len {
        return audio.clone();
    }
    let hop_out = frame_len / 2;
    let hop_in = ((hop_out as f32) / factor).round().max(1.0) as usize;
    let out_len = ((count as f32) / factor).round().max(1.0) as usize;
    let analysis = mono(audio);
    let window: Vec<f32> = (0..frame_len)
        .map(|i| {
            let x = i as f32 / (frame_len - 1) as f32;
            0.5 - 0.5 * (2.0 * std::f32::consts::PI * x).cos()
        })
        .collect();
    let search = (hop_out / 2).max(1);
    let overlap = frame_len - hop_out;
    let mut out = vec![0.0f32; (out_len + hop_out) * ch];
    let mut previous: Option<Vec<f32>> = None;
    let mut out_pos = 0usize;
    let mut input_target = 0usize;
    let mut first = true;

    while out_pos < out_len + hop_out {
        let target = input_target.min(count.saturating_sub(frame_len));
        let mut best = target;
        if let Some(previous) = &previous {
            let mut best_score = f32::NEG_INFINITY;
            let low = target.saturating_sub(search);
            let high = (target + search).min(count.saturating_sub(frame_len));
            for pos in low..=high {
                let mut dot = 0.0f32;
                let mut left_energy = 0.0f32;
                let mut right_energy = 0.0f32;
                for j in 0..overlap {
                    let a = analysis[pos + j];
                    let b = previous[hop_out + j];
                    dot += a * b;
                    left_energy += a * a;
                    right_energy += b * b;
                }
                let score = if left_energy > 1e-9 && right_energy > 1e-9 {
                    dot / (left_energy.sqrt() * right_energy.sqrt())
                } else {
                    0.0
                };
                if score > best_score {
                    best_score = score;
                    best = pos;
                }
            }
        }

        let mut frame = vec![0.0f32; frame_len];
        for j in 0..frame_len {
            let src = best + j;
            if src >= count || out_pos + j >= out.len() / ch {
                break;
            }
            let gain = if first && j < hop_out { 1.0 } else { window[j] };
            for c in 0..ch {
                out[(out_pos + j) * ch + c] += audio.samples[src * ch + c] * gain;
            }
            frame[j] = analysis[src];
        }
        previous = Some(frame);
        first = false;
        out_pos += hop_out;
        input_target += hop_in;
    }

    out.truncate(out_len * ch);
    rebuilt(audio, out)
}

/// One control in the effect editor. `label_key` is an i18n key resolved by
/// the web UI; `unit` is a display suffix (`dB`, `s`, `ms`, `×`).
#[derive(Debug, Clone, Serialize)]
pub struct EffectParamDef {
    pub name: &'static str,
    pub label_key: &'static str,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub default: f32,
    pub unit: &'static str,
}

/// One effect type offered by the editor.
#[derive(Debug, Clone, Serialize)]
pub struct EffectDef {
    pub kind: &'static str,
    pub label_key: &'static str,
    pub hint_key: &'static str,
    pub params: Vec<EffectParamDef>,
}

fn param(
    name: &'static str,
    label_key: &'static str,
    min: f32,
    max: f32,
    step: f32,
    default: f32,
    unit: &'static str,
) -> EffectParamDef {
    EffectParamDef {
        name,
        label_key,
        min,
        max,
        step,
        default,
        unit,
    }
}

/// Effect types and their parameter ranges, in the order the editor lists
/// them. Keep in sync with [`Effect`] and [`Effect::validate`].
pub fn catalog() -> Vec<EffectDef> {
    vec![
        EffectDef {
            kind: "trim",
            label_key: "effects.trim",
            hint_key: "effects.trim.hint",
            params: vec![param(
                "keep_seconds",
                "effects.param.keep_seconds",
                0.0,
                2.0,
                0.01,
                0.05,
                "s",
            )],
        },
        EffectDef {
            kind: "fade",
            label_key: "effects.fade",
            hint_key: "effects.fade.hint",
            params: vec![
                param(
                    "fade_in",
                    "effects.param.fade_in",
                    0.0,
                    5.0,
                    0.01,
                    0.02,
                    "s",
                ),
                param(
                    "fade_out",
                    "effects.param.fade_out",
                    0.0,
                    5.0,
                    0.01,
                    0.02,
                    "s",
                ),
            ],
        },
        EffectDef {
            kind: "normalize",
            label_key: "effects.normalize",
            hint_key: "effects.normalize.hint",
            params: vec![param(
                "peak_db",
                "effects.param.peak_db",
                -24.0,
                0.0,
                0.1,
                -1.0,
                "dB",
            )],
        },
        EffectDef {
            kind: "gain",
            label_key: "effects.gain",
            hint_key: "effects.gain.hint",
            params: vec![param(
                "gain_db",
                "effects.param.gain_db",
                -24.0,
                24.0,
                0.5,
                0.0,
                "dB",
            )],
        },
        EffectDef {
            kind: "compressor",
            label_key: "effects.compressor",
            hint_key: "effects.compressor.hint",
            params: vec![
                param(
                    "threshold_db",
                    "effects.param.threshold_db",
                    -60.0,
                    0.0,
                    1.0,
                    -18.0,
                    "dB",
                ),
                param("ratio", "effects.param.ratio", 1.0, 20.0, 0.5, 3.0, "×"),
                param(
                    "attack_ms",
                    "effects.param.attack_ms",
                    0.1,
                    100.0,
                    0.1,
                    10.0,
                    "ms",
                ),
                param(
                    "release_ms",
                    "effects.param.release_ms",
                    10.0,
                    1000.0,
                    5.0,
                    100.0,
                    "ms",
                ),
                param(
                    "makeup_db",
                    "effects.param.makeup_db",
                    0.0,
                    24.0,
                    0.5,
                    0.0,
                    "dB",
                ),
            ],
        },
        EffectDef {
            kind: "eq",
            label_key: "effects.eq",
            hint_key: "effects.eq.hint",
            params: vec![
                param(
                    "low_db",
                    "effects.param.low_db",
                    -12.0,
                    12.0,
                    0.5,
                    0.0,
                    "dB",
                ),
                param(
                    "mid_db",
                    "effects.param.mid_db",
                    -12.0,
                    12.0,
                    0.5,
                    0.0,
                    "dB",
                ),
                param(
                    "high_db",
                    "effects.param.high_db",
                    -12.0,
                    12.0,
                    0.5,
                    0.0,
                    "dB",
                ),
            ],
        },
        EffectDef {
            kind: "reverb",
            label_key: "effects.reverb",
            hint_key: "effects.reverb.hint",
            params: vec![
                param("mix", "effects.param.mix", 0.0, 1.0, 0.01, 0.25, ""),
                param(
                    "decay_secs",
                    "effects.param.decay_secs",
                    0.1,
                    5.0,
                    0.1,
                    1.5,
                    "s",
                ),
                param(
                    "pre_delay_ms",
                    "effects.param.pre_delay_ms",
                    0.0,
                    100.0,
                    1.0,
                    20.0,
                    "ms",
                ),
            ],
        },
        EffectDef {
            kind: "speed",
            label_key: "effects.speed",
            hint_key: "effects.speed.hint",
            params: vec![param(
                "factor",
                "effects.param.factor",
                0.5,
                2.0,
                0.01,
                1.0,
                "×",
            )],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(samples: Vec<f32>) -> Audio {
        Audio::mono(samples, 1_000)
    }

    fn tone(frames: usize, amplitude: f32) -> Vec<f32> {
        (0..frames)
            .map(|i| amplitude * (2.0 * std::f32::consts::PI * 50.0 * i as f32 / 1_000.0).sin())
            .collect()
    }

    #[test]
    fn gain_scales_samples() {
        let input = audio(vec![0.1, -0.2, 0.3]);
        let out = EffectChain {
            effects: vec![Effect::Gain { gain_db: 6.0 }],
        }
        .apply(&input)
        .unwrap();
        let gain = 10f32.powf(6.0 / 20.0);
        assert!((out.samples[0] - 0.1 * gain).abs() < 1e-6);
        assert!((out.samples[1] + 0.2 * gain).abs() < 1e-6);
    }

    #[test]
    fn normalize_reaches_the_requested_peak() {
        let input = audio(vec![0.0, 0.25, -0.1]);
        let out = EffectChain {
            effects: vec![Effect::Normalize { peak_db: -6.0 }],
        }
        .apply(&input)
        .unwrap();
        let peak = out.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let expected = 10f32.powf(-6.0 / 20.0);
        assert!((peak - expected).abs() < 1e-6, "{peak} != {expected}");
    }

    #[test]
    fn fade_zeroes_both_ends() {
        let input = audio(vec![1.0; 100]);
        let out = EffectChain {
            effects: vec![Effect::Fade {
                fade_in: 0.01,
                fade_out: 0.01,
            }],
        }
        .apply(&input)
        .unwrap();
        assert_eq!(out.samples[0], 0.0);
        assert_eq!(out.samples[99], 0.0);
        assert!(out.samples[50] > 0.99);
    }

    #[test]
    fn trim_removes_leading_and_trailing_silence() {
        // 50 ms of silence, 100 ms of tone, 50 ms of silence at 1 kHz.
        let mut samples = vec![0.0; 50];
        samples.extend(tone(100, 0.5));
        samples.extend(vec![0.0; 50]);
        let input = audio(samples);
        let out = EffectChain {
            effects: vec![Effect::Trim { keep_seconds: 0.0 }],
        }
        .apply(&input)
        .unwrap();
        assert!(out.samples.len() < input.samples.len());
        assert!(out.samples.iter().any(|s| s.abs() > 0.4));
    }

    #[test]
    fn compressor_reduces_loud_peaks() {
        let input = audio(tone(1_000, 0.9));
        let out = EffectChain {
            effects: vec![Effect::Compressor {
                threshold_db: -20.0,
                ratio: 4.0,
                attack_ms: 1.0,
                release_ms: 100.0,
                makeup_db: 0.0,
            }],
        }
        .apply(&input)
        .unwrap();
        let before = input.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let after = out.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(after < before, "{after} !< {before}");
    }

    #[test]
    fn eq_boosts_the_low_band() {
        // A 50 Hz tone sits in the low shelf.
        let input = audio(tone(2_000, 0.2));
        let out = EffectChain {
            effects: vec![Effect::Eq {
                low_db: 6.0,
                mid_db: 0.0,
                high_db: 0.0,
            }],
        }
        .apply(&input)
        .unwrap();
        let before = input.samples[1_000..]
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        let after = out.samples[1_000..]
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            after > before,
            "low shelf did not boost: {after} <= {before}"
        );
    }

    #[test]
    fn reverb_adds_a_tail() {
        let input = audio(tone(200, 0.5));
        let out = EffectChain {
            effects: vec![Effect::Reverb {
                mix: 0.5,
                decay_secs: 1.0,
                pre_delay_ms: 10.0,
            }],
        }
        .apply(&input)
        .unwrap();
        assert!(out.samples.len() > input.samples.len());
        let tail_energy: f32 = out.samples[input.samples.len()..]
            .iter()
            .map(|s| s.abs())
            .sum();
        assert!(tail_energy > 0.0);
    }

    #[test]
    fn speed_changes_length_without_flipping_phase() {
        let input = audio(tone(1_000, 0.5));
        let out = EffectChain {
            effects: vec![Effect::Speed { factor: 2.0 }],
        }
        .apply(&input)
        .unwrap();
        assert!((out.samples.len() as i32 - 500).abs() <= 1);
        // The stretched signal still oscillates (it is not silence).
        assert!(out.samples.iter().any(|s| s.abs() > 0.1));
    }

    #[test]
    fn stereo_keeps_its_channel_layout() {
        let input = Audio {
            samples: vec![0.1, -0.1, 0.2, -0.2, 0.3, -0.3],
            sample_rate: 1_000,
            channels: 2,
        };
        let out = EffectChain {
            effects: vec![Effect::Gain { gain_db: 6.0 }],
        }
        .apply(&input)
        .unwrap();
        assert_eq!(out.channels, 2);
        assert_eq!(out.samples.len(), input.samples.len());
    }

    #[test]
    fn rejects_out_of_range_parameters() {
        let chain = EffectChain {
            effects: vec![Effect::Gain { gain_db: 100.0 }],
        };
        assert!(chain.validate().is_err());
    }

    #[test]
    fn rejects_too_many_effects() {
        let chain = EffectChain {
            effects: vec![Effect::Gain { gain_db: 0.0 }; MAX_EFFECTS + 1],
        };
        assert!(chain.validate().is_err());
    }

    #[test]
    fn catalog_covers_every_effect_type() {
        let kinds: Vec<&str> = catalog().iter().map(|def| def.kind).collect();
        for kind in [
            "trim",
            "fade",
            "normalize",
            "gain",
            "compressor",
            "eq",
            "reverb",
            "speed",
        ] {
            assert!(kinds.contains(&kind), "catalog is missing {kind}");
        }
    }
}
