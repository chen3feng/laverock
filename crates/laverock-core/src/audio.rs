//! WAV (de)coding for reference clips and synthesis output.
//!
//! Reference audio can come from browser uploads and mic recordings;
//! everything is normalized to mono f32 for the inference API.

use crate::{CoreError, Result};
use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use std::borrow::Cow;
use std::io::Cursor;

/// Read a WAV into interleaved normalized f32 samples plus its stream spec.
fn read_interleaved(bytes: &[u8]) -> Result<(Vec<f32>, WavSpec)> {
    let reader = WavReader::new(Cursor::new(bytes))
        .map_err(|e| CoreError::Wav(format!("not a readable WAV: {e}")))?;
    let spec: WavSpec = reader.spec();

    // hound returns integer samples at their native width (a 16-bit file
    // yields ±32767, not ±2^31), so the scale depends on the bit depth.
    // Dividing everything by i32::MAX turns 16-bit audio into silence.
    let int_scale = match spec.bits_per_sample {
        8 => 1.0 / 128.0,
        16 => 1.0 / 32_768.0,
        24 => 1.0 / 8_388_608.0,
        32 => 1.0 / 2_147_483_648.0,
        _ => 1.0 / 32_768.0,
    };

    let samples: Vec<f32> = match spec.sample_format {
        SampleFormat::Int => reader
            .into_samples::<i32>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Wav(format!("sample decode failed: {e}")))?
            .iter()
            .map(|&s| s as f32 * int_scale)
            .collect(),
        SampleFormat::Float => reader
            .into_samples::<f32>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Wav(format!("sample decode failed: {e}")))?,
    };
    Ok((samples, spec))
}

/// Decode any WAV hound can read to mono f32 plus its sample rate.
/// Stereo is averaged to mono.
pub fn decode_wav(bytes: &[u8]) -> Result<(Vec<f32>, i32)> {
    let (samples, spec) = read_interleaved(bytes)?;
    let channels = spec.channels.max(1) as usize;

    // Downmix to mono.
    let mono = if channels == 1 {
        samples
    } else {
        samples
            .chunks(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32)
            .collect()
    };

    Ok((mono, spec.sample_rate as i32))
}

/// Decode a WAV to interleaved f32 keeping its spatial channels, plus the
/// channel count and native sample rate. Mono and stereo pass through; MP3
/// has no surround, so three or more channels are downmixed to stereo
/// (even-indexed channels to left, odd to right).
pub fn decode_wav_channels(bytes: &[u8]) -> Result<(Vec<f32>, u16, u32)> {
    let (samples, spec) = read_interleaved(bytes)?;
    let channels = spec.channels.max(1) as usize;
    if channels <= 2 {
        return Ok((samples, channels as u16, spec.sample_rate));
    }

    let mut stereo = Vec::with_capacity(samples.len() / channels * 2);
    for frame in samples.chunks(channels) {
        let (mut left, mut right) = (0.0f32, 0.0f32);
        let (mut nl, mut nr) = (0usize, 0usize);
        for (i, &sample) in frame.iter().enumerate() {
            if i % 2 == 0 {
                left += sample;
                nl += 1;
            } else {
                right += sample;
                nr += 1;
            }
        }
        stereo.push(left / nl.max(1) as f32);
        stereo.push(right / nr.max(1) as f32);
    }
    Ok((stereo, 2, spec.sample_rate))
}

/// Whether `bytes` is a structurally complete WAV: the RIFF size and the
/// `data` chunk size both agree with the file's actual length.
///
/// Python's `wave` module writes zeroed sizes and patches the header only
/// after `writeframes` returns, so a process killed mid-write leaves a file
/// whose declared sizes are wrong (and hound then reads no samples or
/// errors). This check is stricter than decoding: it rejects any file that
/// was truncated or extended after its header was written, which matters
/// when salvaging output from a runner that crashed during teardown.
pub fn wav_is_complete(bytes: &[u8]) -> bool {
    // RIFF header: "RIFF" <u32 size> "WAVE".
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return false;
    }
    let riff_size = u32::from_le_bytes(bytes[4..8].try_into().expect("4 bytes")) as usize;
    // The RIFF size counts everything after the size field itself.
    if riff_size.checked_add(8) != Some(bytes.len()) {
        return false;
    }

    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size =
            u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().expect("4 bytes")) as usize;
        let body = pos + 8;
        let Some(end) = body.checked_add(size) else {
            return false;
        };
        if end > bytes.len() {
            return false;
        }
        if id == b"data" {
            // The data chunk must be the last thing in the file (Python's
            // writer leaves it so); an optional pad byte is allowed.
            return end == bytes.len() || (size & 1 == 1 && end + 1 == bytes.len());
        }
        // Chunks are word-aligned: an odd size is followed by one pad byte.
        pos = end + (size & 1);
    }
    false
}

