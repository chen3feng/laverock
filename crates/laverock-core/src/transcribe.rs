//! On-device speech-to-text for reference clips and subtitles.
//!
//! A recorder clip is normally transcribed by hand, which is the most
//! tedious step of the cloning flow. The transcriber wraps sherpa-onnx's
//! offline recognizer. Two model families are supported:
//!
//! - SenseVoice (`engine = "sense_voice"`): zh/en/ja/ko/yue, inverse text
//!   normalization and punctuation, very fast on CPU.
//! - FireRedASR2 CTC (`engine = "fire_red_asr_ctc"`): zh/en plus Chinese
//!   dialects, more accurate than SenseVoice but larger and without
//!   punctuation.
//!
//! Models are loaded lazily on first use from directories whose manifest
//! is `kind = "stt"`. Several models can be installed; a request may name
//! one (`model`), otherwise the most recently installed wins.
//!
//! [`Transcriber::transcribe`] keeps the original text-only contract used
//! for prompt texts. [`Transcriber::transcribe_detailed`] returns timed
//! segments for subtitles: models with a CTC decoder report one timestamp
//! per token, which is aggregated into sentence-sized segments here. When
//! a model reports no token timestamps, the audio is split on pauses and
//! each chunk is recognized on its own instead.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sherpa_onnx::{
    OfflineFireRedAsrCtcModelConfig, OfflineFireRedAsrModelConfig, OfflineQwen3ASRModelConfig,
    OfflineRecognizer, OfflineRecognizerConfig, OfflineRecognizerResult,
    OfflineSenseVoiceModelConfig,
};

use crate::i18n::{self, Key};
use crate::{audio::decode_wav, manifest::Manifest, CoreError, Result};

/// One subtitle cue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptSegment {
    /// Seconds from the start of the clip.
    pub start: f32,
    /// Seconds from the start of the clip; never before `start`.
    pub end: f32,
    pub text: String,
}

/// A transcript with timings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transcript {
    /// Full transcript, same shape as the text-only endpoint.
    pub text: String,
    /// Sentence-sized cues, in order and without overlaps.
    pub segments: Vec<TranscriptSegment>,
    /// Model language, when the manifest pins one (`auto` reports none).
    pub language: Option<String>,
    /// Length of the decoded clip, in seconds.
    pub duration: f32,
}

/// Holds the loaded recognizers; one per model id, so switching between a
/// fast model for live partials and an accurate one for the final pass
/// does not reload the weights on every request.
pub struct Transcriber {
    models_roots: Mutex<Vec<PathBuf>>,
    inner: Mutex<HashMap<String, Recognizer>>,
}

struct Recognizer {
    recognizer: OfflineRecognizer,
    /// `None` when the manifest uses `auto`, or when the family has no
    /// language hint (FireRedASR2 detects it itself).
    language: Option<String>,
}

/// Longest cue before it is force-closed, even across no punctuation.
const MAX_SEGMENT_SECS: f32 = 8.0;
/// Soft character budget for one cue (CJK characters count as one).
const MAX_SEGMENT_CHARS: usize = 48;
/// A pause between tokens at least this long starts a new cue.
const PAUSE_BREAK_SECS: f32 = 0.8;
/// Estimated speech after a cue's last token, when the next token is far.
const TOKEN_TAIL_SECS: f32 = 0.35;
/// A comma closes a cue once it already runs this long.
const COMMA_BREAK_SECS: f32 = 3.0;
/// Pauses at least this long split speech chunks in the fallback path.
const FALLBACK_GAP_SECS: f32 = 0.45;
/// Streaming decode reports its cues in chunks of roughly this length.
const STREAM_CHUNK_SECS: f32 = 12.0;
/// Hard cap for one streaming decode when speech never pauses.
const STREAM_MAX_CHUNK_SECS: f32 = 20.0;
/// A pause at least this long ends a streaming chunk early.
const STREAM_GAP_SECS: f32 = 0.35;
/// Quiet window used to cut continuous speech without slicing a word.
const STREAM_CUT_WINDOW_SECS: f32 = 0.03;
/// How far back from the hard cap the quiet cut may search.
const STREAM_CUT_SEARCH_SECS: f32 = 2.0;

impl Transcriber {
    pub fn new(models_root: impl AsRef<Path>) -> Self {
        Self::new_all(vec![models_root.as_ref().to_path_buf()])
    }

