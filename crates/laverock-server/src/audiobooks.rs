//! Audiobook projects: chapters made of text segments, each with its own
//! voice, trim and gain, synthesized into one whole-book export.
//!
//! Layout (one directory per book):
//!   <data_dir>/audiobooks/<id>/book.json
//!   <data_dir>/audiobooks/<id>/segments/<segment>.mp3
//!   <data_dir>/audiobooks/<id>/exports/book.wav | book.mp3 | book.m4b
//!
//! The model is deliberately independent of the subtitle projects: a book
//! has no source clip and no timeline, only an ordered chapter/paragraph
//! structure. Generated audio is cached per segment as MP3 (a fraction of
//! the space a per-segment WAV would take) and invalidated when the wording,
//! voice, trim, gain, engine or effect preset changes.

use crate::{
    export::audio_to_mp3_at,
    profiles::ProfileStore,
    reference::{is_valid_id, new_id, write_atomic},
};
use laverock_core::{
    decode_wav, encode_wav, pronounce::Replacement, resample_mono, trim_silence, trim_silence_with,
    Audio, CoreError, EffectChain, EngineManager, Result, SynthRequest,
};
use rusty_mp3::Mp3Decoder;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const BOOK_FILE: &str = "book.json";
pub(crate) const SEGMENT_DIR: &str = "segments";
const EXPORT_DIR: &str = "exports";
const MAX_SEGMENT_CHARS: usize = 20_000;
const MAX_CHAPTER_TITLE_CHARS: usize = 200;
/// Segment caches are speech, mono, and often 16/24 kHz; 128 kbps keeps the
/// cache from becoming the quality ceiling for final exports while still
/// being a fraction of a per-segment WAV. Exports default to this bitrate and
/// are capped by it: re-encoding the cache higher adds no information.
pub(crate) const SEGMENT_BITRATE_KBPS: u32 = 128;
/// Exports may go lower than the cache for distribution, but not below this.
pub(crate) const MIN_EXPORT_BITRATE_KBPS: u32 = 16;

/// Keep a requested export bitrate within what the segment cache can supply.
pub(crate) fn clamp_export_bitrate(requested: u32) -> u32 {
    requested.clamp(MIN_EXPORT_BITRATE_KBPS, SEGMENT_BITRATE_KBPS)
}

/// A voice selector is either a saved profile id or a preset speaker encoded
/// as `speaker:<value>`. The editor shows both in one dropdown; encoding the
/// preset leaves the book model (and its per-segment override) unchanged.
pub(crate) const PRESET_VOICE_PREFIX: &str = "speaker:";

/// The preset speaker named by a `speaker:<value>` selector.
pub(crate) fn preset_speaker(voice_id: &str) -> Option<&str> {
    voice_id
        .trim()
        .strip_prefix(PRESET_VOICE_PREFIX)
        .map(str::trim)
        .filter(|speaker| !speaker.is_empty())
}

/// Resolve the book's raw parameter values against the engine manifest.
/// The preset-voice parameter is owned by the voice selector, so it is
/// removed here; a per-segment voice inserts it again when one is chosen.
pub(crate) fn synthesis_params(
    manager: &EngineManager,
    engine_id: &str,
    raw: &std::collections::BTreeMap<String, String>,
) -> Result<std::collections::BTreeMap<String, serde_json::Value>> {
    let specs = manager.parameters(engine_id)?;
    let mut params = crate::params::resolve(&specs, raw)?;
    if let Some(spec) = preset_param(&specs) {
        params.remove(&spec.name);
    }
    Ok(params)
}