/// Resample mono f32 audio to `to` Hz with linear interpolation.
///
/// MOSS-TTS's native runtime only accepts 24 kHz references, while browser
/// uploads and mic recordings arrive at 44.1/48 kHz; linear interpolation
/// is plenty for a conditioning clip and keeps the engine torch-free.
/// Returns the input unchanged when the rate already matches.
pub fn resample_mono(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || from == 0 || to == 0 || samples.is_empty() {
        return samples.to_vec();
    }
    let ratio = to as f64 / from as f64;
    let out_len = ((samples.len() as f64) * ratio).round() as usize;
    let last = samples.len() - 1;
    (0..out_len)
        .map(|i| {
            let pos = i as f64 / ratio;
            let idx = pos.floor() as usize;
            if idx >= last {
                samples[last]
            } else {
                let frac = (pos - idx as f64) as f32;
                samples[idx] * (1.0 - frac) + samples[idx + 1] * frac
            }
        })
        .collect()
}

/// Upper bound (seconds) for a VoxCPM2 voice reference. Its AudioVAE
/// encoder input is a fixed 240000-sample tensor at 16 kHz (= 15 s) and the
/// reference is padded up to a patch multiple before the runtime checks its
/// length, so 14 s leaves room for that padding and resampler tails.
pub const VOXCPM2_MAX_REFERENCE_SECS: f32 = 14.0;

/// Truncate mono samples to at most `max_seconds`, cutting at the
/// lowest-energy 30 ms window found in the final 2 s before the hard cap so
/// continuous speech is not sliced mid-word. The returned `Cow` borrows the
/// input unchanged when it already fits.
pub fn trim_reference(samples: &[f32], sample_rate: u32, max_seconds: f32) -> Cow<'_, [f32]> {
    let sr = sample_rate.max(1) as usize;
    let cap = (max_seconds.max(0.0) * sr as f32).round() as usize;
    if cap == 0 || samples.len() <= cap {
        return Cow::Borrowed(samples);
    }

    let window = (0.03 * sr as f32).round() as usize; // 30 ms
    let window = window.clamp(1, cap);
    let search_start = cap.saturating_sub(2 * sr); // look back up to 2 s
    let mut best = cap - window.min(cap);
    let mut best_energy = f32::INFINITY;
    let mut pos = search_start;
    while pos + window <= cap {
        let energy = samples[pos..pos + window]
            .iter()
            .map(|s| s.abs())
            .sum::<f32>()
            / window as f32;
        // `<=` keeps the latest window on a tie, maximizing retained length.
        if energy <= best_energy {
            best_energy = energy;
            best = pos;
        }
        pos += window;
    }
    Cow::Owned(samples[..best].to_vec())
}

/// RMS amplitude (≈ -45 dBFS) below which a 10 ms frame counts as silence.
/// Generated speech sits orders of magnitude above this; only digital
/// near-silence and pause tails fall below it.
const SILENCE_RMS: f32 = 0.0056;

/// Length of the analysis window used by [`trim_silence`] and
/// [`cap_silences`].
fn silence_frame_len(sample_rate: u32) -> usize {
    ((sample_rate.max(1) as f32) * 0.010).round().max(1.0) as usize
}

