//! Shared long-text segmentation.
//!
//! Engines that synthesize one utterance per call have a length at which
//! their decoder starts dropping words, repeating phrases or running out of
//! token budget. This module finds sentence boundaries (CJK full stops,
//! ASCII `. ? !` at a word end, semicolons and paragraph breaks), packs whole
//! sentences into pieces no longer than the engine's budget, and drives the
//! per-piece synthesis and the final join.
//!
//! Packing is deliberately greedy: two sentences share a piece whenever they
//! fit, so a paragraph is split as few times as its sentences allow. Only a
//! single sentence longer than the budget is cut further, first at commas,
//! colons or spaces and finally at a character boundary.

use crate::{Audio, CoreError, ProgressEvent, Result, SpeechEngine, SynthRequest};
use std::time::Duration;

/// How an engine wants long text broken up before synthesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LongTextPolicy {
    /// Longest piece handed to one engine call, in characters.
    pub max_chars: usize,
    /// Silence inserted between pieces, in milliseconds.
    pub pause_ms: u32,
    /// Extra delay before a follow-up call. Runtimes that crash when
    /// launched back to back (MOSS-TTS's llama.cpp build) need this.
    pub launch_pause_ms: u32,
}

/// Persistence for the pieces of a long-text synthesis.
///
/// The caller keys the cache by everything that affects the audio (engine,
/// text, voice, parameters), so piece indices stay stable across runs. The
/// manager reads a piece before synthesizing it and stores each finished
/// piece right away, which lets a cancelled or crashed run resume from the
/// last piece it completed.
pub trait SegmentCache: Send + Sync {
    /// A previously finished piece, if the cache still holds one.
    fn get(&self, index: usize) -> Option<Audio>;
    /// Store one finished piece. Failures are deliberately non-fatal: the
    /// audio is still usable for the current run.
    fn put(&self, index: usize, audio: &Audio);
    /// The whole text finished, so there is nothing left to resume. Called
    /// only after every piece has been produced.
    fn complete(&self);
}

/// Characters that end a sentence. `.` is handled separately so decimals and
/// abbreviations survive.
const ENDERS: &[char] = &['。', '！', '？', '；', '…', '!', '?', ';'];

/// Closing marks that belong to the sentence before them.
const TRAILERS: &[char] = &[
    '”', '’', '」', '』', '）', ')', '》', '】', '"', '\'', ']', '〕', '〉',
];

/// Punctuation that can end a clause when a single sentence is too long.
const SOFT_CUTS: &[char] = &['，', ',', '、', '：', ':', ' ', '\t', '—', '–'];

/// Common abbreviations whose trailing dot does not end a sentence.
const ABBREVIATIONS: &[&str] = &[
    "mr.", "mrs.", "ms.", "dr.", "prof.", "sr.", "jr.", "st.", "vs.", "etc.", "e.g.", "i.e.",
    "a.m.", "p.m.",
];

/// Split `text` into pieces of at most `max_chars` characters. Whitespace
/// around a cut is dropped; everything else is preserved in order.
///
/// Returns an empty vector for blank input.
pub fn split(text: &str, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(1);
    let mut pieces = Vec::new();
    let mut current = String::new();
    // Whether the previous sentence ended with a line break. A paragraph
    // break is kept inside the piece as a newline instead of forcing a cut,
    // so a run of short lines still needs only one engine call.
    let mut after_line_break = false;

    for (start, end) in sentence_ranges(text) {
        let raw = &text[start..end];
        let sentence = raw.trim();
        if sentence.is_empty() {
            continue;
        }
        let breaks_line = raw.ends_with('\n');
        let chars = sentence.chars().count();
        if chars > max_chars {
            flush(&mut pieces, &mut current);
            for part in split_overlong(sentence, max_chars) {
                pieces.push(part);
            }
            after_line_break = breaks_line;
            continue;
        }
        let separator = if current.is_empty() {
            0
        } else if after_line_break {
            1
        } else {
            spacer(&current, sentence)
        };
        if !current.is_empty() && current.chars().count() + separator + chars > max_chars {
            flush(&mut pieces, &mut current);
        }
        if !current.is_empty() {
            if after_line_break {
                current.push('\n');
            } else if spacer(&current, sentence) > 0 {
                current.push(' ');
            }
        }
        current.push_str(sentence);
        after_line_break = breaks_line;
    }
    flush(&mut pieces, &mut current);
    pieces
}