    /// Search several models directories for the STT model, highest
    /// priority first (the same layering as the engine registry).
    pub fn new_all(models_roots: Vec<PathBuf>) -> Self {
        Self {
            models_roots: Mutex::new(models_roots),
            inner: Mutex::new(HashMap::new()),
        }
    }

    /// Point the transcriber at new models directories and drop recognizers
    /// loaded from the old ones; the next transcription loads them lazily.
    pub fn set_roots(&self, models_roots: Vec<PathBuf>) {
        {
            let mut roots = self
                .models_roots
                .lock()
                .expect("transcriber roots lock poisoned");
            if *roots == models_roots {
                return;
            }
            *roots = models_roots;
        }
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn roots(&self) -> std::sync::MutexGuard<'_, Vec<PathBuf>> {
        self.models_roots
            .lock()
            .expect("transcriber roots lock poisoned")
    }

    /// Whether an STT model directory exists (cheap, no model load).
    pub fn available(&self) -> bool {
        model_manifest_in(&self.roots(), None).is_ok()
    }

    /// Manifest id and display name of the recognizer a request would use,
    /// for labelling results in history.
    pub fn model_info(&self, model: Option<&str>) -> Option<(String, String)> {
        let (manifest, _) = model_manifest_in(&self.roots(), model).ok()?;
        Some((manifest.id, manifest.name))
    }

    /// Transcribe a WAV clip to text, loading the model on first call.
    pub fn transcribe(&self, wav: &[u8], model: Option<&str>) -> Result<String> {
        let (samples, sample_rate) = decode_clip(wav)?;
        self.with_recognizer(model, |recognizer| {
            Ok(recognizer.text(&samples, sample_rate))
        })
    }

    /// Transcribe with per-segment timings, for subtitles.
    pub fn transcribe_detailed(&self, wav: &[u8], model: Option<&str>) -> Result<Transcript> {
        let (samples, sample_rate) = decode_clip(wav)?;
        self.with_recognizer(model, |recognizer| {
            let duration = samples.len() as f32 / sample_rate.max(1) as f32;
            let result = recognizer.run(&samples, sample_rate);
            let (text, tokens, times) = match result {
                Some(result) => (
                    result.text.trim().to_string(),
                    result.tokens,
                    result.timestamps,
                ),
                None => (String::new(), Vec::new(), None),
            };

            let segments = match times {
                Some(times) if !tokens.is_empty() && times.len() == tokens.len() => {
                    segments_from_tokens(&tokens, &times, duration)
                }
                _ => recognizer.segments_by_speech(&samples, sample_rate, &text, duration),
            };

            Ok(Transcript {
                text,
                segments,
                language: recognizer.language.clone(),
                duration,
            })
        })
    }

    /// Transcribe a clip in speech-sized chunks, reporting each finished
    /// cue as soon as it is decoded. The first cues therefore appear after
    /// a few seconds even for a long recording, instead of after one full
    /// pass. The returned transcript has the same shape as
    /// [`Self::transcribe_detailed`]; its text is assembled from the cues
    /// because every chunk is decoded on its own.
    ///
    /// Each chunk is decoded under the recognizer lock, but the lock is
    /// released before `on_segment` runs: a caller streaming to a slow
    /// client must not stall every other transcription. It also means a
    /// panic in the callback cannot poison the lock mid-decode.
    pub fn transcribe_progressive<F>(
        &self,
        wav: &[u8],
        model: Option<&str>,
        mut on_segment: F,
    ) -> Result<Transcript>
    where
        F: FnMut(&TranscriptSegment),
    {
        let (samples, sample_rate) = decode_clip(wav)?;
        let rate = sample_rate.max(1);
        let duration = samples.len() as f32 / rate as f32;
        let (manifest, dir) = {
            let roots = self.roots();
            model_manifest_in(&roots, model)?
        };
        let key = manifest.id.clone();
        let mut language = None;
        let mut segments = Vec::new();
        for (start, end) in stream_chunks(&samples, sample_rate.max(1) as u32) {
            let offset = start as f32 / rate as f32;
            let chunk_duration = (end - start) as f32 / rate as f32;
            let chunk = &samples[start..end];
            let (mut cues, chunk_language) =
                self.with_loaded(&key, &manifest, &dir, |recognizer| {
                    let (text, tokens, times) = match recognizer.run(chunk, rate) {
                        Some(result) => (
                            result.text.trim().to_string(),
                            result.tokens,
                            result.timestamps,
                        ),
                        None => (String::new(), Vec::new(), None),
                    };
                    let cues = match times {
                        Some(times) if !tokens.is_empty() && times.len() == tokens.len() => {
                            segments_from_tokens(&tokens, &times, chunk_duration)
                        }
                        _ => recognizer.segments_by_speech(chunk, rate, &text, chunk_duration),
                    };
                    Ok((cues, recognizer.language.clone()))
                })?;
            language = chunk_language;
            for cue in &mut cues {
                cue.start = (cue.start + offset).min(duration);
                cue.end = (cue.end + offset).min(duration);
            }
            for cue in cues {
                if cue.text.trim().is_empty() {
                    continue;
                }
                on_segment(&cue);
                segments.push(cue);
            }
        }
        let text = join_text(segments.iter().map(|segment| segment.text.as_str()));
        Ok(Transcript {
            text,
            segments,
            language,
            duration,
        })
    }