/// Per-frame "is silence" flags for `samples`.
fn silence_flags(samples: &[f32], frame_len: usize) -> Vec<bool> {
    samples
        .chunks(frame_len)
        .map(|frame| {
            let rms = (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt();
            rms < SILENCE_RMS
        })
        .collect()
}

/// Measurements of the silence inside a clip, in seconds. Used to warn
/// about reference recordings that will condition synthesis badly.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SilenceProfile {
    pub leading_secs: f32,
    pub trailing_secs: f32,
    pub longest_internal_pause_secs: f32,
}

/// Measure leading/trailing dead air and the longest pause between words.
/// An entirely silent clip reports its whole duration as both leading and
/// trailing silence.
pub fn silence_profile(samples: &[f32], sample_rate: u32) -> SilenceProfile {
    let frame_len = silence_frame_len(sample_rate);
    if samples.len() < frame_len {
        return SilenceProfile::default();
    }
    let frame_secs = frame_len as f32 / sample_rate.max(1) as f32;
    let quiet = silence_flags(samples, frame_len);
    let frames = quiet.len();
    let Some(first_voiced) = quiet.iter().position(|q| !q) else {
        let total = frames as f32 * frame_secs;
        return SilenceProfile {
            leading_secs: total,
            trailing_secs: total,
            longest_internal_pause_secs: 0.0,
        };
    };
    let last_voiced = quiet.iter().rposition(|q| !q).unwrap_or(first_voiced);

    let mut longest = 0usize;
    let mut i = first_voiced;
    while i <= last_voiced {
        if !quiet[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i <= last_voiced && quiet[i] {
            i += 1;
        }
        longest = longest.max(i - start);
    }

    SilenceProfile {
        leading_secs: first_voiced as f32 * frame_secs,
        trailing_secs: (frames - 1 - last_voiced) as f32 * frame_secs,
        longest_internal_pause_secs: longest as f32 * frame_secs,
    }
}

/// Voiced sample ranges, split on silences of at least `min_gap_secs`.
/// Used by the transcriber when the recognizer reports no token
/// timestamps: each range is recognized on its own so subtitles still get
/// real boundaries.
pub(crate) fn speech_chunks(
    samples: &[f32],
    sample_rate: u32,
    min_gap_secs: f32,
) -> Vec<(usize, usize)> {
    let frame_len = silence_frame_len(sample_rate);
    if samples.len() < frame_len {
        return Vec::new();
    }
    let frame_secs = frame_len as f32 / sample_rate.max(1) as f32;
    let min_gap_frames = (min_gap_secs.max(0.0) / frame_secs).ceil().max(1.0) as usize;
    let quiet = silence_flags(samples, frame_len);

    // Frame ranges, merged while the silent gap between them is shorter
    // than the minimum pause.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < quiet.len() {
        if quiet[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < quiet.len() && !quiet[i] {
            i += 1;
        }
        if let Some(last) = ranges.last_mut() {
            if start - last.1 < min_gap_frames {
                last.1 = i;
                continue;
            }
        }
        ranges.push((start, i));
    }

    // Convert to sample ranges with half a frame of margin on each side.
    let pad = frame_len / 2;
    ranges
        .into_iter()
        .map(|(start, end)| {
            let start = (start * frame_len).saturating_sub(pad);
            let end = ((end * frame_len) + pad).min(samples.len());
            (start, end)
        })
        .collect()
}

/// Sample range kept by [`trim_silence`], or `None` when the clip is too
/// short to analyse or entirely silent. Exposed inside the crate so the
/// effects chain can trim all channels by the same range.
pub(crate) fn trim_bounds(
    samples: &[f32],
    sample_rate: u32,
    keep_seconds: f32,
) -> Option<(usize, usize)> {
    trim_bounds_with(samples, sample_rate, keep_seconds, keep_seconds)
}

/// [`trim_bounds`] with independent head and tail margins.
pub(crate) fn trim_bounds_with(
    samples: &[f32],
    sample_rate: u32,
    head_keep: f32,
    tail_keep: f32,
) -> Option<(usize, usize)> {
    let frame_len = silence_frame_len(sample_rate);
    if samples.len() < frame_len {
        return None;
    }
    let quiet = silence_flags(samples, frame_len);
    let first_voiced = quiet.iter().position(|q| !q)?;
    let last_voiced = quiet.iter().rposition(|q| !q).unwrap_or(first_voiced);
    let rate = sample_rate.max(1) as f32;
    let head = ((head_keep.max(0.0) * rate) as usize).min(samples.len());
    let tail = ((tail_keep.max(0.0) * rate) as usize).min(samples.len());
    let start = (first_voiced * frame_len).saturating_sub(head);
    let end = ((last_voiced + 1) * frame_len + tail).min(samples.len());
    Some((start, end))
}

/// Remove leading and trailing near-silence, keeping `keep_seconds` of
/// margin at each end. Inputs that are entirely silent become empty.
pub fn trim_silence(samples: &[f32], sample_rate: u32, keep_seconds: f32) -> Cow<'_, [f32]> {
    trim_silence_with(samples, sample_rate, keep_seconds, keep_seconds)
}