/// Error reported when a piece loop notices the job was cancelled.
fn cancelled() -> CoreError {
    CoreError::Synth("synthesis cancelled".into())
}

/// Synthesize a request piece by piece when the engine declares a
/// [`LongTextPolicy`] and the text is over its budget. Returns the engine's
/// single call unchanged otherwise.
pub fn synthesize_long(
    engine: &dyn SpeechEngine,
    req: &SynthRequest,
    policy: LongTextPolicy,
) -> Result<Audio> {
    let segments = split(&req.text, policy.max_chars);
    if segments.len() < 2 {
        if req.control.cancelled() {
            return Err(cancelled());
        }
        // The engine may still take tens of seconds to load its weights;
        // keep the UI from showing a bare spinner.
        if let Some(progress) = &req.progress {
            progress(ProgressEvent::Stage(format!(
                "Synthesizing {}",
                engine.name()
            )));
        }
        let audio = engine.synthesize(req)?;
        emit(req, &audio)?;
        // Nothing was split, so a successful call leaves nothing to
        // resume; clear anything an older split policy left behind.
        if let Some(cache) = &req.segment_cache {
            cache.complete();
        }
        return Ok(audio);
    }

    let total = segments.len();
    let mut merged: Option<Audio> = None;
    let mut resumed = 0usize;
    for (index, segment) in segments.into_iter().enumerate() {
        // Stopping between pieces keeps a cancelled job from synthesizing
        // the rest of a long text.
        if req.control.cancelled() {
            return Err(cancelled());
        }
        let cached = req
            .segment_cache
            .as_ref()
            .and_then(|cache| cache.get(index));
        let audio = match cached {
            Some(audio) => {
                resumed += 1;
                audio
            }
            None => {
                if index > 0 && policy.launch_pause_ms > 0 {
                    // Some runtimes corrupt their heap when started back to back.
                    std::thread::sleep(Duration::from_millis(u64::from(policy.launch_pause_ms)));
                }
                if let Some(progress) = &req.progress {
                    progress(ProgressEvent::Stage(segment_stage(index, total, resumed)));
                }
                let mut piece_req = req.clone();
                piece_req.text = segment;
                let audio = engine.synthesize(&piece_req)?;
                // Store before streaming it out: a sink that goes away must
                // not cost the piece that was just generated.
                if let Some(cache) = &req.segment_cache {
                    cache.put(index, &audio);
                }
                audio
            }
        };
        // The pause belongs to the piece that follows, so the streamed
        // pieces concatenate to exactly the merged result.
        let audio = if index > 0 && policy.pause_ms > 0 {
            with_leading_pause(audio, policy.pause_ms)
        } else {
            audio
        };
        emit(req, &audio)?;
        match &mut merged {
            None => merged = Some(audio),
            Some(merged) => join(merged, audio)?,
        }
    }
    // Every piece was already on disk; there is no fresh synthesis stage to
    // carry the count, so report the resume on its own.
    if resumed == total {
        report_resume(req, resumed, total);
    }
    // Every piece is done, so a later identical request must synthesize
    // afresh instead of replaying this result.
    if let Some(cache) = &req.segment_cache {
        cache.complete();
    }
    merged.ok_or_else(|| CoreError::Synth("long-text split produced no segments".into()))
}

/// Stage text for the piece at `index`, mentioning how much of the run was
/// resumed so the UI can show that progress survived a cancellation.
fn segment_stage(index: usize, total: usize, resumed: usize) -> String {
    if resumed > 0 {
        format!(
            "Synthesizing segment {}/{} ({resumed}/{total} already done)",
            index + 1,
            total
        )
    } else {
        format!("Synthesizing segment {}/{}", index + 1, total)
    }
}

/// Tell the UI that a cancelled or crashed run is being continued.
fn report_resume(req: &SynthRequest, resumed: usize, total: usize) {
    if let Some(progress) = &req.progress {
        progress(ProgressEvent::Stage(format!(
            "Resuming: {resumed}/{total} segments already done"
        )));
    }
}

/// Hand a finished piece to the streaming sink, if the caller asked for one.
/// `false` means the consumer went away, so the rest is not worth generating.
fn emit(req: &SynthRequest, audio: &Audio) -> Result<()> {
    if let Some(sink) = &req.audio {
        if !sink(audio.clone()) {
            return Err(CoreError::Synth("audio stream closed".into()));
        }
    }
    Ok(())
}