    /// Run `f` with the requested model loaded (or the default when
    /// `model` is `None`), keeping load and decode under the same lock so
    /// two requests never load the same model twice. Loaded models stay
    /// cached: a live partial on the fast model and the final pass on the
    /// accurate one alternate without re-reading the weights.
    fn with_recognizer<T>(
        &self,
        model: Option<&str>,
        f: impl FnOnce(&Recognizer) -> Result<T>,
    ) -> Result<T> {
        let (manifest, dir) = {
            let roots = self.roots();
            model_manifest_in(&roots, model)?
        };
        self.with_loaded(&manifest.id, &manifest, &dir, f)
    }

    /// Run `f` on an already resolved model, loading it if needed. The lock
    /// covers only this call, and a poisoned map from a previous panic is
    /// recovered instead of failing every later request forever.
    fn with_loaded<T>(
        &self,
        key: &str,
        manifest: &Manifest,
        dir: &Path,
        f: impl FnOnce(&Recognizer) -> Result<T>,
    ) -> Result<T> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !guard.contains_key(key) {
            guard.insert(key.to_string(), Recognizer::load(manifest, dir)?);
        }
        f(guard.get(key).expect("loaded above"))
    }
}

/// Resolve a model file named by the manifest, failing before the ONNX
/// session is created when it is missing.
fn stt_file(dir: &Path, name: &str, what: &str) -> Result<PathBuf> {
    if name.is_empty() {
        return Err(CoreError::Load(format!(
            "stt manifest is missing the {what} file name"
        )));
    }
    let path = dir.join(name);
    if !path.is_file() {
        return Err(CoreError::Load(format!(
            "missing STT {what} file {}",
            path.display()
        )));
    }
    Ok(path)
}