/// [`trim_silence`] with independent head and tail margins.
///
/// Generated speech can carry a hiss or a codec click before the first
/// voiced frame. The head margin only needs to protect the onset, so it can
/// be much shorter than the tail margin that preserves a word's decay.
pub fn trim_silence_with(
    samples: &[f32],
    sample_rate: u32,
    head_keep: f32,
    tail_keep: f32,
) -> Cow<'_, [f32]> {
    let frame_len = silence_frame_len(sample_rate);
    if samples.len() < frame_len {
        return Cow::Borrowed(samples);
    }
    let Some((start, end)) = trim_bounds_with(samples, sample_rate, head_keep, tail_keep) else {
        return Cow::Borrowed(&[]);
    };
    if start == 0 && end == samples.len() {
        Cow::Borrowed(samples)
    } else {
        Cow::Owned(samples[start..end].to_vec())
    }
}

/// A trailing run at least this long is treated as junk, not a breath.
const LOW_TAIL_MIN_SECS: f32 = 0.8;
/// Frames below this fraction of the clip's own loud level are junk. An
/// absolute threshold cannot see it: Chatterbox's tail sits above digital
/// silence, so `trim_silence` leaves it.
const LOW_TAIL_RELATIVE: f32 = 0.10;
/// Margin kept after the last loud frame.
const LOW_TAIL_KEEP_SECS: f32 = 0.30;

/// Cut a long, low-level tail that some TTS runs append after the text
/// ends. The threshold follows the clip's own 95th-percentile frame level,
/// so quiet speech at the end of a normal utterance is left alone; only a
/// run of at least [`LOW_TAIL_MIN_SECS`] that stays below
/// [`LOW_TAIL_RELATIVE`] of the loud level is removed, keeping
/// [`LOW_TAIL_KEEP_SECS`] of margin.
pub fn trim_trailing_low_level(samples: &[f32], sample_rate: u32) -> Cow<'_, [f32]> {
    let frame_len = silence_frame_len(sample_rate);
    if samples.len() < 3 * frame_len {
        return Cow::Borrowed(samples);
    }
    let frame_secs = frame_len as f32 / sample_rate.max(1) as f32;
    let levels: Vec<f32> = samples
        .chunks(frame_len)
        .map(|frame| (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt())
        .collect();

    let mut ordered = levels.clone();
    ordered.sort_by(f32::total_cmp);
    let p95 = ordered[((ordered.len() - 1) as f32 * 0.95).round() as usize];
    // An entirely quiet clip gives no reliable reference level.
    if p95 < SILENCE_RMS {
        return Cow::Borrowed(samples);
    }
    let threshold = (p95 * LOW_TAIL_RELATIVE).max(SILENCE_RMS);
    let Some(last) = levels.iter().rposition(|&level| level > threshold) else {
        return Cow::Borrowed(samples);
    };
    let trailing = (levels.len() - 1 - last) as f32 * frame_secs;
    if trailing < LOW_TAIL_MIN_SECS {
        return Cow::Borrowed(samples);
    }
    let keep = (LOW_TAIL_KEEP_SECS * sample_rate.max(1) as f32) as usize;
    let end = ((last + 1) * frame_len + keep).min(samples.len());
    if end == samples.len() {
        Cow::Borrowed(samples)
    } else {
        Cow::Owned(samples[..end].to_vec())
    }
}