/// Prepend `pause_ms` of silence, for a piece that follows another one.
pub fn with_leading_pause(mut audio: Audio, pause_ms: u32) -> Audio {
    if pause_ms == 0 {
        return audio;
    }
    let samples = (audio.sample_rate.max(0) as f64 * f64::from(pause_ms) / 1000.0).round() as usize;
    if samples > 0 {
        let mut padded = Vec::with_capacity(samples + audio.samples.len());
        padded.resize(samples, 0.0);
        padded.extend_from_slice(&audio.samples);
        audio.samples = padded;
    }
    audio
}

/// Append `part` to `merged`. The inter-piece pause is already in `part`.
fn join(merged: &mut Audio, part: Audio) -> Result<()> {
    if merged.sample_rate != part.sample_rate {
        return Err(CoreError::Synth(format!(
            "engine returned mixed sample rates ({} Hz then {} Hz)",
            merged.sample_rate, part.sample_rate
        )));
    }
    merged.samples.extend_from_slice(&part.samples);
    Ok(())
}

fn flush(pieces: &mut Vec<String>, current: &mut String) {
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        pieces.push(trimmed.to_string());
    }
    current.clear();
}

/// Whether concatenating two sentences needs a space between them. CJK text
/// reads without one; Latin words would collide (`end.Start`).
fn spacer(left: &str, right: &str) -> usize {
    let last = left.chars().last();
    let first = right.chars().next();
    let latin_start = first.is_some_and(|c| c.is_ascii_alphanumeric());
    let last_has_space = last.is_some_and(char::is_whitespace);
    if latin_start && !last_has_space {
        1
    } else {
        0
    }
}

/// Byte ranges of sentences in `text`. The range ends after any closing
/// quotes, brackets or repeated punctuation attached to the sentence.
fn sentence_ranges(text: &str) -> Vec<(usize, usize)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut ranges = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        let (byte, ch) = chars[i];
        let ends =
            ch == '\n' || ENDERS.contains(&ch) || (ch == '.' && ascii_period_ends(text, &chars, i));
        if !ends {
            i += 1;
            continue;
        }
        let mut end = byte + ch.len_utf8();
        // Attach closing marks and any further sentence punctuation.
        let mut j = i + 1;
        while j < chars.len() {
            let (next_byte, next) = chars[j];
            let attached =
                TRAILERS.contains(&next) || ENDERS.contains(&next) || (next == '.' && ch == '.');
            if !attached {
                break;
            }
            end = next_byte + next.len_utf8();
            j += 1;
        }
        if !text[start..end].trim().is_empty() {
            ranges.push((start, end));
        }
        start = end;
        i = j;
    }
    if start < text.len() && !text[start..].trim().is_empty() {
        ranges.push((start, text.len()));
    }
    ranges
}

/// Whether the `.` at `chars[i]` closes a sentence. A dot inside a number
/// (`3.14`) or directly followed by more text is a decimal or an initial;
/// common abbreviations (`Mr.`) stay with the following word.
fn ascii_period_ends(text: &str, chars: &[(usize, char)], i: usize) -> bool {
    match chars.get(i + 1).map(|(_, c)| *c) {
        None => !is_abbreviation(text, chars[i].0),
        Some(next) if next.is_whitespace() => !is_abbreviation(text, chars[i].0),
        _ => false,
    }
}

fn is_abbreviation(text: &str, byte: usize) -> bool {
    let head = text[..byte + 1].to_ascii_lowercase();
    ABBREVIATIONS.iter().any(|abbr| head.ends_with(abbr))
}

/// Break a sentence that is longer than the budget, preferring a comma,
/// colon or space near the limit and falling back to a hard character cut.
fn split_overlong(sentence: &str, max_chars: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = sentence;
    while rest.chars().count() > max_chars {
        let cut = choose_cut(rest, max_chars);
        if cut == 0 {
            break;
        }
        let (head, tail) = rest.split_at(cut);
        if !head.trim().is_empty() {
            parts.push(head.trim().to_string());
        }
        rest = tail.trim_start();
    }
    if !rest.trim().is_empty() {
        parts.push(rest.trim().to_string());
    }
    parts
}