/// Resolve a directory named by the manifest (Qwen3-ASR's tokenizer).
fn stt_dir(dir: &Path, name: &str, what: &str) -> Result<PathBuf> {
    if name.is_empty() {
        return Err(CoreError::Load(format!(
            "stt manifest is missing the {what} directory name"
        )));
    }
    let path = dir.join(name);
    if !path.is_dir() {
        return Err(CoreError::Load(format!(
            "missing STT {what} directory {}",
            path.display()
        )));
    }
    Ok(path)
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

impl Recognizer {
    fn load(manifest: &Manifest, dir: &Path) -> Result<Self> {
        let stt = manifest
            .stt
            .as_ref()
            .ok_or_else(|| CoreError::Load("stt manifest missing an [stt] section".into()))?;

        let mut config = OfflineRecognizerConfig::default();
        let language = match stt.engine.as_str() {
            "sense_voice" => {
                let model = stt_file(dir, &stt.model, "model")?;
                config.model_config.sense_voice = OfflineSenseVoiceModelConfig {
                    model: Some(path_string(&model)),
                    language: Some(stt.language.clone()),
                    use_itn: stt.use_itn,
                };
                config.model_config.tokens =
                    Some(path_string(&stt_file(dir, &stt.tokens, "tokens")?));
                (stt.language != "auto" && !stt.language.is_empty()).then(|| stt.language.clone())
            }
            "fire_red_asr_ctc" => {
                let model = stt_file(dir, &stt.model, "model")?;
                config.model_config.fire_red_asr_ctc = OfflineFireRedAsrCtcModelConfig {
                    model: Some(path_string(&model)),
                };
                config.model_config.tokens =
                    Some(path_string(&stt_file(dir, &stt.tokens, "tokens")?));
                // FireRedASR2 detects the language (zh/en/dialects) itself.
                None
            }
            "fire_red_asr" => {
                let encoder = stt_file(dir, &stt.encoder, "encoder")?;
                let decoder = stt_file(dir, &stt.decoder, "decoder")?;
                config.model_config.fire_red_asr = OfflineFireRedAsrModelConfig {
                    encoder: Some(path_string(&encoder)),
                    decoder: Some(path_string(&decoder)),
                };
                config.model_config.tokens =
                    Some(path_string(&stt_file(dir, &stt.tokens, "tokens")?));
                None
            }
            "qwen3_asr" => {
                let conv_frontend = stt_file(dir, &stt.conv_frontend, "conv frontend")?;
                let encoder = stt_file(dir, &stt.encoder, "encoder")?;
                let decoder = stt_file(dir, &stt.decoder, "decoder")?;
                let tokenizer = stt_dir(dir, &stt.tokenizer, "tokenizer")?;
                config.model_config.qwen3_asr = OfflineQwen3ASRModelConfig {
                    conv_frontend: Some(path_string(&conv_frontend)),
                    encoder: Some(path_string(&encoder)),
                    decoder: Some(path_string(&decoder)),
                    tokenizer: Some(path_string(&tokenizer)),
                    ..Default::default()
                };
                // Qwen3-ASR reads its own tokenizer directory; the shared
                // token table is not used.
                config.model_config.tokens = Some(String::new());
                None
            }
            other => {
                return Err(CoreError::Load(format!(
                    "unsupported STT engine: {other} (expected sense_voice, fire_red_asr_ctc, \
                     fire_red_asr or qwen3_asr)"
                )));
            }
        };
        config.model_config.num_threads = stt.num_threads.max(1);
        config.model_config.debug = false;

        let recognizer = crate::onnx::with_fallback("stt", |provider| {
            config.model_config.provider = Some(provider.to_string());
            OfflineRecognizer::create(&config)
        })
        .ok_or_else(|| {
            CoreError::Load(format!("failed to create the {} recognizer", stt.engine))
        })?;
        Ok(Self {
            recognizer,
            language,
        })
    }

    fn run(&self, samples: &[f32], sample_rate: i32) -> Option<OfflineRecognizerResult> {
        let stream = self.recognizer.create_stream();
        stream.accept_waveform(sample_rate, samples);
        self.recognizer.decode(&stream);
        stream.get_result()
    }

    fn text(&self, samples: &[f32], sample_rate: i32) -> String {
        self.run(samples, sample_rate)
            .map(|result| result.text.trim().to_string())
            .unwrap_or_default()
    }

    /// Fallback for models without token timestamps: split the clip on
    /// pauses, recognize each chunk, and use the chunk bounds as its cue.
    fn segments_by_speech(
        &self,
        samples: &[f32],
        sample_rate: i32,
        full_text: &str,
        duration: f32,
    ) -> Vec<TranscriptSegment> {
        let rate = sample_rate.max(1) as f32;
        let chunks =
            crate::audio::speech_chunks(samples, sample_rate.max(1) as u32, FALLBACK_GAP_SECS);
        let mut segments = Vec::new();
        if chunks.len() > 1 {
            for (start, end) in chunks {
                let text = self.text(&samples[start..end], sample_rate);
                if text.is_empty() {
                    continue;
                }
                segments.push(TranscriptSegment {
                    start: start as f32 / rate,
                    end: (end as f32 / rate).min(duration),
                    text,
                });
            }
        }
        if segments.is_empty() && !full_text.is_empty() {
            let (start, end) = speech_bounds(samples, sample_rate.max(1) as u32, duration);
            segments.push(TranscriptSegment {
                start,
                end: end.max(start + 0.05).min(duration),
                text: full_text.to_string(),
            });
        }
        monotonic(segments, duration)
    }
}

/// Decode and reject empty clips, the one error every caller reports.
fn decode_clip(wav: &[u8]) -> Result<(Vec<f32>, i32)> {
    let (samples, sample_rate) = decode_wav(wav)?;
    if samples.is_empty() {
        return Err(CoreError::UserError(i18n::Message::new(Key::EmptyClip)));
    }
    Ok((samples, sample_rate))
}

/// Split a clip into streaming decode chunks at pauses, merging short
/// speech runs up to the target size. Continuous speech is cut near the
/// hard cap at its quietest window so a word is not sliced.
fn stream_chunks(samples: &[f32], sample_rate: u32) -> Vec<(usize, usize)> {
    let rate = sample_rate.max(1) as f32;
    let target = (STREAM_CHUNK_SECS * rate) as usize;
    let hard = (STREAM_MAX_CHUNK_SECS * rate) as usize;
    let ranges = crate::audio::speech_chunks(samples, sample_rate, STREAM_GAP_SECS);
    if ranges.is_empty() {
        return (!samples.is_empty())
            .then_some((0, samples.len()))
            .into_iter()
            .collect();
    }

    let mut chunks = Vec::new();
    let mut open: Option<(usize, usize)> = None;
    for (start, end) in ranges {
        match open {
            Some((chunk_start, _)) if end - chunk_start <= target => {
                open = Some((chunk_start, end));
            }
            Some((chunk_start, chunk_end)) => {
                push_chunk(&mut chunks, samples, chunk_start, chunk_end, hard, rate);
                open = Some((start, end));
            }
            None => open = Some((start, end)),
        }
    }
    if let Some((start, end)) = open {
        push_chunk(&mut chunks, samples, start, end, hard, rate);
    }
    chunks
}

/// Append one chunk, splitting it at quiet windows until it fits `hard`.
fn push_chunk(
    out: &mut Vec<(usize, usize)>,
    samples: &[f32],
    start: usize,
    end: usize,
    hard: usize,
    rate: f32,
) {
    let mut pos = start;
    while end.saturating_sub(pos) > hard {
        let cut = quiet_cut(samples, pos, pos + hard, rate);
        out.push((pos, cut));
        pos = cut;
    }
    if end > pos {
        out.push((pos, end));
    }
}

/// The quietest 30 ms window in the last two seconds before `cap`, so a
/// forced cut lands in a gap between words when one exists.
fn quiet_cut(samples: &[f32], start: usize, cap: usize, rate: f32) -> usize {
    let cap = cap.min(samples.len());
    let window = ((STREAM_CUT_WINDOW_SECS * rate) as usize).max(1);
    let search = (STREAM_CUT_SEARCH_SECS * rate) as usize;
    let from = cap.saturating_sub(search).max(start + window);
    let mut best = cap;
    let mut best_energy = f32::INFINITY;
    let mut pos = from;
    while pos + window <= cap {
        let energy: f32 = samples[pos..pos + window]
            .iter()
            .map(|s| s.abs())
            .sum::<f32>()
            / window as f32;
        // `<=` keeps the latest window on a tie, maximizing retained length.
        if energy <= best_energy {
            best_energy = energy;
            best = pos + window / 2;
        }
        pos += window;
    }
    best.clamp(start + 1, cap)
}

/// Join per-cue text. CJK cues need no separator; Latin ones do.
fn join_text<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let (Some(previous), Some(next)) = (out.chars().last(), part.chars().next()) {
            if !is_cjk(previous) && !is_cjk(next) && !previous.is_whitespace() {
                out.push(' ');
            }
        }
        out.push_str(part);
    }
    out
}