/// Shorten every *internal* near-silence longer than `max_pause_secs` to
/// that length by cutting the middle out of the quiet run. Used to tame
/// MOSS-TTS's "silence-token attractor", which inserts pauses of 0.3–1.5 s
/// (occasionally much longer) mid-utterance. Edits happen inside near-zero
/// audio, so no crossfade is needed.
pub fn cap_silences(samples: &[f32], sample_rate: u32, max_pause_secs: f32) -> Cow<'_, [f32]> {
    let frame_len = silence_frame_len(sample_rate);
    if samples.len() < 3 * frame_len {
        return Cow::Borrowed(samples);
    }
    let frame_secs = frame_len as f32 / sample_rate.max(1) as f32;
    let max_frames = (max_pause_secs.max(frame_secs) / frame_secs).round() as usize;
    let quiet = silence_flags(samples, frame_len);
    let frames = quiet.len();

    // Collect the sample ranges to drop: the middle of each long internal
    // quiet run. Edges are left to `trim_silence`.
    let mut drop_ranges: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < frames {
        if !quiet[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < frames && quiet[i] {
            i += 1;
        }
        let end = i;
        let len = end - start;
        if start == 0 || end == frames || len <= max_frames {
            continue;
        }
        let drop_frames = len - max_frames;
        // Center the cut so the remaining pause keeps some silence on both
        // sides of the splice.
        let offset = (len - drop_frames) / 2;
        let drop_start = (start + offset) * frame_len;
        let drop_end = drop_start + drop_frames * frame_len;
        drop_ranges.push((drop_start, drop_end.min(samples.len())));
    }

    if drop_ranges.is_empty() {
        return Cow::Borrowed(samples);
    }

    let mut out = Vec::with_capacity(samples.len());
    let mut cursor = 0;
    for (start, end) in drop_ranges {
        out.extend_from_slice(&samples[cursor..start]);
        cursor = end;
    }
    out.extend_from_slice(&samples[cursor..]);
    Cow::Owned(out)
}

/// Encode mono f32 samples as 16-bit PCM WAV.
pub fn encode_wav(samples: &[f32], sample_rate: i32) -> Result<Vec<u8>> {
    encode_wav_channels(samples, sample_rate, 1)
}