fn choose_cut(text: &str, max_chars: usize) -> usize {
    let limit = text
        .char_indices()
        .nth(max_chars)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len());
    let half = text
        .char_indices()
        .nth(max_chars / 2)
        .map(|(byte, _)| byte)
        .unwrap_or(0);
    text.char_indices()
        .filter(|(byte, ch)| *byte >= half && *byte < limit && SOFT_CUTS.contains(ch))
        .map(|(byte, ch)| byte + ch.len_utf8())
        .next_back()
        .unwrap_or(limit)
}

#[cfg(test)]
mod tests {
    use super::{split, synthesize_long, LongTextPolicy, SegmentCache};
    use crate::{Audio, Result, SpeechEngine, SynthRequest};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };

    #[test]
    fn packs_whole_sentences_up_to_the_limit() {
        // Eight characters is "句子一。句子二。", so both sentences share a
        // piece instead of each sentence starting a call of its own.
        assert_eq!(
            split("句子一。句子二。句子三。", 8),
            vec!["句子一。句子二。", "句子三。"]
        );
    }

    #[test]
    fn keeps_closing_quotes_with_their_sentence() {
        assert_eq!(
            split("他说：“好。”下一句。", 7),
            vec!["他说：“好。”", "下一句。"]
        );
    }

    #[test]
    fn hard_splits_text_without_punctuation() {
        let text = "字".repeat(450);
        let chunks = split(&text, 200);
        assert_eq!(chunks.len(), 3);
        assert!(chunks.iter().all(|c| c.chars().count() <= 200));
        assert_eq!(chunks.concat(), text);
    }

    #[test]
    fn prefers_spaces_for_english() {
        let text = "word ".repeat(60);
        let chunks = split(&text, 200);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|c| c.chars().count() <= 200));
        for chunk in &chunks {
            assert!(chunk.starts_with("word"), "{chunk:?}");
            assert!(chunk.ends_with("word"), "{chunk:?}");
        }
        assert_eq!(
            chunks.join(" ").split_whitespace().collect::<Vec<_>>(),
            text.split_whitespace().collect::<Vec<_>>()
        );
    }

    #[test]
    fn english_sentences_keep_their_separating_space() {
        assert_eq!(
            split("Hello there. How are you? I am fine.", 200),
            vec!["Hello there. How are you? I am fine."]
        );
    }

    #[test]
    fn decimals_and_abbreviations_do_not_split() {
        assert_eq!(
            split("The value is 3.14159 today, Dr. Smith said.", 200),
            vec!["The value is 3.14159 today, Dr. Smith said."]
        );
    }

    #[test]
    fn paragraph_breaks_stay_inside_a_piece() {
        assert_eq!(split("第一段\n第二段", 200), vec!["第一段\n第二段"]);
    }

    #[test]
    fn blank_input_produces_nothing() {
        assert!(split("  \n ", 200).is_empty());
    }

    #[test]
    fn short_text_stays_in_one_piece() {
        assert_eq!(split("一句话。", 200), vec!["一句话。"]);
    }

    #[test]
    fn long_sentence_cuts_at_a_comma_when_it_can() {
        let text = format!("{}，{}。", "甲".repeat(12), "乙".repeat(12));
        let chunks = split(&text, 16);
        assert_eq!(chunks, vec!["甲".repeat(12) + "，", "乙".repeat(12) + "。"]);
    }

    /// Records every text it was asked to synthesize and returns one sample.
    struct Recorder {
        texts: Arc<Mutex<Vec<String>>>,
        sample_rate: i32,
    }

    impl SpeechEngine for Recorder {
        fn id(&self) -> &str {
            "recorder"
        }
        fn name(&self) -> &str {
            "Recorder"
        }
        fn synthesize(&self, req: &SynthRequest) -> Result<Audio> {
            self.texts.lock().unwrap().push(req.text.clone());
            Ok(Audio::mono(vec![1.0], self.sample_rate))
        }
    }

    fn request(text: &str) -> SynthRequest {
        SynthRequest {
            text: text.to_string(),
            prompt_text: None,
            prompt_samples: Vec::new(),
            prompt_sr: 0,
            speed: 1.0,
            num_steps: 1,
            params: Default::default(),
            input_samples: Vec::new(),
            input_sr: 0,
            progress: None,
            audio: None,
            segment_cache: None,
            control: Default::default(),
        }
    }

    #[test]
    fn segmented_synthesis_joins_with_a_pause() {
        let texts = Arc::new(Mutex::new(Vec::new()));
        let engine = Recorder {
            texts: texts.clone(),
            sample_rate: 1000,
        };
        let policy = LongTextPolicy {
            max_chars: 8,
            pause_ms: 100,
            launch_pause_ms: 0,
        };
        let audio = synthesize_long(&engine, &request("句子一。句子二。句子三。"), policy).unwrap();
        assert_eq!(*texts.lock().unwrap(), vec!["句子一。句子二。", "句子三。"]);
        // 1 + 100 samples of pause + 1.
        assert_eq!(audio.samples.len(), 102);
        assert_eq!(audio.samples[0], 1.0);
        assert_eq!(audio.samples[100], 0.0);
        assert_eq!(audio.samples[101], 1.0);
    }

    #[test]
    fn short_text_is_passed_through_once() {
        let texts = Arc::new(Mutex::new(Vec::new()));
        let engine = Recorder {
            texts: texts.clone(),
            sample_rate: 1000,
        };
        let policy = LongTextPolicy {
            max_chars: 200,
            pause_ms: 100,
            launch_pause_ms: 0,
        };
        let audio = synthesize_long(&engine, &request("一句话。"), policy).unwrap();
        assert_eq!(*texts.lock().unwrap(), vec!["一句话。"]);
        assert_eq!(audio.samples.len(), 1);
    }

    #[test]
    fn short_text_is_streamed_once() {
        let engine = Recorder {
            texts: Arc::new(Mutex::new(Vec::new())),
            sample_rate: 1000,
        };
        let policy = LongTextPolicy {
            max_chars: 200,
            pause_ms: 100,
            launch_pause_ms: 0,
        };
        let seen: Arc<Mutex<Vec<Audio>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_seen = seen.clone();
        let mut req = request("一句话。");
        req.audio = Some(Arc::new(move |audio| {
            sink_seen.lock().unwrap().push(audio);
            true
        }));
        synthesize_long(&engine, &req, policy).unwrap();
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn streaming_sink_receives_each_piece_in_order() {
        let engine = Recorder {
            texts: Arc::new(Mutex::new(Vec::new())),
            sample_rate: 1000,
        };
        let policy = LongTextPolicy {
            max_chars: 8,
            pause_ms: 100,
            launch_pause_ms: 0,
        };
        let seen: Arc<Mutex<Vec<Audio>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_seen = seen.clone();
        let mut req = request("句子一。句子二。句子三。");
        req.audio = Some(Arc::new(move |audio| {
            sink_seen.lock().unwrap().push(audio);
            true
        }));
        let merged = synthesize_long(&engine, &req, policy).unwrap();

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        // Concatenating what the sink saw reproduces the merged audio,
        // including the pause in front of the second piece.
        let joined: Vec<f32> = seen
            .iter()
            .flat_map(|audio| audio.samples.iter().copied())
            .collect();
        assert_eq!(joined, merged.samples);
        assert_eq!(seen[1].samples[0], 0.0);
        assert_eq!(seen[1].samples[100], 1.0);
    }

    #[test]
    fn a_closed_sink_stops_segmented_synthesis() {
        let engine = Recorder {
            texts: Arc::new(Mutex::new(Vec::new())),
            sample_rate: 1000,
        };
        let policy = LongTextPolicy {
            max_chars: 8,
            pause_ms: 100,
            launch_pause_ms: 0,
        };
        let mut req = request("句子一。句子二。句子三。");
        req.audio = Some(Arc::new(|_| false));
        let err = synthesize_long(&engine, &req, policy).unwrap_err();
        assert!(
            err.to_string().contains("audio stream closed"),
            "unexpected error: {err}"
        );
    }

    /// In-memory stand-in for the server's on-disk piece cache.
    struct RecordingCache {
        pieces: Mutex<Vec<Option<Audio>>>,
        completed: AtomicBool,
    }

    impl RecordingCache {
        fn new(pieces: Vec<Option<Audio>>) -> Self {
            Self {
                pieces: Mutex::new(pieces),
                completed: AtomicBool::new(false),
            }
        }

        fn empty() -> Self {
            Self::new(Vec::new())
        }

        fn completed(&self) -> bool {
            self.completed.load(Ordering::SeqCst)
        }

        fn stored(&self) -> Vec<usize> {
            self.pieces
                .lock()
                .unwrap()
                .iter()
                .enumerate()
                .filter_map(|(index, piece)| piece.as_ref().map(|_| index))
                .collect()
        }
    }

    impl SegmentCache for RecordingCache {
        fn get(&self, index: usize) -> Option<Audio> {
            self.pieces.lock().unwrap().get(index).cloned().flatten()
        }

        fn put(&self, index: usize, audio: &Audio) {
            let mut pieces = self.pieces.lock().unwrap();
            if pieces.len() <= index {
                pieces.resize(index + 1, None);
            }
            pieces[index] = Some(audio.clone());
        }

        fn complete(&self) {
            self.completed.store(true, Ordering::SeqCst);
        }
    }

    fn three_pieces() -> LongTextPolicy {
        LongTextPolicy {
            max_chars: 5,
            pause_ms: 100,
            launch_pause_ms: 0,
        }
    }

    #[test]
    fn finished_pieces_are_reused_instead_of_synthesized_again() {
        let texts = Arc::new(Mutex::new(Vec::new()));
        let engine = Recorder {
            texts: texts.clone(),
            sample_rate: 1000,
        };
        let cache = Arc::new(RecordingCache::new(vec![
            Some(Audio::mono(vec![0.5], 1000)),
            Some(Audio::mono(vec![0.6], 1000)),
        ]));
        let mut req = request("句子一。句子二。句子三。");
        req.segment_cache = Some(cache.clone());

        let audio = synthesize_long(&engine, &req, three_pieces()).unwrap();

        // Only the missing third piece reached the engine.
        assert_eq!(*texts.lock().unwrap(), vec!["句子三。"]);
        // The cached pieces are joined with the same pauses as fresh ones:
        // 0.5, pause, 0.6, pause, 1.0.
        assert_eq!(audio.samples.len(), 203);
        assert_eq!(audio.samples[0], 0.5);
        assert_eq!(audio.samples[101], 0.6);
        assert_eq!(audio.samples[202], 1.0);
        // The new piece was stored and the run marked complete.
        assert_eq!(cache.stored(), vec![0, 1, 2]);
        assert!(cache.completed());
    }

    #[test]
    fn a_completed_run_fills_and_clears_the_cache() {
        let engine = Recorder {
            texts: Arc::new(Mutex::new(Vec::new())),
            sample_rate: 1000,
        };
        let cache = Arc::new(RecordingCache::empty());
        let mut req = request("句子一。句子二。句子三。");
        req.segment_cache = Some(cache.clone());

        synthesize_long(&engine, &req, three_pieces()).unwrap();

        assert_eq!(cache.stored(), vec![0, 1, 2]);
        assert!(cache.completed());
    }

    #[test]
    fn a_cancelled_run_keeps_what_finished() {
        let engine = Recorder {
            texts: Arc::new(Mutex::new(Vec::new())),
            sample_rate: 1000,
        };
        let cache = Arc::new(RecordingCache::empty());
        let mut req = request("句子一。句子二。句子三。");
        req.audio = Some(Arc::new(|_| false));
        req.segment_cache = Some(cache.clone());

        synthesize_long(&engine, &req, three_pieces()).unwrap_err();

        // The first piece was persisted before the sink rejected it, and
        // the cache is not cleared, so the next attempt resumes.
        assert_eq!(cache.stored(), vec![0]);
        assert!(!cache.completed());
    }

    #[test]
    fn a_run_that_fits_in_one_piece_clears_a_stale_cache() {
        let engine = Recorder {
            texts: Arc::new(Mutex::new(Vec::new())),
            sample_rate: 1000,
        };
        // Pieces from an older split policy must not survive a successful
        // run that no longer splits at all.
        let cache = Arc::new(RecordingCache::new(vec![Some(Audio::mono(
            vec![0.5],
            1000,
        ))]));
        let mut req = request("一句话。");
        req.segment_cache = Some(cache.clone());

        synthesize_long(
            &engine,
            &req,
            LongTextPolicy {
                max_chars: 200,
                pause_ms: 100,
                launch_pause_ms: 0,
            },
        )
        .unwrap();

        assert!(cache.completed());
    }
}