/// Whether a character belongs to a script written without word spaces.
fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F // CJK punctuation
            | 0x3040..=0x30FF // kana
            | 0x3400..=0x4DBF // CJK extension A
            | 0x4E00..=0x9FFF // CJK unified ideographs
            | 0xF900..=0xFAFF // compatibility ideographs
            | 0xFF00..=0xFFEF // full-width forms
    )
}

/// Leading/trailing speech bounds in seconds, from energy alone.
fn speech_bounds(samples: &[f32], sample_rate: u32, duration: f32) -> (f32, f32) {
    let profile = crate::audio::silence_profile(samples, sample_rate);
    let start = profile.leading_secs.clamp(0.0, duration);
    let end = (duration - profile.trailing_secs).max(start);
    (start, end)
}

/// Aggregate token timestamps into sentence-sized cues.
fn segments_from_tokens(tokens: &[String], times: &[f32], duration: f32) -> Vec<TranscriptSegment> {
    let at = |i: usize| times[i].clamp(0.0, duration);
    let mut out = Vec::new();
    let mut text = String::new();
    let mut start = 0.0f32;
    let mut last = 0.0f32;
    let mut open = false;

    for (i, token) in tokens.iter().enumerate() {
        let piece = token.replace('\u{2581}', " "); // SentencePiece word marker
        if !open {
            if piece.trim().is_empty() {
                continue;
            }
            start = at(i);
            open = true;
        }
        text.push_str(&piece);
        last = at(i);

        let next = times.get(i + 1).map(|_| at(i + 1));
        let gap_break = next.is_some_and(|next| next - last >= PAUSE_BREAK_SECS);
        let soft_break = last - start >= COMMA_BREAK_SECS && ends_with_comma(&text);
        let too_long =
            last - start >= MAX_SEGMENT_SECS || text.trim().chars().count() >= MAX_SEGMENT_CHARS;
        if closes_sentence(&text) || gap_break || soft_break || too_long {
            let end = match next {
                Some(next) if next - last <= 0.6 => next,
                _ => last + TOKEN_TAIL_SECS,
            };
            out.push(TranscriptSegment {
                start,
                end: end.min(duration),
                text: clean(&text),
            });
            text.clear();
            open = false;
        }
    }
    if open && !text.trim().is_empty() {
        out.push(TranscriptSegment {
            start,
            end: (last + TOKEN_TAIL_SECS).min(duration),
            text: clean(&text),
        });
    }
    out.retain(|segment| !segment.text.is_empty());
    monotonic(out, duration)
}