/// The engine parameter that selects a preset voice. Qwen and Ming call it
/// `speaker`, Kokoro calls it `voice`; other choice parameters (language,
/// num_beams, …) are not voices.
pub(crate) fn preset_param(
    params: &[laverock_core::ParamSpec],
) -> Option<&laverock_core::ParamSpec> {
    params
        .iter()
        .find(|p| p.name == "speaker" && !p.options.is_empty())
        .or_else(|| {
            params
                .iter()
                .find(|p| p.name == "voice" && !p.options.is_empty())
        })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudiobookSegment {
    pub id: String,
    #[serde(default)]
    pub text: String,
    /// Empty means the book's default voice; an engine-default voice is
    /// also represented by an empty id.
    #[serde(default)]
    pub voice_id: String,
    #[serde(default = "default_trim")]
    pub trim: bool,
    #[serde(default)]
    pub gain_db: f32,
    /// Ad-hoc `原文 => 替换` overrides applied only to this segment's text
    /// before synthesis. The displayed text keeps the original wording; a
    /// changed list invalidates the cached audio like any other edit.
    #[serde(default)]
    pub pronunciations: Vec<Replacement>,
    /// Skip the global and book-wide pronunciation tables for this segment.
    #[serde(default)]
    pub ignore_global_pronounce: bool,
    /// Server-owned: relative path of the generated WAV.
    #[serde(default)]
    pub tts_path: String,
    #[serde(default)]
    pub tts_duration: f32,
    #[serde(default = "default_status")]
    pub status: String,
}

fn default_trim() -> bool {
    true
}

fn default_status() -> String {
    "pending".to_string()
}

impl Default for AudiobookSegment {
    fn default() -> Self {
        Self {
            id: String::new(),
            text: String::new(),
            voice_id: String::new(),
            trim: default_trim(),
            gain_db: 0.0,
            pronunciations: Vec::new(),
            ignore_global_pronounce: false,
            tts_path: String::new(),
            tts_duration: 0.0,
            status: default_status(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chapter {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub segments: Vec<AudiobookSegment>,
}

impl Chapter {
    fn new(id: &str) -> Self {
        Self {
            id: id.to_string(),
            title: String::new(),
            segments: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Export {
    pub name: String,
    pub path: String,
    /// `wav`, `mp3` or `m4b`.
    pub kind: String,
    /// Display title: the book name, or the chapter title for a split MP3.
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Audiobook {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub engine_id: String,
    #[serde(default)]
    pub voice_id: String,
    /// Raw engine parameter values from the editor's control grid, keyed by
    /// manifest parameter name. Validated against the engine on save and
    /// resolved to typed values when a segment is synthesized.
    #[serde(default)]
    pub params: std::collections::BTreeMap<String, String>,
    /// `原文 => 替换` entries applied to every segment of this book. The
    /// global table comes first, these entries override it, and a segment's
    /// own list overrides both. A changed list invalidates the audio of the
    /// segments that still use the book-wide tables.
    #[serde(default)]
    pub pronunciations: Vec<Replacement>,
    /// Saved effect preset applied to every generated segment. Empty means
    /// no chain; changing it invalidates the cached segment audio.
    #[serde(default)]
    pub effect_preset: String,
    #[serde(default = "default_paragraph_gap")]
    pub paragraph_gap_ms: u32,
    #[serde(default = "default_chapter_gap")]
    pub chapter_gap_ms: u32,
    #[serde(default)]
    pub chapters: Vec<Chapter>,
    #[serde(default)]
    pub exports: Vec<Export>,
    #[serde(default = "default_revision")]
    pub revision: u32,
    pub created_at: u64,
    pub updated_at: u64,
}

fn default_paragraph_gap() -> u32 {
    350
}

fn default_chapter_gap() -> u32 {
    1_500
}

fn default_revision() -> u32 {
    1
}

/// Fields an edit may change. `None` leaves a field untouched; an empty
/// string clears an engine/voice/preset choice.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Update {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub engine_id: Option<String>,
    #[serde(default)]
    pub voice_id: Option<String>,
    #[serde(default)]
    pub params: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    pub pronunciations: Option<Vec<Replacement>>,
    #[serde(default)]
    pub effect_preset: Option<String>,
    #[serde(default)]
    pub paragraph_gap_ms: Option<u32>,
    #[serde(default)]
    pub chapter_gap_ms: Option<u32>,
    #[serde(default)]
    pub chapters: Option<Vec<Chapter>>,
}

pub struct AudiobookStore {
    root: PathBuf,
}

impl AudiobookStore {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let root = data_dir.join("audiobooks");
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    pub fn create(&self, name: &str, engine_id: &str, voice_id: &str) -> Result<Audiobook> {
        let name = clean_name(name)?;
        let now = now_secs();
        let book = Audiobook {
            id: new_id('b'),
            name,
            engine_id: clean_id(engine_id),
            voice_id: clean_id(voice_id),
            params: std::collections::BTreeMap::new(),
            pronunciations: Vec::new(),
            effect_preset: String::new(),
            paragraph_gap_ms: default_paragraph_gap(),
            chapter_gap_ms: default_chapter_gap(),
            chapters: vec![Chapter::new("c1")],
            exports: Vec::new(),
            revision: 1,
            created_at: now,
            updated_at: now,
        };
        fs::create_dir_all(self.dir(&book.id)?)?;
        self.save(&book)?;
        Ok(book)
    }

    /// Newest first.
    pub fn list(&self) -> Result<Vec<Audiobook>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let Ok(id) = entry.file_name().into_string() else {
                continue;
            };
            if let Ok(book) = self.load(&id) {
                out.push(book);
            }
        }
        out.sort_by_key(|book| std::cmp::Reverse(book.updated_at));
        Ok(out)
    }

    pub fn get(&self, id: &str) -> Result<Audiobook> {
        self.load(id)
    }

    pub fn update(&self, id: &str, patch: Update) -> Result<Audiobook> {
        let mut book = self.load(id)?;
        let engine_changed = patch
            .engine_id
            .as_deref()
            .is_some_and(|engine| clean_id(engine) != book.engine_id);
        let preset_changed = patch
            .effect_preset
            .as_deref()
            .is_some_and(|preset| clean_id(preset) != book.effect_preset);
        let params_changed = patch
            .params
            .as_ref()
            .is_some_and(|params| clean_params(params) != book.params);
        // The book-level voice is the fallback for segments without their
        // own voice, so changing it invalidates exactly those segments.
        let voice_changed = patch
            .voice_id
            .as_deref()
            .is_some_and(|voice| clean_id(voice) != book.voice_id);
        // Book-wide overrides reach every segment that does not opt out of
        // the global table, so a change invalidates exactly those segments.
        let mut next_pronunciations = patch.pronunciations.clone();
        if let Some(list) = next_pronunciations.as_mut() {
            laverock_core::pronounce::sanitize(list);
        }
        let pronunciations_changed = next_pronunciations
            .as_ref()
            .is_some_and(|list| *list != book.pronunciations);

        if let Some(name) = patch.name.as_deref() {
            book.name = clean_name(name)?;
        }
        if let Some(engine) = patch.engine_id.as_deref() {
            book.engine_id = clean_id(engine);
        }
        if let Some(voice) = patch.voice_id.as_deref() {
            book.voice_id = clean_id(voice);
        }
        if let Some(params) = patch.params.as_ref() {
            book.params = clean_params(params);
        } else if engine_changed {
            // Parameters are engine-specific; a switch without new values
            // must not leave the old engine's keys behind.
            book.params.clear();
        }
        if let Some(list) = next_pronunciations {
            book.pronunciations = list;
        }
        if let Some(preset) = patch.effect_preset.as_deref() {
            book.effect_preset = clean_id(preset);
        }
        if let Some(gap) = patch.paragraph_gap_ms {
            book.paragraph_gap_ms = gap.min(5_000);
        }
        if let Some(gap) = patch.chapter_gap_ms {
            book.chapter_gap_ms = gap.min(10_000);
        }
        if let Some(mut chapters) = patch.chapters {
            normalize_chapters(&mut chapters)?;
            let dir = self.dir(id)?;
            keep_generated_audio(
                &dir,
                &book.chapters,
                &mut chapters,
                engine_changed || preset_changed || params_changed,
                voice_changed,
                pronunciations_changed,
            );
            book.chapters = chapters;
        } else if engine_changed || preset_changed || params_changed {
            let dir = self.dir(id)?;
            clear_generated_audio(&dir, &mut book.chapters);
        } else if voice_changed {
            let dir = self.dir(id)?;
            clear_inherited_voice_audio(&dir, &mut book.chapters);
        } else if pronunciations_changed {
            let dir = self.dir(id)?;
            clear_book_pronunciation_audio(&dir, &mut book.chapters);
        }
        book.revision += 1;
        book.updated_at = now_secs();
        self.save(&book)?;
        Ok(book)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let dir = self.dir(id)?;
        if !dir.is_dir() {
            return Err(CoreError::NotFound(id.to_string()));
        }
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    /// Drop every book's generated segment audio and mark the segments
    /// pending again. Called when the global pronunciation table changes,
    /// since it affects text that was already synthesized.
    pub fn invalidate_all_audio(&self) -> Result<()> {
        for mut book in self.list()? {
            let dir = self.dir(&book.id)?;
            let mut touched = false;
            for segment in book
                .chapters
                .iter_mut()
                .flat_map(|chapter| chapter.segments.iter_mut())
            {
                if segment.tts_path.is_empty() && segment.status == default_status() {
                    continue;
                }
                let previous = segment.clone();
                segment.tts_path.clear();
                segment.tts_duration = 0.0;
                segment.status = default_status();
                remove_segment_files(&dir, &segment.id, Some(&previous));
                touched = true;
            }
            if touched {
                book.updated_at = now_secs();
                self.save(&book)?;
            }
        }
        Ok(())
    }

    /// Mark forced-run targets pending on the book currently on disk, keeping
    /// their cached audio. Only the status is touched, so edits made while
    /// the job starts are preserved.
    pub(crate) fn mark_segments_pending(
        &self,
        book_id: &str,
        segment_ids: &[String],
    ) -> Result<()> {
        let mut book = match self.load(book_id) {
            Ok(book) => book,
            Err(CoreError::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        let mut changed = false;
        for segment in book
            .chapters
            .iter_mut()
            .flat_map(|chapter| chapter.segments.iter_mut())
        {
            if segment_ids.iter().any(|id| id == &segment.id) && segment.status != default_status()
            {
                segment.status = default_status();
                changed = true;
            }
        }
        if changed {
            self.save(&book)?;
        }
        Ok(())
    }

    /// Record one finished segment on the book currently on disk.
    ///
    /// A synthesis job works from the book snapshot taken when it started,
    /// while the user can keep editing. Reload the book and only write the
    /// segment's cached-audio fields when the segment and the book-level
    /// synthesis settings still match what the run used. `audio` is the
    /// duration, or `None` for a failed segment.
    pub(crate) fn record_segment_result(
        &self,
        book_id: &str,
        segment_id: &str,
        inputs: &SegmentInputs,
        audio: Option<f32>,
    ) -> Result<()> {
        let mut book = match self.load(book_id) {
            Ok(book) => book,
            // The book was deleted while the job ran.
            Err(CoreError::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        let Some((chapter, index)) = find_segment_pos(&book, segment_id) else {
            return Ok(());
        };
        if !inputs.matches(&book, &book.chapters[chapter].segments[index]) {
            return Ok(());
        }
        let segment = &mut book.chapters[chapter].segments[index];
        match audio {
            Some(duration) => {
                segment.tts_path = format!("{SEGMENT_DIR}/{segment_id}.mp3");
                segment.tts_duration = duration;
                segment.status = "done".to_string();
            }
            None => segment.status = "failed".to_string(),
        }
        self.save(&book)
    }

    /// Path of a segment's generated audio. The id becomes a file name, so
    /// only a valid id is accepted. New caches are MP3; older books may
    /// still point at a `.wav` file through `tts_path`.
    pub fn segment_file(&self, book_id: &str, segment_id: &str) -> Result<PathBuf> {
        if !is_valid_id(segment_id) {
            return Err(CoreError::NotFound(segment_id.to_string()));
        }
        Ok(self
            .dir(book_id)?
            .join(SEGMENT_DIR)
            .join(format!("{segment_id}.mp3")))
    }

    /// Resolve the cached file recorded on a segment, rejecting paths that
    /// could escape the book directory.
    pub fn cached_segment_file(
        &self,
        book_id: &str,
        segment: &AudiobookSegment,
    ) -> Result<PathBuf> {
        let relative = segment.tts_path.as_str();
        if !relative.starts_with("segments/") || relative.contains("..") || relative.contains('\\')
        {
            return Err(CoreError::BadRequest(
                "invalid segment audio path".to_string(),
            ));
        }
        Ok(self.dir(book_id)?.join(relative))
    }

    /// Encode and store one segment's audio as MP3.
    pub fn write_segment_audio(
        &self,
        book_id: &str,
        segment_id: &str,
        audio: &Audio,
    ) -> Result<PathBuf> {
        let path = self.segment_file(book_id, segment_id)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mp3 = audio_to_mp3_at(audio, SEGMENT_BITRATE_KBPS)?;
        write_atomic(&path, &mp3)?;
        // A book generated before the MP3 switch may still have a WAV here.
        let _ = fs::remove_file(path.with_extension("wav"));
        Ok(path)
    }

    /// Cached audio bytes plus the HTTP content type for a segment.
    pub fn segment_media(
        &self,
        book_id: &str,
        segment_id: &str,
    ) -> Result<(Vec<u8>, &'static str)> {
        let book = self.load(book_id)?;
        let segment = find_segment(&book, segment_id)
            .ok_or_else(|| CoreError::NotFound(segment_id.to_string()))?;
        if segment.tts_path.is_empty() {
            return Err(CoreError::NotFound(format!("{book_id}/{segment_id}")));
        }
        let path = self.cached_segment_file(book_id, segment)?;
        let content_type = if segment.tts_path.ends_with(".mp3") {
            "audio/mpeg"
        } else {
            "audio/wav"
        };
        Ok((fs::read(path)?, content_type))
    }

    /// Store a finished export and record it on the book.
    pub fn write_export(
        &self,
        book_id: &str,
        name: &str,
        kind: &str,
        title: &str,
        bytes: &[u8],
    ) -> Result<Audiobook> {
        let name = export_file_name(name)?;
        let dir = self.dir(book_id)?.join(EXPORT_DIR);
        fs::create_dir_all(&dir)?;
        // A name-specific temp file keeps concurrent WAV and MP3 exports
        // from sharing (and corrupting) one another's partial file.
        let tmp = dir.join(format!(".{name}.tmp"));
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, dir.join(name))?;
        self.record_export(book_id, name, kind, title)
    }

    /// Move an already-written export file (e.g. ffmpeg's M4B output) into
    /// place and record it on the book.
    pub fn write_export_from_path(
        &self,
        book_id: &str,
        name: &str,
        kind: &str,
        title: &str,
        source: &Path,
    ) -> Result<Audiobook> {
        let name = export_file_name(name)?;
        let dir = self.dir(book_id)?.join(EXPORT_DIR);
        fs::create_dir_all(&dir)?;
        fs::rename(source, dir.join(name))?;
        self.record_export(book_id, name, kind, title)
    }

    pub fn record_export(
        &self,
        book_id: &str,
        name: &str,
        kind: &str,
        title: &str,
    ) -> Result<Audiobook> {
        let name = export_file_name(name)?;
        let mut book = self.load(book_id)?;
        book.exports.retain(|export| export.name != name);
        book.exports.push(Export {
            name: name.to_string(),
            path: format!("{EXPORT_DIR}/{name}"),
            kind: kind.to_string(),
            title: title.to_string(),
        });
        book.updated_at = now_secs();
        self.save(&book)?;
        Ok(book)
    }

    /// Directory holding a book's finished exports.
    pub fn export_dir(&self, book_id: &str) -> Result<PathBuf> {
        Ok(self.dir(book_id)?.join(EXPORT_DIR))
    }

    pub fn export_file(&self, book_id: &str, name: &str) -> Result<Vec<u8>> {
        let book = self.load(book_id)?;
        let export = book
            .exports
            .iter()
            .find(|export| export.name == name)
            .ok_or_else(|| CoreError::NotFound(name.to_string()))?;
        Ok(fs::read(self.dir(book_id)?.join(&export.path))?)
    }

    fn load(&self, id: &str) -> Result<Audiobook> {
        let path = self.dir(id)?.join(BOOK_FILE);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(CoreError::NotFound(id.to_string()));
            }
            Err(e) => return Err(e.into()),
        };
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn save(&self, book: &Audiobook) -> Result<()> {
        let path = self.dir(&book.id)?.join(BOOK_FILE);
        write_atomic(&path, &serde_json::to_vec_pretty(book)?)
    }

    fn dir(&self, id: &str) -> Result<PathBuf> {
        if !is_valid_id(id) {
            return Err(CoreError::NotFound(id.to_string()));
        }
        Ok(self.root.join(id))
    }
}

fn find_segment<'a>(book: &'a Audiobook, segment_id: &str) -> Option<&'a AudiobookSegment> {
    book.chapters
        .iter()
        .flat_map(|chapter| chapter.segments.iter())
        .find(|segment| segment.id == segment_id)
}

fn find_segment_pos(book: &Audiobook, segment_id: &str) -> Option<(usize, usize)> {
    book.chapters
        .iter()
        .enumerate()
        .find_map(|(chapter, value)| {
            value
                .segments
                .iter()
                .position(|segment| segment.id == segment_id)
                .map(|segment| (chapter, segment))
        })
}

/// The reference clip handed to the engine, prepared like the synthesize
/// endpoint prepares an uploaded prompt. A preset voice has no clip; it
/// names an engine parameter value instead.
pub struct Voice {
    samples: Vec<f32>,
    sample_rate: i32,
    text: Option<String>,
    /// Engine parameter name and value for a preset voice selector.
    preset: Option<(String, String)>,
}

fn prepare_voice(
    profiles: &ProfileStore,
    manager: &EngineManager,
    engine_id: &str,
    voice_id: &str,
) -> Result<Voice> {
    let voice_id = voice_id.trim();
    if voice_id.is_empty() {
        return Ok(Voice {
            samples: Vec::new(),
            sample_rate: 0,
            text: None,
            preset: None,
        });
    }
    if let Some(speaker) = preset_speaker(voice_id) {
        let params = manager.parameters(engine_id)?;
        let param = preset_param(&params).ok_or_else(|| {
            CoreError::BadRequest(format!("engine {engine_id} has no preset voices"))
        })?;
        return Ok(Voice {
            samples: Vec::new(),
            sample_rate: 0,
            text: None,
            preset: Some((param.name.clone(), speaker.to_string())),
        });
    }
    let limit = manager.reference_limit_secs(engine_id).unwrap_or(15.0);
    let combined = profiles.reference(voice_id, limit)?;
    let (samples, rate) = decode_wav(&combined.wav)?;
    let trimmed = trim_silence(&samples, rate.max(1) as u32, 0.10);
    if trimmed.is_empty() {
        return Err(CoreError::UserError(laverock_core::i18n::Message::new(
            laverock_core::i18n::Key::ReferenceSilent,
        )));
    }
    Ok(Voice {
        samples: trimmed.into_owned(),
        sample_rate: rate,
        text: Some(combined.text).filter(|text| !text.trim().is_empty()),
        preset: None,
    })
}

/// One segment to synthesize: either a stored segment or an unsaved preview
/// from the editor.
pub struct SegmentInput<'a> {
    pub text: &'a str,
    /// Ad-hoc pronunciation overrides for this segment only.
    pub pronunciations: &'a [Replacement],
    pub voice_id: &'a str,
    pub trim: bool,
    pub gain_db: f32,
}

/// Synthesize one segment and apply its trim, gain and the book's effect
/// chain. Voices are cached by resolved id, so a book with many segments
/// only loads each reference clip once.
#[allow(clippy::too_many_arguments)]
pub fn synthesize_segment(
    manager: &EngineManager,
    profiles: &ProfileStore,
    chain: &EffectChain,
    engine_id: &str,
    default_voice: &str,
    speed: f32,
    num_steps: i32,
    base_params: &std::collections::BTreeMap<String, serde_json::Value>,
    input: SegmentInput<'_>,
    voices: &mut HashMap<String, Voice>,
    control: &laverock_core::RunControl,
) -> Result<Audio> {
    let voice_id = if input.voice_id.trim().is_empty() {
        default_voice.trim().to_string()
    } else {
        input.voice_id.trim().to_string()
    };
    if !voices.contains_key(&voice_id) {
        let voice = prepare_voice(profiles, manager, engine_id, &voice_id)?;
        voices.insert(voice_id.clone(), voice);
    }
    let voice = &voices[&voice_id];
    let mut params = base_params.clone();
    if let Some((name, value)) = &voice.preset {
        params.insert(name.clone(), serde_json::Value::String(value.clone()));
    }
    // Only the engine sees the override; the book keeps the original text.
    let text = input.text.trim();
    let spoken = laverock_core::pronounce::apply(text, input.pronunciations)
        .map_err(|e| CoreError::BadRequest(e.to_string()))?;
    let spoken = if spoken.trim().is_empty() {
        text.to_string()
    } else {
        spoken
    };
    // Clone engines may read digits with a Chinese frontend even in English
    // sentences; spell numbers out after the user's own overrides.
    let spoken = laverock_core::textnorm::expand_english_numbers(&spoken).into_owned();
    let request = SynthRequest {
        text: spoken,
        prompt_text: voice.text.clone(),
        prompt_samples: voice.samples.clone(),
        prompt_sr: voice.sample_rate,
        speed,
        num_steps,
        params,
        input_samples: Vec::new(),
        input_sr: 0,
        progress: None,
        audio: None,
        segment_cache: None,
        control: control.clone(),
    };
    let audio = manager.synthesize(engine_id, &request)?;
    let mut audio = Audio::mono(audio.samples, audio.sample_rate);
    if input.trim {
        // A short head margin keeps a codec click or hiss before the first
        // voiced frame out of the segment; the tail keeps its 100 ms decay.
        let trimmed =
            trim_silence_with(&audio.samples, audio.sample_rate.max(1) as u32, 0.02, 0.10);
        if !trimmed.is_empty() {
            audio.samples = trimmed.into_owned();
        }
    }
    if input.gain_db != 0.0 {
        let gain = 10f32.powf(input.gain_db / 20.0);
        for sample in &mut audio.samples {
            *sample = (*sample * gain).clamp(-1.0, 1.0);
        }
    }
    if chain.is_empty() {
        Ok(audio)
    } else {
        chain.apply(&audio)
    }
}

/// The (chapter, segment) positions a run will synthesize: spoken text only,
/// limited to `only` when it is non-empty, otherwise every segment that is
/// not finished. A run without an explicit list therefore resumes where the
/// last one stopped; editing a segment clears its `tts_path`, so stale audio
/// is never skipped by mistake. `force` makes an unfiltered run re-synthesize
/// every spoken segment, including finished ones.
fn synthesis_targets(book: &Audiobook, only: &[String], force: bool) -> Vec<(usize, usize)> {
    book.chapters
        .iter()
        .enumerate()
        .flat_map(|(chapter, value)| {
            value
                .segments
                .iter()
                .enumerate()
                .filter(|(_, segment)| !segment.text.trim().is_empty())
                .filter(|(_, segment)| {
                    if !only.is_empty() {
                        only.iter().any(|id| id == &segment.id)
                    } else if force {
                        true
                    } else {
                        segment.tts_path.is_empty() || segment.status != "done"
                    }
                })
                .map(move |(segment, _)| (chapter, segment))
        })
        .collect()
}

/// Mark every segment in a forced run pending while keeping its cached audio.
/// A cancelled or failed run can then resume, and the book stays playable and
/// exportable with the old audio until each segment is replaced.
fn mark_force_targets_pending(book: &mut Audiobook, targets: &[(usize, usize)]) {
    for &(chapter, segment) in targets {
        book.chapters[chapter].segments[segment].status = default_status();
    }
}

/// Effective pronunciation table for one segment: the global table first,
/// then the book's table, then the segment's own entries, each level winning
/// over the previous one on the same `from`. A segment that opted out uses
/// only its own entries.
fn segment_pronunciations(
    global: &[Replacement],
    book: &[Replacement],
    segment: &AudiobookSegment,
) -> Vec<Replacement> {
    if segment.ignore_global_pronounce {
        return segment.pronunciations.clone();
    }
    let book_level = laverock_core::pronounce::combine(global, book, true);
    laverock_core::pronounce::combine(&book_level, &segment.pronunciations, true)
}

/// Inputs that determine one segment's audio, captured before synthesis.
/// The result is merged into the current book only when none of these have
/// changed since, so a concurrent edit is never rolled back and stale audio
/// is never recorded as done.
pub(crate) struct SegmentInputs {
    engine_id: String,
    book_voice_id: String,
    params: std::collections::BTreeMap<String, String>,
    book_pronunciations: Vec<Replacement>,
    effect_preset: String,
    text: String,
    voice_id: String,
    trim: bool,
    gain_db: f32,
    pronunciations: Vec<Replacement>,
    ignore_global_pronounce: bool,
}

impl SegmentInputs {
    fn capture(
        book: &Audiobook,
        chapter: usize,
        segment: usize,
        pronunciations: &[Replacement],
    ) -> Self {
        let value = &book.chapters[chapter].segments[segment];
        Self {
            engine_id: book.engine_id.trim().to_string(),
            book_voice_id: book.voice_id.trim().to_string(),
            params: book.params.clone(),
            book_pronunciations: book.pronunciations.clone(),
            effect_preset: book.effect_preset.trim().to_string(),
            text: value.text.clone(),
            voice_id: value.voice_id.trim().to_string(),
            trim: value.trim,
            gain_db: value.gain_db,
            pronunciations: pronunciations.to_vec(),
            ignore_global_pronounce: value.ignore_global_pronounce,
        }
    }

    fn matches(&self, book: &Audiobook, segment: &AudiobookSegment) -> bool {
        book.engine_id.trim() == self.engine_id.as_str()
            && book.voice_id.trim() == self.book_voice_id.as_str()
            && book.params == self.params
            && book.pronunciations == self.book_pronunciations
            && book.effect_preset.trim() == self.effect_preset.as_str()
            && segment.text == self.text
            && segment.voice_id.trim() == self.voice_id.as_str()
            && segment.trim == self.trim
            && segment.gain_db == self.gain_db
            && segment.pronunciations == self.pronunciations
            && segment.ignore_global_pronounce == self.ignore_global_pronounce
    }
}

/// Synthesize the segments with text that still lack finished audio (or only
/// `only`) into `segments/<id>.mp3`. A run with no explicit list resumes:
/// segments already marked done are skipped, unless `force` is set, which
/// re-runs every spoken segment. Each finished segment is merged into the
/// book as it goes, so a cancelled or failed run keeps the work already done
/// without rolling back edits made during the run.
///
/// `segment_done` is called with each finished segment's id and duration right
/// after it is saved, so a UI can make it playable while the run continues.
///
/// Returns the number of segments synthesized.
#[allow(clippy::too_many_arguments)]
pub fn synthesize(
    store: &AudiobookStore,
    manager: &EngineManager,
    profiles: &ProfileStore,
    chain: &EffectChain,
    global_pronunciations: &[Replacement],
    book: &mut Audiobook,
    only: &[String],
    force: bool,
    progress: &dyn Fn(usize, usize),
    segment_done: &dyn Fn(&str, f32),
    control: &laverock_core::RunControl,
) -> Result<usize> {
    let engine_id = book.engine_id.trim().to_string();
    if engine_id.is_empty() {
        return Err(CoreError::UserError(laverock_core::i18n::Message::new(
            laverock_core::i18n::Key::AudiobookSynthNoEngine,
        )));
    }
    let defaults = manager.manifest_defaults(&engine_id)?;
    chain.validate()?;
    // Book-level controls come from the same manifest parameter list the
    // synthesize page renders; missing values take the manifest default.
    let params = synthesis_params(manager, &engine_id, &book.params)?;
    let (speed, num_steps) = crate::params::speed_and_steps(&params, &defaults);

    // Targets are resolved up front so progress can report a stable total.
    let force = force && only.is_empty();
    let targets = synthesis_targets(book, only, force);
    let total = targets.len();
    // A forced run keeps the old audio on disk but marks every target pending,
    // so cancelling midway leaves a resumable book instead of a mix of done
    // and untouched segments.
    if force && !targets.is_empty() {
        mark_force_targets_pending(book, &targets);
        let ids: Vec<String> = targets
            .iter()
            .map(|&(chapter, segment)| book.chapters[chapter].segments[segment].id.clone())
            .collect();
        store.mark_segments_pending(&book.id, &ids)?;
    }
    let mut voices: HashMap<String, Voice> = HashMap::new();
    let mut done = 0;

    for (step, (chapter, segment_index)) in targets.into_iter().enumerate() {
        if control.cancelled() {
            break;
        }
        progress(step, total);
        let (segment_id, inputs, audio) = {
            let segment = &book.chapters[chapter].segments[segment_index];
            let pronunciations =
                segment_pronunciations(global_pronunciations, &book.pronunciations, segment);
            let inputs = SegmentInputs::capture(book, chapter, segment_index, &pronunciations);
            let audio = match synthesize_segment(
                manager,
                profiles,
                chain,
                &engine_id,
                &book.voice_id,
                speed,
                num_steps,
                &params,
                SegmentInput {
                    text: &segment.text,
                    pronunciations: &pronunciations,
                    voice_id: &segment.voice_id,
                    trim: segment.trim,
                    gain_db: segment.gain_db,
                },
                &mut voices,
                control,
            ) {
                Ok(audio) => audio,
                Err(e) => {
                    // Keep the failure on the current segment without
                    // rolling back edits made during the run.
                    let _ = store.record_segment_result(&book.id, &segment.id, &inputs, None);
                    return Err(e);
                }
            };
            (segment.id.clone(), inputs, audio)
        };
        store.write_segment_audio(&book.id, &segment_id, &audio)?;
        let duration = audio.samples.len() as f32 / audio.sample_rate.max(1) as f32;
        store.record_segment_result(&book.id, &segment_id, &inputs, Some(duration))?;
        // The audio file and book.json are both durable now, so the segment
        // can be played or exported before the rest of the run finishes.
        segment_done(&segment_id, duration);
        done += 1;
    }

    Ok(done)
}

/// One chapter's position in the assembled book, in milliseconds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChapterMark {
    pub title: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// Decode a cached segment. New caches are MP3; books created before the
/// cache switched formats still hold WAV.
fn decode_cached_audio(bytes: &[u8], path: &str) -> Result<(Vec<f32>, u32)> {
    if path.ends_with(".mp3") {
        let mut decoder = Mp3Decoder::new();
        decoder.push(bytes);
        decoder.flush();
        let mut samples = Vec::new();
        let mut rate = 0u32;
        while let Ok(frame) = decoder.next_frame() {
            if rate == 0 {
                rate = frame.sample_rate.max(1);
            }
            let channels = frame.channels.max(1) as usize;
            if channels == 1 {
                samples.extend_from_slice(&frame.samples);
            } else {
                samples.extend(
                    frame
                        .samples
                        .chunks(channels)
                        .map(|chunk| chunk.iter().copied().sum::<f32>() / channels as f32),
                );
            }
        }
        if samples.is_empty() {
            return Err(CoreError::Synth("无法解码分段音频缓存".into()));
        }
        Ok((samples, rate.max(1)))
    } else {
        let (samples, rate) = decode_wav(bytes)?;
        Ok((samples, rate.max(1) as u32))
    }
}

/// Concatenate every generated segment into one mono track, inserting the
/// book's paragraph and chapter gaps. Chapters without audio are skipped.
pub fn assemble(store: &AudiobookStore, book: &Audiobook) -> Result<(Audio, Vec<ChapterMark>)> {
    let mut rate: Option<u32> = None;
    let mut output: Vec<f32> = Vec::new();
    let mut marks = Vec::new();

    for (chapter_index, chapter) in book.chapters.iter().enumerate() {
        let mut chapter_audio: Vec<f32> = Vec::new();
        let mut has_audio = false;
        for segment in &chapter.segments {
            if segment.tts_path.is_empty() {
                continue;
            }
            // The book is already loaded; read the file directly instead of
            // re-parsing book.json once per segment.
            let bytes = fs::read(store.cached_segment_file(&book.id, segment)?)?;
            let (samples, sample_rate) = decode_cached_audio(&bytes, &segment.tts_path)?;
            let target = *rate.get_or_insert(sample_rate);
            let samples = if sample_rate == target {
                samples
            } else {
                resample_mono(&samples, sample_rate, target)
            };
            if samples.is_empty() {
                continue;
            }
            if has_audio {
                chapter_audio.extend(std::iter::repeat_n(
                    0.0,
                    gap_samples(book.paragraph_gap_ms, target),
                ));
            }
            chapter_audio.extend_from_slice(&samples);
            has_audio = true;
        }
        if !has_audio {
            continue;
        }
        let target = rate.expect("a chapter with audio sets the rate");
        if !output.is_empty() {
            output.extend(std::iter::repeat_n(
                0.0,
                gap_samples(book.chapter_gap_ms, target),
            ));
        }
        let start = output.len();
        output.extend_from_slice(&chapter_audio);
        let end = output.len();
        marks.push(ChapterMark {
            title: chapter_title(chapter, chapter_index),
            start_ms: samples_to_ms(start, target),
            end_ms: samples_to_ms(end, target),
        });
    }

    if output.is_empty() {
        return Err(CoreError::UserError(laverock_core::i18n::Message::new(
            laverock_core::i18n::Key::AudiobookNoAudio,
        )));
    }
    Ok((Audio::mono(output, rate.unwrap_or(24_000) as i32), marks))
}

pub fn export_wav(audio: &Audio) -> Result<Vec<u8>> {
    encode_wav(&audio.samples, audio.sample_rate)
}

/// Encode the assembled track as MP3 with ID3v2.4 chapter frames (`CHAP`
/// plus an ordered `CTOC` table of contents). Players that understand
/// chapters show the book's structure; others simply play the file.
pub fn export_mp3(
    audio: &Audio,
    title: &str,
    marks: &[ChapterMark],
    bitrate_kbps: u32,
) -> Result<Vec<u8>> {
    let mp3 = audio_to_mp3_at(audio, bitrate_kbps)?;
    Ok(prepend_id3_chapters(&mp3, title, marks))
}

/// Encode each chapter as its own MP3, ready to be zipped. The chapter gaps
/// are omitted, so every file starts with speech. Names are numbered and
/// keep the chapter title where possible.
pub fn export_mp3_chapters(
    audio: &Audio,
    marks: &[ChapterMark],
    bitrate_kbps: u32,
) -> Result<Vec<(String, Vec<u8>)>> {
    let rate = audio.sample_rate.max(1) as u32;
    let mut files = Vec::with_capacity(marks.len());
    for (index, mark) in marks.iter().enumerate() {
        let start = ((mark.start_ms * u64::from(rate)) / 1_000) as usize;
        let end = ((mark.end_ms * u64::from(rate)) / 1_000) as usize;
        let start = start.min(audio.samples.len());
        let end = end.min(audio.samples.len()).max(start);
        if start == end {
            continue;
        }
        let chapter = Audio::mono(audio.samples[start..end].to_vec(), audio.sample_rate);
        files.push((
            chapter_file_name(index, &mark.title),
            audio_to_mp3_at(&chapter, bitrate_kbps)?,
        ));
    }
    Ok(files)
}

fn chapter_file_name(index: usize, title: &str) -> String {
    let cleaned: String = title
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned
        .trim()
        .trim_matches('.')
        .chars()
        .take(60)
        .collect::<String>();
    let cleaned = if cleaned.is_empty() {
        format!("Chapter {}", index + 1)
    } else {
        cleaned
    };
    format!("{:02} - {}.mp3", index + 1, cleaned)
}

fn chapter_title(chapter: &Chapter, index: usize) -> String {
    let title = chapter.title.trim();
    if title.is_empty() {
        format!("Chapter {}", index + 1)
    } else {
        title.to_string()
    }
}

fn gap_samples(ms: u32, rate: u32) -> usize {
    (u64::from(ms) * u64::from(rate) / 1_000) as usize
}

fn samples_to_ms(samples: usize, rate: u32) -> u64 {
    (samples as u64 * 1_000) / u64::from(rate.max(1))
}

/// Prepend an ID3v2.4 tag carrying one `CHAP` frame per chapter and a
/// `CTOC` frame listing them in order.
fn prepend_id3_chapters(mp3: &[u8], title: &str, marks: &[ChapterMark]) -> Vec<u8> {
    let mut frames = Vec::new();
    // A top-level title helps players that do not read the CTOC subframe.
    if !title.trim().is_empty() {
        frames.extend_from_slice(&text_frame(b"TIT2", title.trim()));
    }

    let ids: Vec<String> = (0..marks.len()).map(|index| format!("ch{index}")).collect();
    for (id, mark) in ids.iter().zip(marks) {
        let mut body = Vec::new();
        body.extend_from_slice(id.as_bytes());
        body.push(0);
        body.extend_from_slice(&(mark.start_ms.min(u64::from(u32::MAX)) as u32).to_be_bytes());
        body.extend_from_slice(&(mark.end_ms.min(u64::from(u32::MAX)) as u32).to_be_bytes());
        // Offsets are unknown until the frames are laid out; -1 is allowed.
        body.extend_from_slice(&u32::MAX.to_be_bytes());
        body.extend_from_slice(&u32::MAX.to_be_bytes());
        body.extend_from_slice(&text_frame(b"TIT2", &mark.title));
        frames.extend_from_slice(&frame(b"CHAP", &body));
    }

    let children = ids.len().min(255);
    let mut toc = Vec::new();
    toc.extend_from_slice(b"toc");
    toc.push(0);
    toc.push(0x03); // top-level | ordered
    toc.push(children as u8);
    for id in ids.iter().take(children) {
        toc.extend_from_slice(id.as_bytes());
        toc.push(0);
    }
    if !title.trim().is_empty() {
        toc.extend_from_slice(&text_frame(b"TIT2", title.trim()));
    }
    frames.extend_from_slice(&frame(b"CTOC", &toc));

    let mut tag = Vec::with_capacity(frames.len() + 10);
    tag.extend_from_slice(b"ID3");
    tag.push(4); // ID3v2.4
    tag.push(0);
    tag.push(0);
    tag.extend_from_slice(&synchsafe(frames.len()));
    tag.extend_from_slice(&frames);

    let mut out = Vec::with_capacity(tag.len() + mp3.len());
    out.extend_from_slice(&tag);
    out.extend_from_slice(mp3);
    out
}

fn text_frame(id: &[u8; 4], text: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(text.len() + 1);
    body.push(3); // UTF-8
    body.extend_from_slice(text.as_bytes());
    frame(id, &body)
}

fn frame(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + body.len());
    out.extend_from_slice(id);
    out.extend_from_slice(&synchsafe(body.len()));
    out.extend_from_slice(&[0, 0]); // no frame flags
    out.extend_from_slice(body);
    out
}

/// ID3v2 sizes are 28-bit integers stored seven bits per byte.
fn synchsafe(value: usize) -> [u8; 4] {
    let value = value.min(0x0FFF_FFFF);
    [
        ((value >> 21) & 0x7F) as u8,
        ((value >> 14) & 0x7F) as u8,
        ((value >> 7) & 0x7F) as u8,
        (value & 0x7F) as u8,
    ]
}

fn normalize_chapters(chapters: &mut Vec<Chapter>) -> Result<()> {
    if chapters.is_empty() {
        chapters.push(Chapter::new("c1"));
    }
    let mut chapter_ids = HashSet::new();
    let mut segment_ids = HashSet::new();
    for (chapter_index, chapter) in chapters.iter_mut().enumerate() {
        chapter.title = chapter
            .title
            .trim()
            .chars()
            .take(MAX_CHAPTER_TITLE_CHARS)
            .collect();
        let mut id = chapter.id.trim().to_string();
        if id.is_empty() || !is_valid_id(&id) || chapter_ids.contains(&id) {
            let mut n = chapter_index + 1;
            loop {
                id = format!("c{n}");
                if !chapter_ids.contains(&id) {
                    break;
                }
                n += 1;
            }
        }
        chapter_ids.insert(id.clone());
        chapter.id = id;

        for (segment_index, segment) in chapter.segments.iter_mut().enumerate() {
            segment.text = segment
                .text
                .trim()
                .chars()
                .take(MAX_SEGMENT_CHARS)
                .collect();
            segment.voice_id = clean_id(&segment.voice_id);
            laverock_core::pronounce::sanitize(&mut segment.pronunciations);
            if !segment.gain_db.is_finite() || !(-24.0..=24.0).contains(&segment.gain_db) {
                return Err(CoreError::BadRequest(format!(
                    "segment {}: gain must be between -24 and 24 dB",
                    segment_index + 1
                )));
            }
            let mut id = segment.id.trim().to_string();
            if id.is_empty() || !is_valid_id(&id) || segment_ids.contains(&id) {
                let mut n = segment_index + 1;
                loop {
                    id = format!("s{n}");
                    if !segment_ids.contains(&id) {
                        break;
                    }
                    n += 1;
                }
            }
            segment_ids.insert(id.clone());
            segment.id = id;
        }
    }
    Ok(())
}

/// Keep generated audio only for segments whose text, voice, trim and gain
/// did not change. A changed engine or effect preset invalidates all of it;
/// a changed book-level default voice invalidates the segments that inherit
/// it (those without a voice of their own).
fn keep_generated_audio(
    dir: &Path,
    old: &[Chapter],
    new: &mut [Chapter],
    invalidate_all: bool,
    default_voice_changed: bool,
    book_pronunciations_changed: bool,
) {
    let previous: HashMap<&str, &AudiobookSegment> = old
        .iter()
        .flat_map(|chapter| chapter.segments.iter())
        .map(|segment| (segment.id.as_str(), segment))
        .collect();
    let mut kept = HashSet::new();
    for segment in new
        .iter_mut()
        .flat_map(|chapter| chapter.segments.iter_mut())
    {
        kept.insert(segment.id.clone());
        let prev = previous.get(segment.id.as_str()).copied();
        let same = !invalidate_all
            && !(default_voice_changed && segment.voice_id.is_empty())
            && !(book_pronunciations_changed && !segment.ignore_global_pronounce)
            && prev.is_some_and(|prev| {
                prev.text == segment.text
                    && prev.voice_id == segment.voice_id
                    && prev.trim == segment.trim
                    && prev.gain_db == segment.gain_db
                    && prev.pronunciations == segment.pronunciations
                    && prev.ignore_global_pronounce == segment.ignore_global_pronounce
            });
        // A cache from before the MP3 switch may still be a WAV; trust the
        // path recorded on the old segment.
        let cached =
            prev.filter(|prev| !prev.tts_path.is_empty() && dir.join(&prev.tts_path).is_file());
        if same {
            if let Some(prev) = cached {
                segment.tts_path = prev.tts_path.clone();
                segment.tts_duration = prev.tts_duration;
                segment.status = prev.status.clone();
                continue;
            }
        }
        segment.tts_path.clear();
        segment.tts_duration = 0.0;
        segment.status = default_status();
        remove_segment_files(dir, &segment.id, prev);
    }
    for (id, prev) in previous {
        if !kept.contains(id) {
            remove_segment_files(dir, id, Some(prev));
        }
    }
}

fn remove_segment_files(dir: &Path, segment_id: &str, previous: Option<&AudiobookSegment>) {
    if let Some(prev) = previous {
        if !prev.tts_path.is_empty() {
            let _ = fs::remove_file(dir.join(&prev.tts_path));
        }
    }
    let _ = fs::remove_file(segment_file_in(dir, segment_id));
    // Clean up a WAV cache from before the format switch.
    let _ = fs::remove_file(dir.join(SEGMENT_DIR).join(format!("{segment_id}.wav")));
}

fn clear_generated_audio(dir: &Path, chapters: &mut [Chapter]) {
    for segment in chapters
        .iter_mut()
        .flat_map(|chapter| chapter.segments.iter_mut())
    {
        segment.tts_path.clear();
        segment.tts_duration = 0.0;
        segment.status = default_status();
        remove_segment_files(dir, &segment.id, None);
    }
}

/// Invalidate only the segments that still use the book-wide pronunciation
/// tables. A segment that opted out of the global table is unaffected.
fn clear_book_pronunciation_audio(dir: &Path, chapters: &mut [Chapter]) {
    for segment in chapters
        .iter_mut()
        .flat_map(|chapter| chapter.segments.iter_mut())
        .filter(|segment| !segment.ignore_global_pronounce)
    {
        segment.tts_path.clear();
        segment.tts_duration = 0.0;
        segment.status = default_status();
        remove_segment_files(dir, &segment.id, None);
    }
}

/// Invalidate only the segments that use the book's default voice. A segment
/// with its own voice is unaffected by a book-level voice change.
fn clear_inherited_voice_audio(dir: &Path, chapters: &mut [Chapter]) {
    for segment in chapters
        .iter_mut()
        .flat_map(|chapter| chapter.segments.iter_mut())
        .filter(|segment| segment.voice_id.is_empty())
    {
        segment.tts_path.clear();
        segment.tts_duration = 0.0;
        segment.status = default_status();
        remove_segment_files(dir, &segment.id, None);
    }
}

fn segment_file_in(dir: &Path, segment_id: &str) -> PathBuf {
    dir.join(SEGMENT_DIR).join(format!("{segment_id}.mp3"))
}

fn export_file_name(name: &str) -> Result<&str> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !valid {
        return Err(CoreError::BadRequest(format!(
            "invalid export name: {name}"
        )));
    }
    Ok(name)
}

fn clean_name(raw: &str) -> Result<String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(CoreError::BadRequest(
            "audiobook name cannot be empty".into(),
        ));
    }
    if name.chars().count() > 120 {
        return Err(CoreError::BadRequest(
            "audiobook name is too long (120 characters max)".into(),
        ));
    }
    Ok(name.to_string())
}

fn clean_id(raw: &str) -> String {
    raw.trim().chars().take(64).collect()
}

/// Keep raw engine parameters to a sane size. Empty values are dropped so
/// the manifest default applies instead of an empty string.
fn clean_params(
    raw: &std::collections::BTreeMap<String, String>,
) -> std::collections::BTreeMap<String, String> {
    raw.iter()
        .filter(|(key, value)| !key.trim().is_empty() && !value.trim().is_empty())
        .take(64)
        .map(|(key, value)| {
            (
                key.trim().chars().take(64).collect(),
                value.trim().chars().take(4_000).collect(),
            )
        })
        .collect()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> (AudiobookStore, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("laverock-audiobooks-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        (AudiobookStore::open(&dir).unwrap(), dir)
    }

    fn segment(id: &str, text: &str) -> AudiobookSegment {
        AudiobookSegment {
            id: id.into(),
            text: text.into(),
            ..AudiobookSegment::default()
        }
    }

    fn chapter(id: &str, title: &str, segments: Vec<AudiobookSegment>) -> Chapter {
        Chapter {
            id: id.into(),
            title: title.into(),
            segments,
        }
    }

    #[test]
    fn clamps_export_bitrate_to_the_segment_cache() {
        assert_eq!(clamp_export_bitrate(8), MIN_EXPORT_BITRATE_KBPS);
        assert_eq!(clamp_export_bitrate(64), 64);
        assert_eq!(clamp_export_bitrate(320), SEGMENT_BITRATE_KBPS);
    }

    /// Write a WAV cache directly. The exact samples matter to the assembly
    /// test, and the WAV path also covers books created before the switch to
    /// MP3 caches.
    fn write_audio(store: &AudiobookStore, book: &mut Audiobook, id: &str, samples: &[f32]) {
        let path = store
            .segment_file(&book.id, id)
            .unwrap()
            .with_extension("wav");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, encode_wav(samples, 8_000).unwrap()).unwrap();
        for chapter in &mut book.chapters {
            if let Some(segment) = chapter.segments.iter_mut().find(|s| s.id == id) {
                segment.tts_path = format!("{SEGMENT_DIR}/{id}.wav");
                segment.tts_duration = samples.len() as f32 / 8_000.0;
                segment.status = "done".into();
            }
        }
        store.save(book).unwrap();
    }

    #[test]
    fn caches_segments_as_mp3_and_assembles_them() {
        let (store, dir) = store("mp3-cache");
        let book = store.create("Book", "engine", "").unwrap();
        let mut book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter("c1", "One", vec![segment("s1", "hello")])]),
                    ..Update::default()
                },
            )
            .unwrap();
        let audio = Audio::mono(vec![0.2; 8_000], 8_000);
        let path = store.write_segment_audio(&book.id, "s1", &audio).unwrap();
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("mp3"));
        book.chapters[0].segments[0].tts_path = format!("{SEGMENT_DIR}/s1.mp3");
        book.chapters[0].segments[0].tts_duration = 1.0;
        book.chapters[0].segments[0].status = "done".into();
        store.save(&book).unwrap();

        let (assembled, marks) = assemble(&store, &book).unwrap();
        assert_eq!(assembled.sample_rate, 8_000);
        assert!(!assembled.samples.is_empty());
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].title, "One");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn creates_lists_and_deletes_books() {
        let (store, dir) = store("crud");
        let book = store.create("My Book", "zipvoice", "voice-1").unwrap();
        assert_eq!(book.name, "My Book");
        assert_eq!(book.chapters.len(), 1);
        assert_eq!(store.list().unwrap().len(), 1);
        assert_eq!(store.get(&book.id).unwrap().engine_id, "zipvoice");
        store.delete(&book.id).unwrap();
        assert!(matches!(store.get(&book.id), Err(CoreError::NotFound(_))));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn updates_chapters_and_renumbers_duplicate_ids() {
        let (store, dir) = store("update");
        let book = store.create("Book", "", "").unwrap();
        let updated = store
            .update(
                &book.id,
                Update {
                    name: Some("Renamed".into()),
                    chapters: Some(vec![
                        chapter("dup", "One", vec![segment("dup", " a ")]),
                        chapter("dup", "Two", vec![segment("dup", "b")]),
                    ]),
                    ..Update::default()
                },
            )
            .unwrap();
        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.chapters[0].segments[0].text, "a");
        assert_ne!(updated.chapters[0].id, updated.chapters[1].id);
        assert_ne!(
            updated.chapters[0].segments[0].id,
            updated.chapters[1].segments[0].id
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn editing_a_segment_invalidates_its_audio() {
        let (store, dir) = store("invalidate");
        let mut book = store.create("Book", "", "").unwrap();
        book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter("c1", "One", vec![segment("s1", "hello")])]),
                    ..Update::default()
                },
            )
            .unwrap();
        write_audio(&store, &mut book, "s1", &[0.1; 800]);

        let kept = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter(
                        "c1",
                        "One",
                        vec![AudiobookSegment {
                            id: "s1".into(),
                            text: "hello".into(),
                            ..AudiobookSegment::default()
                        }],
                    )]),
                    ..Update::default()
                },
            )
            .unwrap();
        assert_eq!(kept.chapters[0].segments[0].status, "done");
        assert!(!kept.chapters[0].segments[0].tts_path.is_empty());

        let edited = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter("c1", "One", vec![segment("s1", "bye")])]),
                    ..Update::default()
                },
            )
            .unwrap();
        assert!(edited.chapters[0].segments[0].tts_path.is_empty());
        assert_eq!(edited.chapters[0].segments[0].status, "pending");
        assert!(store.segment_media(&book.id, "s1").is_err());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn changing_a_segments_pronunciations_invalidates_its_audio() {
        let (store, dir) = store("pronounce");
        let mut book = store.create("Book", "", "").unwrap();
        book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter("c1", "One", vec![segment("s1", "都城")])]),
                    ..Update::default()
                },
            )
            .unwrap();
        write_audio(&store, &mut book, "s1", &[0.1; 800]);

        let overridden = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter(
                        "c1",
                        "One",
                        vec![AudiobookSegment {
                            id: "s1".into(),
                            text: "都城".into(),
                            pronunciations: vec![Replacement {
                                from: "都城".into(),
                                to: "dū chéng".into(),
                            }],
                            ..AudiobookSegment::default()
                        }],
                    )]),
                    ..Update::default()
                },
            )
            .unwrap();
        assert!(overridden.chapters[0].segments[0].tts_path.is_empty());
        assert_eq!(overridden.chapters[0].segments[0].status, "pending");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn toggling_the_global_ignore_flag_invalidates_its_audio() {
        let (store, dir) = store("ignore-global");
        let mut book = store.create("Book", "", "").unwrap();
        book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter("c1", "One", vec![segment("s1", "都城")])]),
                    ..Update::default()
                },
            )
            .unwrap();
        write_audio(&store, &mut book, "s1", &[0.1; 800]);

        let ignored = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter(
                        "c1",
                        "One",
                        vec![AudiobookSegment {
                            id: "s1".into(),
                            text: "都城".into(),
                            ignore_global_pronounce: true,
                            ..AudiobookSegment::default()
                        }],
                    )]),
                    ..Update::default()
                },
            )
            .unwrap();
        assert!(ignored.chapters[0].segments[0].tts_path.is_empty());
        assert_eq!(ignored.chapters[0].segments[0].status, "pending");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn changing_the_book_pronunciations_invalidates_segments_that_use_them() {
        let (store, dir) = store("book-pronounce");
        let mut book = store.create("Book", "", "").unwrap();
        let chapters = || {
            vec![chapter(
                "c1",
                "One",
                vec![
                    segment("s1", "章诒和"),
                    AudiobookSegment {
                        id: "s2".into(),
                        text: "章诒和".into(),
                        ignore_global_pronounce: true,
                        ..AudiobookSegment::default()
                    },
                ],
            )]
        };
        book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(chapters()),
                    ..Update::default()
                },
            )
            .unwrap();
        for id in ["s1", "s2"] {
            write_audio(&store, &mut book, id, &[0.1; 800]);
        }

        let updated = store
            .update(
                &book.id,
                Update {
                    pronunciations: Some(vec![Replacement {
                        from: "章诒和".into(),
                        to: "章怡和".into(),
                    }]),
                    chapters: Some(chapters()),
                    ..Update::default()
                },
            )
            .unwrap();
        assert_eq!(updated.pronunciations.len(), 1);
        assert!(updated.chapters[0].segments[0].tts_path.is_empty());
        assert_eq!(updated.chapters[0].segments[0].status, "pending");
        // The segment that opted out of the book-wide tables keeps its audio.
        assert!(!updated.chapters[0].segments[1].tts_path.is_empty());
        assert_eq!(updated.chapters[0].segments[1].status, "done");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pronunciation_precedence_is_global_then_book_then_segment() {
        let entry = |from: &str, to: &str| Replacement {
            from: from.into(),
            to: to.into(),
        };
        let global = vec![entry("a", "g"), entry("b", "g")];
        let book = vec![entry("b", "b"), entry("c", "b")];
        let segment = AudiobookSegment {
            pronunciations: vec![entry("c", "s")],
            ..AudiobookSegment::default()
        };
        let merged = segment_pronunciations(&global, &book, &segment);
        let map: std::collections::HashMap<_, _> = merged
            .iter()
            .map(|e| (e.from.as_str(), e.to.as_str()))
            .collect();
        assert_eq!(map.get("a"), Some(&"g"));
        assert_eq!(map.get("b"), Some(&"b"));
        assert_eq!(map.get("c"), Some(&"s"));

        let opted_out = AudiobookSegment {
            ignore_global_pronounce: true,
            ..segment
        };
        assert_eq!(
            segment_pronunciations(&global, &book, &opted_out),
            vec![entry("c", "s")]
        );
    }

    #[test]
    fn invalidating_all_audio_marks_every_segment_pending() {
        let (store, dir) = store("invalidate-all");
        let mut book = store.create("Book", "", "").unwrap();
        book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![
                        chapter("c1", "One", vec![segment("s1", "a"), segment("s2", "b")]),
                        chapter("c2", "Two", vec![segment("s3", "c")]),
                    ]),
                    ..Update::default()
                },
            )
            .unwrap();
        for id in ["s1", "s2", "s3"] {
            write_audio(&store, &mut book, id, &[0.1; 800]);
        }

        store.invalidate_all_audio().unwrap();
        let book = store.get(&book.id).unwrap();
        for segment in book.chapters.iter().flat_map(|c| c.segments.iter()) {
            assert!(segment.tts_path.is_empty(), "{} kept a path", segment.id);
            assert_eq!(segment.status, "pending");
            assert!(store.segment_media(&book.id, &segment.id).is_err());
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_run_without_targets_resumes_unfinished_segments() {
        let (store, dir) = store("resume");
        let book = store.create("Book", "", "").unwrap();
        let mut book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![
                        chapter(
                            "c1",
                            "One",
                            vec![
                                segment("s1", "done"),
                                segment("s2", "failed"),
                                segment("s3", "   "),
                            ],
                        ),
                        chapter("c2", "Two", vec![segment("s4", "pending")]),
                    ]),
                    ..Update::default()
                },
            )
            .unwrap();
        write_audio(&store, &mut book, "s1", &[0.1; 800]);
        book.chapters[0].segments[1].status = "failed".into();

        // Done segments are skipped; failed and pending ones are retried.
        assert_eq!(synthesis_targets(&book, &[], false), vec![(0, 1), (1, 0)]);
        // An explicit target re-runs even a finished segment.
        assert_eq!(
            synthesis_targets(&book, &["s1".to_string()], false),
            vec![(0, 0)]
        );
        // Empty text is never synthesized, even when named.
        assert!(synthesis_targets(&book, &["s3".to_string()], false).is_empty());
        // A forced run includes finished segments but still skips empty text.
        assert_eq!(
            synthesis_targets(&book, &[], true),
            vec![(0, 0), (0, 1), (1, 0)]
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_forced_run_marks_targets_pending_and_keeps_old_audio() {
        let (store, dir) = store("force-pending");
        let book = store.create("Book", "", "").unwrap();
        let mut book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter(
                        "c1",
                        "One",
                        vec![segment("s1", "done"), segment("s2", "  ")],
                    )]),
                    ..Update::default()
                },
            )
            .unwrap();
        write_audio(&store, &mut book, "s1", &[0.1; 800]);

        let targets = synthesis_targets(&book, &[], true);
        assert_eq!(targets, vec![(0, 0)]);
        mark_force_targets_pending(&mut book, &targets);

        let segment = &book.chapters[0].segments[0];
        assert_eq!(segment.status, "pending");
        assert!(!segment.tts_path.is_empty(), "old audio path is kept");
        assert_eq!(segment.tts_duration, 0.1);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_job_result_does_not_overwrite_a_concurrent_edit() {
        let (store, dir) = store("concurrent-save");
        let book = store.create("Book", "engine", "").unwrap();
        let book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter(
                        "c1",
                        "One",
                        vec![segment("s1", "one"), segment("s2", "two")],
                    )]),
                    ..Update::default()
                },
            )
            .unwrap();
        // The run captured cue 1 before the user edited it and renamed the
        // book.
        let inputs = SegmentInputs::capture(&book, 0, 0, &[]);
        let mut chapters = book.chapters.clone();
        chapters[0].segments[0].text = "one (edited)".into();
        store
            .update(
                &book.id,
                Update {
                    name: Some("Renamed".into()),
                    chapters: Some(chapters),
                    ..Update::default()
                },
            )
            .unwrap();

        store
            .record_segment_result(&book.id, "s1", &inputs, Some(1.5))
            .unwrap();
        let after = store.get(&book.id).unwrap();
        assert_eq!(after.name, "Renamed");
        assert_eq!(after.chapters[0].segments[0].text, "one (edited)");
        assert!(after.chapters[0].segments[0].tts_path.is_empty());
        assert_eq!(after.chapters[0].segments[0].status, "pending");

        // An untouched segment still records its audio.
        let inputs = SegmentInputs::capture(&book, 0, 1, &[]);
        store
            .record_segment_result(&book.id, "s2", &inputs, Some(1.0))
            .unwrap();
        let after = store.get(&book.id).unwrap();
        assert_eq!(after.chapters[0].segments[1].tts_path, "segments/s2.mp3");
        assert_eq!(after.chapters[0].segments[1].status, "done");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn changing_the_default_voice_invalidates_only_inherited_segments() {
        let (store, dir) = store("default-voice");
        let book = store.create("Book", "engine", "voice-old").unwrap();
        let mut book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter(
                        "c1",
                        "One",
                        vec![
                            segment("s1", "inherits"),
                            AudiobookSegment {
                                voice_id: "voice-own".into(),
                                ..segment("s2", "own")
                            },
                        ],
                    )]),
                    ..Update::default()
                },
            )
            .unwrap();
        write_audio(&store, &mut book, "s1", &[0.1; 800]);
        write_audio(&store, &mut book, "s2", &[0.1; 800]);

        // Resend the same chapters while changing the book-level voice.
        let changed = store
            .update(
                &book.id,
                Update {
                    voice_id: Some("voice-new".into()),
                    chapters: Some(book.chapters.clone()),
                    ..Update::default()
                },
            )
            .unwrap();
        let inherited = &changed.chapters[0].segments[0];
        assert!(inherited.tts_path.is_empty());
        assert_eq!(inherited.status, "pending");
        assert!(store.segment_media(&book.id, "s1").is_err());
        let own = &changed.chapters[0].segments[1];
        assert!(!own.tts_path.is_empty());
        assert_eq!(own.status, "done");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn changing_only_the_default_voice_without_chapters_still_invalidates() {
        let (store, dir) = store("default-voice-patch");
        let book = store.create("Book", "engine", "voice-old").unwrap();
        let mut book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter(
                        "c1",
                        "One",
                        vec![
                            segment("s1", "inherits"),
                            AudiobookSegment {
                                voice_id: "voice-own".into(),
                                ..segment("s2", "own")
                            },
                        ],
                    )]),
                    ..Update::default()
                },
            )
            .unwrap();
        write_audio(&store, &mut book, "s1", &[0.1; 800]);
        write_audio(&store, &mut book, "s2", &[0.1; 800]);

        let changed = store
            .update(
                &book.id,
                Update {
                    voice_id: Some("voice-new".into()),
                    ..Update::default()
                },
            )
            .unwrap();
        assert!(changed.chapters[0].segments[0].tts_path.is_empty());
        assert_eq!(changed.chapters[0].segments[0].status, "pending");
        assert!(!changed.chapters[0].segments[1].tts_path.is_empty());
        assert_eq!(changed.chapters[0].segments[1].status, "done");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn changing_the_effect_preset_invalidates_audio() {
        let (store, dir) = store("preset");
        let mut book = store.create("Book", "", "").unwrap();
        book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter("c1", "One", vec![segment("s1", "hello")])]),
                    ..Update::default()
                },
            )
            .unwrap();
        write_audio(&store, &mut book, "s1", &[0.1; 800]);
        let updated = store
            .update(
                &book.id,
                Update {
                    effect_preset: Some("preset-1".into()),
                    ..Update::default()
                },
            )
            .unwrap();
        assert!(updated.chapters[0].segments[0].tts_path.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn changing_engine_params_invalidates_audio() {
        let (store, dir) = store("params");
        let mut book = store.create("Book", "", "").unwrap();
        book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![chapter("c1", "One", vec![segment("s1", "hello")])]),
                    ..Update::default()
                },
            )
            .unwrap();
        write_audio(&store, &mut book, "s1", &[0.1; 800]);
        let updated = store
            .update(
                &book.id,
                Update {
                    params: Some(std::collections::BTreeMap::from([(
                        "instruct".to_string(),
                        "a warm narrator".to_string(),
                    )])),
                    ..Update::default()
                },
            )
            .unwrap();
        assert_eq!(updated.params["instruct"], "a warm narrator");
        assert!(updated.chapters[0].segments[0].tts_path.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn assembles_chapters_with_gaps_and_marks() {
        let (store, dir) = store("assemble");
        let mut book = store.create("Book", "", "").unwrap();
        book = store
            .update(
                &book.id,
                Update {
                    chapters: Some(vec![
                        chapter(
                            "c1",
                            "First",
                            vec![segment("s1", "one"), segment("s2", "two")],
                        ),
                        chapter("c2", "", vec![segment("s3", "three")]),
                    ]),
                    paragraph_gap_ms: Some(100),
                    chapter_gap_ms: Some(200),
                    ..Update::default()
                },
            )
            .unwrap();
        write_audio(&store, &mut book, "s1", &[0.1; 800]);
        write_audio(&store, &mut book, "s2", &[0.2; 800]);
        write_audio(&store, &mut book, "s3", &[0.3; 800]);

        let (audio, marks) = assemble(&store, &book).unwrap();
        assert_eq!(audio.sample_rate, 8_000);
        // 800 + 800 (paragraph gap) + 800 + 1600 (chapter gap) + 800.
        assert_eq!(audio.samples.len(), 4_800);
        assert_eq!(marks.len(), 2);
        assert_eq!(marks[0].title, "First");
        assert_eq!(marks[0].start_ms, 0);
        assert_eq!(marks[0].end_ms, 300);
        assert_eq!(marks[1].title, "Chapter 2");
        assert_eq!(marks[1].start_ms, 500);
        assert_eq!(marks[1].end_ms, 600);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn assembly_needs_at_least_one_segment() {
        let (store, dir) = store("empty");
        let book = store.create("Book", "", "").unwrap();
        assert!(matches!(
            assemble(&store, &book),
            Err(CoreError::UserError(_))
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn writes_id3_chapter_frames() {
        let marks = vec![
            ChapterMark {
                title: "Intro".into(),
                start_ms: 0,
                end_ms: 1_500,
            },
            ChapterMark {
                title: "第二章".into(),
                start_ms: 1_500,
                end_ms: 4_000,
            },
        ];
        let tag = prepend_id3_chapters(b"FAKEMP3", "My Book", &marks);
        assert_eq!(&tag[..3], b"ID3");
        assert_eq!(tag[3], 4);
        let size = ((tag[6] as usize) << 21)
            | ((tag[7] as usize) << 14)
            | ((tag[8] as usize) << 7)
            | tag[9] as usize;
        assert_eq!(size, tag.len() - 10 - b"FAKEMP3".len());
        assert_eq!(&tag[tag.len() - 7..], b"FAKEMP3");

        // The first CHAP's start time is the four bytes after its id.
        let pos = tag.windows(4).position(|w| w == b"CHAP").unwrap();
        let body = pos + 10;
        assert_eq!(&tag[body..body + 3], b"ch0");
        let start = u32::from_be_bytes(tag[body + 4..body + 8].try_into().unwrap());
        let end = u32::from_be_bytes(tag[body + 8..body + 12].try_into().unwrap());
        assert_eq!((start, end), (0, 1_500));
        assert!(tag.windows(9).any(|w| w == "第二章".as_bytes()));
        assert!(tag.windows(4).any(|w| w == b"CTOC"));
    }

    fn choice(name: &str, values: &[&str]) -> laverock_core::ParamSpec {
        let mut spec = laverock_core::ParamSpec::new(
            name,
            "",
            laverock_core::ParamKind::Choice,
            serde_json::Value::String(values.first().copied().unwrap_or("").to_string()),
            "",
        );
        spec.options = values
            .iter()
            .map(|value| laverock_core::ParamOption {
                label: laverock_core::Localized::Text((*value).to_string()),
                value: (*value).to_string(),
            })
            .collect();
        spec
    }

    #[test]
    fn parses_preset_voice_selectors() {
        assert_eq!(preset_speaker("speaker:Vivian"), Some("Vivian"));
        assert_eq!(preset_speaker(" speaker: Uncle_Fu "), Some("Uncle_Fu"));
        assert_eq!(preset_speaker("speaker:"), None);
        assert_eq!(preset_speaker("p1796258076-defe"), None);
        assert_eq!(preset_speaker(""), None);
    }

    #[test]
    fn finds_the_engine_preset_voice_parameter() {
        // Qwen and Ming name it `speaker`, Kokoro names it `voice`; other
        // choice parameters must not be mistaken for voices.
        let params = vec![choice("speed", &[]), choice("speaker", &["Vivian"])];
        assert_eq!(preset_param(&params).unwrap().name, "speaker");
        let params = vec![choice("voice", &["af_heart"])];
        assert_eq!(preset_param(&params).unwrap().name, "voice");
        let params = vec![choice("language", &["zh", "en"])];
        assert!(preset_param(&params).is_none());
    }
}