/// Encode interleaved f32 samples as 16-bit PCM WAV with `channels`
/// channels. Music output is stereo (L/R interleaved); speech is mono.
pub fn encode_wav_channels(samples: &[f32], sample_rate: i32, channels: u16) -> Result<Vec<u8>> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = WavWriter::new(
            &mut cursor,
            WavSpec {
                channels: channels.max(1),
                sample_rate: sample_rate as u32,
                bits_per_sample: 16,
                sample_format: SampleFormat::Int,
            },
        )
        .map_err(|e| CoreError::Wav(format!("encoder init failed: {e}")))?;
        for &s in samples {
            let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
            writer
                .write_sample(v)
                .map_err(|e| CoreError::Wav(format!("write failed: {e}")))?;
        }
        writer
            .finalize()
            .map_err(|e| CoreError::Wav(format!("finalize failed: {e}")))?;
    }
    Ok(cursor.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_preserves_amplitude() {
        let samples = vec![0.0, 0.5, -0.5, 0.99, -0.99];
        let bytes = encode_wav(&samples, 24_000).expect("encode");
        let (decoded, rate) = decode_wav(&bytes).expect("decode");
        assert_eq!(rate, 24_000);
        for (a, b) in samples.iter().zip(decoded.iter()) {
            assert!(
                (a - b).abs() < 0.001,
                "amplitude changed: {a} -> {b} (16-bit input must not be scaled by 2^31)"
            );
        }
    }

    #[test]
    fn complete_wav_is_recognized() {
        let bytes = encode_wav(&[0.0, 0.5, -0.5], 24_000).expect("encode");
        assert!(wav_is_complete(&bytes));
    }

    #[test]
    fn truncated_wav_is_rejected() {
        let bytes = encode_wav(&[0.0, 0.5, -0.5, 0.25], 24_000).expect("encode");
        assert!(!wav_is_complete(&bytes[..bytes.len() - 1]));
        assert!(!wav_is_complete(&bytes[..12]));
    }

    #[test]
    fn zeroed_header_from_an_interrupted_write_is_rejected() {
        // Python's wave leaves the RIFF and data sizes at zero until
        // writeframes returns; a crash mid-write leaves exactly this.
        let mut bytes = encode_wav(&[0.0, 0.5, -0.5], 24_000).expect("encode");
        bytes[4..8].copy_from_slice(&0u32.to_le_bytes());
        assert!(!wav_is_complete(&bytes));
    }

    #[test]
    fn trailing_bytes_after_data_are_rejected() {
        let mut bytes = encode_wav(&[0.0, 0.5, -0.5], 24_000).expect("encode");
        bytes.extend_from_slice(&[0, 0]);
        assert!(!wav_is_complete(&bytes));
    }

    #[test]
    fn downmixes_stereo() {
        // Two channels: +0.5 and -0.5 average to silence.
        let spec = WavSpec {
            channels: 2,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = WavWriter::new(&mut cursor, spec).expect("writer");
            for v in [16_384i16, -16_384, 8_192, 8_192] {
                w.write_sample(v).expect("write");
            }
            w.finalize().expect("finalize");
        }
        let (decoded, rate) = decode_wav(cursor.get_ref()).expect("decode");
        assert_eq!(rate, 16_000);
        assert_eq!(decoded.len(), 2);
        assert!(decoded[0].abs() < 0.001, "stereo downmix should cancel");
        assert!((decoded[1] - 0.25).abs() < 0.001, "should average to 0.25");
    }

    #[test]
    fn keeps_mono_and_stereo_channels() {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = WavWriter::new(
                &mut cursor,
                WavSpec {
                    channels: 2,
                    sample_rate: 44_100,
                    bits_per_sample: 16,
                    sample_format: SampleFormat::Int,
                },
            )
            .expect("writer");
            // One stereo frame: left 0.5, right -0.5.
            w.write_sample(16_384i16).expect("write");
            w.write_sample(-16_384i16).expect("write");
            w.finalize().expect("finalize");
        }
        let (pcm, channels, rate) = decode_wav_channels(cursor.get_ref()).expect("decode");
        assert_eq!(channels, 2);
        assert_eq!(rate, 44_100);
        assert_eq!(pcm.len(), 2);
        assert!((pcm[0] - 0.5).abs() < 0.001);
        assert!((pcm[1] + 0.5).abs() < 0.001);
    }

    #[test]
    fn short_reference_is_untouched() {
        let samples = vec![0.1f32; 16_000 * 5]; // 5 s
        let out = trim_reference(&samples, 16_000, 14.0);
        assert!(matches!(out, Cow::Borrowed(_)));
        assert_eq!(out.len(), samples.len());
    }

    #[test]
    fn long_reference_is_cut_within_cap() {
        let sr = 16_000u32;
        // 20 s: constant 0.4 tone (no quiet boundary anywhere).
        let samples = vec![0.4f32; sr as usize * 20];
        let out = trim_reference(&samples, sr, 14.0);
        assert!(out.len() <= (14.0 * sr as f32) as usize);
        // The cut stays in the final 2 s search window (>= 11.97 s kept).
        assert!(
            out.len() >= (11.9 * sr as f32) as usize,
            "kept {}",
            out.len()
        );
    }

    #[test]
    fn long_reference_cuts_at_silence() {
        let sr = 16_000u32;
        // Loud tone for the first 13 s, then silence through 20 s.
        let mut samples = vec![0.4f32; sr as usize * 13];
        samples.extend(vec![0.0f32; sr as usize * 7]);
        let out = trim_reference(&samples, sr, 14.0);
        // The cut must land in the silent tail (>= 13 s, <= 14 s).
        assert!(out.len() >= 13 * sr as usize, "kept {}", out.len());
        assert!(
            out.len() <= (14.0 * sr as f32) as usize,
            "kept {}",
            out.len()
        );
    }

    #[test]
    fn downmixes_surround_to_stereo() {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = WavWriter::new(
                &mut cursor,
                WavSpec {
                    channels: 4,
                    sample_rate: 48_000,
                    bits_per_sample: 16,
                    sample_format: SampleFormat::Int,
                },
            )
            .expect("writer");
            // One frame: L 0.4, R -0.4, BL 0.2, BR -0.2.
            for v in [13_107i16, -13_107, 6_554, -6_554] {
                w.write_sample(v).expect("write");
            }
            w.finalize().expect("finalize");
        }
        let (pcm, channels, _) = decode_wav_channels(cursor.get_ref()).expect("decode");
        assert_eq!(channels, 2);
        assert_eq!(pcm.len(), 2);
        // Even-indexed channels (0, 2) -> left, odd (1, 3) -> right.
        assert!((pcm[0] - 0.3).abs() < 0.001, "left = (0.4 + 0.2) / 2");
        assert!((pcm[1] + 0.3).abs() < 0.001, "right = (-0.4 + -0.2) / 2");
    }

    #[test]
    fn resamples_mono_by_length_ratio() {
        let samples: Vec<f32> = (0..48_000).map(|i| i as f32 / 48_000.0).collect();
        assert_eq!(resample_mono(&samples, 48_000, 24_000).len(), 24_000);
        assert_eq!(resample_mono(&samples, 48_000, 16_000).len(), 16_000);
        // Same rate is a passthrough copy.
        assert_eq!(resample_mono(&samples, 48_000, 48_000), samples);
    }

    /// A stereo-free test signal: `tone` seconds of a 220 Hz sine at 0.3,
    /// `gap` seconds of digital silence, then the same tone again.
    fn tone_gap_tone(tone_secs: f32, gap_secs: f32) -> Vec<f32> {
        let sr = 24_000;
        let tone: Vec<f32> = (0..(sr as f32 * tone_secs) as usize)
            .map(|i| 0.3 * (i as f32 * 220.0 * std::f32::consts::TAU / sr as f32).sin())
            .collect();
        let gap = vec![0.0; (sr as f32 * gap_secs) as usize];
        [tone.clone(), gap, tone].concat()
    }

    #[test]
    fn trim_silence_strips_dead_air_but_keeps_margin() {
        let sr = 24_000;
        let leading = vec![0.0; 7_200]; // 0.3 s
        let body = tone_gap_tone(0.5, 0.0);
        let mut samples = leading.clone();
        samples.extend_from_slice(&body);
        samples.extend(vec![0.0; 7_200]);

        let trimmed = trim_silence(&samples, sr as u32, 0.05);
        let expected = samples.len() - 7_200 - 7_200 + 2 * 1_200; // keep 50 ms each side
        assert!(
            (trimmed.len() as i64 - expected as i64).abs() <= 2,
            "trimmed {} vs expected {expected}",
            trimmed.len()
        );
        assert_eq!(trimmed[..1_200], [0.0; 1_200], "kept margin is silent");
    }

    #[test]
    fn low_level_tail_after_speech_is_cut() {
        let sr = 24_000usize;
        let mut samples = tone_gap_tone(0.5, 0.0); // ~1 s of loud tone
                                                   // 2 s of quiet babble: above digital silence, so `trim_silence`
                                                   // leaves it alone, but far below the speech.
        samples.extend(
            (0..2 * sr)
                .map(|i| 0.0057 * (i as f32 * 170.0 * std::f32::consts::TAU / sr as f32).sin()),
        );

        let trimmed = trim_trailing_low_level(&samples, sr as u32);
        assert!(trimmed.len() < samples.len());
        // Speech ends at 1.0 s; 0.3 s of margin remains.
        assert!(
            (trimmed.len() as i64 - (1.3 * sr as f64) as i64).abs() <= 240,
            "trimmed to {} samples",
            trimmed.len()
        );
    }

    #[test]
    fn low_level_tail_trims_only_a_long_run() {
        let sr = 24_000usize;
        let mut samples = tone_gap_tone(0.5, 0.0);
        // A short, soft phrase at the end is speech, not junk.
        samples.extend(
            (0..(0.5 * sr as f32) as usize)
                .map(|i| 0.01 * (i as f32 * 170.0 * std::f32::consts::TAU / sr as f32).sin()),
        );
        assert!(matches!(
            trim_trailing_low_level(&samples, sr as u32),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn low_level_trim_leaves_quiet_and_loud_clips_alone() {
        let sr = 24_000usize;
        // Entirely quiet: no reliable reference level.
        let quiet = vec![0.003f32; sr];
        assert!(matches!(
            trim_trailing_low_level(&quiet, sr as u32),
            Cow::Borrowed(_)
        ));
        // Speech runs to the last sample.
        let loud = vec![0.3f32; sr];
        assert!(matches!(
            trim_trailing_low_level(&loud, sr as u32),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn cap_silences_shortens_a_long_internal_pause() {
        let resume = tone_gap_tone(0.5, 1.5);
        let capped = cap_silences(&resume, 24_000, 0.45);
        // 1.5 s of silence becomes 0.45 s.
        let removed = resume.len() as i64 - capped.len() as i64;
        assert!((removed - 25_200).abs() <= 240, "removed {removed} samples");

        // No run of near-silence longer than the cap remains.
        let frame = 240;
        let longest = capped
            .chunks(frame)
            .map(|f| f.iter().all(|s| s.abs() < 0.0056))
            .fold((0usize, 0usize), |(best, cur), quiet| {
                if quiet {
                    (best.max(cur + 1), cur + 1)
                } else {
                    (best, 0)
                }
            });
        assert!(longest.0 <= 46, "longest quiet run {} frames", longest.0);
    }

    #[test]
    fn cap_silences_leaves_short_pauses_alone() {
        let samples = tone_gap_tone(0.5, 0.3);
        assert!(matches!(
            cap_silences(&samples, 24_000, 0.45),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn silence_profile_measures_edges_and_pauses() {
        let mut samples = vec![0.0; 7_200]; // 0.3 s leading
        samples.extend(tone_gap_tone(0.5, 1.0)); // 0.5 + 1.0 gap + 0.5
        samples.extend(vec![0.0; 4_800]); // 0.2 s trailing
        let p = silence_profile(&samples, 24_000);
        assert!((p.leading_secs - 0.3).abs() < 0.011, "{p:?}");
        assert!((p.trailing_secs - 0.2).abs() < 0.011, "{p:?}");
        assert!((p.longest_internal_pause_secs - 1.0).abs() < 0.011, "{p:?}");

        let silent = silence_profile(&[0.0; 24_000], 24_000);
        assert!((silent.leading_secs - 1.0).abs() < 0.011, "{silent:?}");
        assert!((silent.trailing_secs - 1.0).abs() < 0.011, "{silent:?}");
        assert_eq!(silent.longest_internal_pause_secs, 0.0);
    }

    #[test]
    fn silence_helpers_tolerate_tiny_inputs() {
        assert!(cap_silences(&[], 24_000, 0.45).is_empty());
        // Shorter than one analysis frame: returned untouched.
        assert_eq!(trim_silence(&[0.0; 3], 24_000, 0.05).len(), 3);
        assert_eq!(trim_silence(&[0.2; 10], 24_000, 0.05).len(), 10);
    }

    #[test]
    fn speech_chunks_splits_on_long_pauses_only() {
        let mut samples = vec![0.0; 2_400]; // 0.1 s leading
        samples.extend(tone_gap_tone(0.5, 1.0)); // voice, 1 s gap, voice
        samples.extend(vec![0.0; 2_400]);
        let chunks = speech_chunks(&samples, 24_000, 0.45);
        assert_eq!(chunks.len(), 2, "{chunks:?}");
        let rate = 24_000.0;
        assert!((chunks[0].0 as f32 / rate - 0.1).abs() < 0.02);
        assert!((chunks[1].0 as f32 / rate - 1.6).abs() < 0.02);
        assert!(chunks[0].1 < chunks[1].0);

        // A quiet gap shorter than the minimum stays inside one chunk.
        let mut tight = tone_gap_tone(0.5, 0.2);
        tight.extend(tone_gap_tone(0.0, 0.2));
        assert_eq!(speech_chunks(&tight, 24_000, 0.45).len(), 1);
        assert!(speech_chunks(&[0.0; 24_000], 24_000, 0.45).is_empty());
    }
}