/// Normalize spacing left by SentencePiece markers.
fn clean(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether the accumulated text ends a sentence. A period between digits
/// is a decimal point, not a stop.
fn closes_sentence(text: &str) -> bool {
    let trimmed = text.trim_end();
    let Some(last) = trimmed.chars().last() else {
        return false;
    };
    match last {
        '。' | '！' | '？' | '!' | '?' | '…' | '；' | ';' => true,
        '.' => !trimmed
            .chars()
            .rev()
            .nth(1)
            .is_some_and(|previous| previous.is_ascii_digit()),
        _ => false,
    }
}

fn ends_with_comma(text: &str) -> bool {
    matches!(text.trim_end().chars().last(), Some('，' | ','))
}

/// Enforce non-decreasing starts and `end >= start`, clamped to the clip.
fn monotonic(mut segments: Vec<TranscriptSegment>, duration: f32) -> Vec<TranscriptSegment> {
    let mut previous = 0.0f32;
    for segment in &mut segments {
        segment.start = segment.start.clamp(previous, duration);
        segment.end = segment
            .end
            .clamp(segment.start, duration.max(segment.start));
        previous = segment.start;
    }
    segments
}

/// Find an installed STT manifest across several models directories. The
/// highest-priority directory wins. Within it, an explicitly requested
/// model id wins; otherwise the most recently installed model does.
pub fn model_manifest_in(
    models_roots: &[PathBuf],
    preferred: Option<&str>,
) -> Result<(Manifest, PathBuf)> {
    for root in models_roots {
        if let Ok(found) = model_manifest_one(root, preferred) {
            return Ok(found);
        }
    }
    Err(CoreError::Load(
        "no speech-to-text model installed; download one from the Models page".into(),
    ))
}

fn model_manifest_one(models_root: &Path, preferred: Option<&str>) -> Result<(Manifest, PathBuf)> {
    let mut found: Vec<(PathBuf, Manifest)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(models_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let manifest_path = path.join("engine.json");
            if let Ok(raw) = std::fs::read_to_string(&manifest_path) {
                if let Ok(manifest) = serde_json::from_str::<Manifest>(&raw) {
                    if manifest.kind.as_str() == "stt" {
                        found.push((path, manifest));
                    }
                }
            }
        }
    }
    // An id that is not installed falls back to the default rather than
    // failing: the UI can keep a stale choice without breaking a run.
    let chosen = preferred
        .and_then(|id| {
            found
                .iter()
                .find(|(_, manifest)| manifest.id == id)
                .cloned()
        })
        .or_else(|| {
            found.into_iter().max_by_key(|(p, _)| {
                std::fs::metadata(p.join("engine.json"))
                    .and_then(|m| m.modified())
                    .ok()
            })
        });
    match chosen {
        Some((dir, manifest)) => Ok((manifest, dir)),
        None => Err(CoreError::Load(
            "no speech-to-text model installed; download one from the Models page".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|token| token.to_string()).collect()
    }

    #[test]
    fn empty_dir_has_no_model() {
        let dir = std::env::temp_dir().join(format!("laverock-stt-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(model_manifest_in(std::slice::from_ref(&dir), None).is_err());
        assert!(!Transcriber::new(&dir).available());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_poisoned_recognizer_lock_is_recovered() {
        let dir = std::env::temp_dir().join(format!("laverock-stt-poison-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let transcriber = Transcriber::new(&dir);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = transcriber.inner.lock().unwrap();
            panic!("poison the recognizer map");
        }));

        let manifest: Manifest = serde_json::from_str(
            r#"{"id":"stt-poison","kind":"stt","name":"Poison",
               "stt":{"model":"missing.onnx","tokens":"tokens.txt"}}"#,
        )
        .unwrap();
        // The lock is recovered, so the failure is the missing model file,
        // not a poisoned mutex that would break every later request.
        let error = transcriber
            .with_loaded("stt-poison", &manifest, &dir, |_| Ok::<(), CoreError>(()))
            .unwrap_err();
        assert!(
            error.to_string().contains("missing STT model"),
            "the lock should be recovered, got: {error}"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn finds_stt_manifest_and_skips_tts() {
        let dir = std::env::temp_dir().join(format!("laverock-stt-find-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("tts-model")).unwrap();
        std::fs::write(
            dir.join("tts-model/engine.json"),
            r#"{"id":"t","kind":"kokoro","name":"t","kokoro":{}}"#,
        )
        .unwrap();
        let stt = dir.join("stt-model");
        std::fs::create_dir_all(&stt).unwrap();
        std::fs::write(
            stt.join("engine.json"),
            r#"{"id":"s","kind":"stt","name":"s",
               "stt":{"model":"model.int8.onnx","tokens":"tokens.txt"}}"#,
        )
        .unwrap();

        let (manifest, path) = model_manifest_in(std::slice::from_ref(&dir), None).unwrap();
        assert_eq!(manifest.kind, crate::manifest::EngineKind::Stt);
        assert_eq!(path, stt);
        assert!(Transcriber::new(&dir).available());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prefers_the_requested_model_and_falls_back_when_missing() {
        let dir = std::env::temp_dir().join(format!("laverock-stt-prefer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for id in ["stt-fast", "stt-accurate"] {
            let model = dir.join(id);
            std::fs::create_dir_all(&model).unwrap();
            std::fs::write(
                model.join("engine.json"),
                format!(
                    r#"{{"id":"{id}","kind":"stt","name":"{id}",
                       "stt":{{"model":"model.int8.onnx","tokens":"tokens.txt"}}}}"#
                ),
            )
            .unwrap();
        }

        let (manifest, path) =
            model_manifest_in(std::slice::from_ref(&dir), Some("stt-fast")).unwrap();
        assert_eq!(manifest.id, "stt-fast");
        assert_eq!(path, dir.join("stt-fast"));

        // A stale id (model deleted) falls back to an installed model.
        let (manifest, _) =
            model_manifest_in(std::slice::from_ref(&dir), Some("stt-gone")).unwrap();
        assert!(
            manifest.id == "stt-fast" || manifest.id == "stt-accurate",
            "fell back to an installed model, got {}",
            manifest.id
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_both_stt_engine_manifests() {
        let manifest: Manifest = serde_json::from_str(
            r#"{"id":"stt-firered","kind":"stt","name":"FireRedASR2",
               "stt":{"engine":"fire_red_asr_ctc","model":"model.int8.onnx",
                      "tokens":"tokens.txt","num_threads":4}}"#,
        )
        .unwrap();
        let stt = manifest.stt.unwrap();
        assert_eq!(stt.engine, "fire_red_asr_ctc");
        assert_eq!(stt.num_threads, 4);

        // The older SenseVoice manifest still parses with its defaults.
        let manifest: Manifest = serde_json::from_str(
            r#"{"id":"stt-sensevoice","kind":"stt","name":"SenseVoice",
               "stt":{"model":"model.int8.onnx","tokens":"tokens.txt"}}"#,
        )
        .unwrap();
        assert_eq!(manifest.stt.unwrap().engine, "sense_voice");
    }

    #[test]
    fn parses_aed_and_qwen3_manifests() {
        let manifest: Manifest = serde_json::from_str(
            r#"{"id":"stt-firered-aed","kind":"stt","name":"FireRedASR2 AED",
               "stt":{"engine":"fire_red_asr","encoder":"encoder.int8.onnx",
                      "decoder":"decoder.int8.onnx","tokens":"tokens.txt"}}"#,
        )
        .unwrap();
        let stt = manifest.stt.unwrap();
        assert_eq!(stt.engine, "fire_red_asr");
        assert_eq!(stt.encoder, "encoder.int8.onnx");

        let manifest: Manifest = serde_json::from_str(
            r#"{"id":"stt-qwen3","kind":"stt","name":"Qwen3-ASR",
               "stt":{"engine":"qwen3_asr","conv_frontend":"conv_frontend.onnx",
                      "encoder":"encoder.int8.onnx","decoder":"decoder.int8.onnx",
                      "tokenizer":"tokenizer"}}"#,
        )
        .unwrap();
        let stt = manifest.stt.unwrap();
        assert_eq!(stt.engine, "qwen3_asr");
        assert_eq!(stt.tokenizer, "tokenizer");
        assert!(stt.tokens.is_empty());
    }

    #[test]
    fn splits_token_timestamps_at_punctuation() {
        let tokens = tokens(&["你", "好", "！", "世", "界", "。"]);
        let times = [0.0, 0.2, 0.4, 1.0, 1.2, 1.4];
        let segments = segments_from_tokens(&tokens, &times, 2.0);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].text, "你好！");
        assert_eq!(segments[0].start, 0.0);
        assert!((segments[0].end - 1.0).abs() < 1e-6);
        assert_eq!(segments[1].text, "世界。");
        assert!((segments[1].start - 1.0).abs() < 1e-6);
    }

    #[test]
    fn splits_on_long_pauses_and_keeps_times_monotonic() {
        // No punctuation at all: the silence carries the split.
        let tokens = tokens(&["a", "b", "c", "d"]);
        let times = [0.1, 0.3, 2.0, 2.2];
        let segments = segments_from_tokens(&tokens, &times, 3.0);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].text, "ab");
        // The long pause is dead air, so the cue ends shortly after the
        // last token instead of lingering until the next one starts.
        assert!((segments[0].end - 0.65).abs() < 1e-6);
        assert_eq!(segments[1].text, "cd");
        assert!(segments[0].start <= segments[1].start);
        assert!(segments[0].end <= segments[1].end);
        for segment in &segments {
            assert!(segment.end >= segment.start);
            assert!(segment.end <= 3.0);
        }
    }

    #[test]
    fn word_markers_become_spaces() {
        let tokens = tokens(&["\u{2581}Hello", "\u{2581}world", "."]);
        let times = [0.0, 0.4, 0.8];
        let segments = segments_from_tokens(&tokens, &times, 1.5);
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].text, "Hello world.");
    }

    #[test]
    fn a_decimal_point_does_not_end_a_sentence() {
        assert!(!closes_sentence("3."));
        assert!(closes_sentence("done."));
        assert!(closes_sentence("好。"));
    }

    #[test]
    fn long_text_is_force_split() {
        let pieces: Vec<String> = (0..30).map(|_| "字".to_string()).collect();
        let times: Vec<f32> = (0..30).map(|i| i as f32 * 0.4).collect();
        let segments = segments_from_tokens(&pieces, &times, 12.5);
        assert!(segments.len() >= 2);
        for segment in &segments {
            assert!(segment.text.chars().count() <= MAX_SEGMENT_CHARS);
            // The cue may extend to the next token, just past the budget.
            assert!(segment.end - segment.start <= MAX_SEGMENT_SECS + 1.0);
        }
    }

    #[test]
    fn empty_token_stream_yields_no_segments() {
        assert!(segments_from_tokens(&[], &[], 1.0).is_empty());
    }

    fn tone(secs: f32, rate: u32) -> Vec<f32> {
        (0..(secs * rate as f32) as usize)
            .map(|i| (i as f32 * 0.05).sin() * 0.3)
            .collect()
    }

    #[test]
    fn streaming_chunks_split_on_pauses_and_cap_continuous_speech() {
        let rate = 16_000u32;

        // Three utterances separated by a second of silence.
        let mut samples = Vec::new();
        for _ in 0..3 {
            samples.extend(tone(4.0, rate));
            samples.extend(vec![0.0f32; rate as usize]);
        }
        let chunks = stream_chunks(&samples, rate);
        assert!(chunks.len() >= 2, "pauses should end chunks: {chunks:?}");
        for pair in chunks.windows(2) {
            assert!(pair[0].1 <= pair[1].0, "chunks overlap: {chunks:?}");
        }

        // Continuous speech has no pause to cut at, so the hard cap applies
        // and the quiet cut still keeps every chunk within it.
        let long = stream_chunks(&tone(45.0, rate), rate);
        let hard = (STREAM_MAX_CHUNK_SECS * rate as f32) as usize;
        assert_eq!(long.len(), 3);
        for (start, end) in &long {
            assert!(end > start);
            assert!(end - start <= hard);
            assert!(*end <= (45.0 * rate as f32) as usize);
        }
        assert!(long.last().unwrap().1 > (44.0 * rate as f32) as usize);
    }

    #[test]
    fn streaming_text_joins_cjk_without_spaces() {
        assert_eq!(join_text(["你好。", "世界。"].into_iter()), "你好。世界。");
        assert_eq!(join_text(["Hello.", "World."].into_iter()), "Hello. World.");
        assert_eq!(join_text(["", "  "].into_iter()), "");
    }
}
