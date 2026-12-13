//! Recorded takes — the raw material a voice is built from.
//!
//! Layout (one directory per capture):
//!   <data_dir>/captures/<id>/capture.json
//!   <data_dir>/captures/<id>/capture.wav
//!   <data_dir>/captures/<id>/capture.original.wav   (only when trimmed)
//!
//! A capture is independent of the voices it feeds. It can be shared by
//! several voices, outlives a deleted voice, and is managed on its own:
//! preview, re-transcribe, de-duplicate, delete. Voices keep working the
//! way they always did — a voice with no captures still uses its own
//! `reference.wav`, which is what every voice created before this store
//! existed is migrated to.

use crate::reference::{
    self, clip_facts, is_valid_id, new_id, sha256_hex, write_atomic, PreparedReference,
    ReferenceFacts,
};
use laverock_core::{
    decode_wav, encode_wav, resample_mono, trim_reference, trim_silence, CoreError, EnhanceMode,
    Enhancer, Result, TranscriptSegment,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

const CAPTURE_FILE: &str = "capture.wav";
pub(crate) const ORIGINAL_CAPTURE_FILE: &str = "capture.original.wav";

/// Silence inserted between takes when several captures are joined into
/// one reference clip. Long enough that an engine does not splice the end
/// of one take onto the start of the next, short enough to stay natural.
const COMBINE_GAP_SECS: f32 = 0.12;

/// Remove staged files an enhancement left behind when it was killed
/// between writing them and swapping them in. They are not referenced by
/// any manifest, so they can only be leftovers of an interrupted run.
fn remove_stale_staged(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') && name.ends_with(".tmp") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureMeta {
    pub id: String,
    pub name: String,
    /// Transcript of this take. Empty when it has not been transcribed
    /// yet, which is a normal intermediate state.
    pub prompt_text: String,
    /// Timed cues from the last automatic transcription. Cleared when the
    /// transcript is edited by hand, because they would no longer match.
    #[serde(default)]
    pub transcript_segments: Vec<TranscriptSegment>,
    /// Unix seconds.
    pub created_at: u64,
    /// Missing on captures written before analysis existed.
    #[serde(default)]
    pub reference: Option<ReferenceFacts>,
    /// Content hash of `capture.wav`; the identity used for de-duplication.
    #[serde(default)]
    pub sha256: String,
    /// Which enhancement stages produced `capture.wav`: `denoise`,
    /// `vocals` or `both`. Missing when the take is the raw upload
    /// (only its ends may have been trimmed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enhancement: Option<String>,
}

/// Something about a capture that will condition synthesis badly, or that
/// makes it not ready to be used in a voice. The UI localizes `code`.
#[derive(Debug, Clone, Serialize)]
pub struct CaptureIssue {
    /// `no_transcript`, `short`, `long`, `clipped`, `pause` or `quiet`.
    pub code: &'static str,
    /// The measured value behind the issue (seconds, or a fraction).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f32>,
}

impl CaptureIssue {
    fn new(code: &'static str, value: Option<f32>) -> Self {
        Self { code, value }
    }
}

/// A capture plus the facts the library view needs without downloading
/// the audio first.
#[derive(Debug, Clone, Serialize)]
pub struct CaptureView {
    #[serde(flatten)]
    pub meta: CaptureMeta,
    pub duration_secs: f32,
    pub bytes: u64,
    /// Warnings for the library card; empty means usable as-is.
    pub issues: Vec<CaptureIssue>,
    /// Older capture with byte-identical audio, if this is a duplicate.
    pub duplicate_of: Option<String>,
}

/// Readiness and quality warnings for one stored take.
pub fn issues_for(meta: &CaptureMeta) -> Vec<CaptureIssue> {
    let mut out = Vec::new();
    if meta.prompt_text.trim().is_empty() {
        out.push(CaptureIssue::new("no_transcript", None));
    }
    let Some(r) = &meta.reference else {
        return out;
    };
    if r.clipped_fraction > 0.001 {
        out.push(CaptureIssue::new("clipped", None));
    }
    if r.longest_pause_secs >= 0.8 {
        out.push(CaptureIssue::new("pause", Some(r.longest_pause_secs)));
    }
    if r.duration_secs > 0.0 && r.duration_secs < 1.5 {
        out.push(CaptureIssue::new("short", Some(r.duration_secs)));
    } else if r.duration_secs > 15.0 {
        out.push(CaptureIssue::new("long", Some(r.duration_secs)));
    }
    if r.peak > 0.0 && r.peak < 0.05 && r.clipped_fraction <= 0.001 {
        out.push(CaptureIssue::new("quiet", None));
    }
    out
}

#[derive(Clone)]
pub struct CaptureStore {
    root: PathBuf,
}

impl CaptureStore {
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self> {
        let root = data_dir.as_ref().join("captures");
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    /// Every capture, newest first, with issues and duplicate pointers.
    pub fn list(&self) -> Result<Vec<CaptureView>> {
        let mut metas = self.all_meta()?;
        // Oldest capture of each content hash is the canonical copy; a
        // newer one with identical audio can be deleted without loss.
        let mut canonical: HashMap<String, String> = HashMap::new();
        for meta in &metas {
            if !meta.sha256.is_empty() {
                canonical
                    .entry(meta.sha256.clone())
                    .or_insert_with(|| meta.id.clone());
            }
        }
        metas.sort_by_key(|m| std::cmp::Reverse(m.created_at));
        let mut out = Vec::with_capacity(metas.len());
        for meta in metas {
            // The facts are stored; the file size is not, so it comes from
            // disk. A capture whose facts predate analysis falls back to
            // measuring the clip.
            let clip = self.root.join(&meta.id).join(CAPTURE_FILE);
            let (measured_secs, bytes) = clip_facts(&clip);
            let duration_secs = meta
                .reference
                .as_ref()
                .map(|r| r.duration_secs)
                .filter(|secs| *secs > 0.0)
                .unwrap_or(measured_secs);
            let duplicate_of = canonical
                .get(&meta.sha256)
                .filter(|kept| **kept != meta.id)
                .cloned();
            out.push(CaptureView {
                issues: issues_for(&meta),
                duplicate_of,
                meta,
                duration_secs,
                bytes,
            });
        }
        Ok(out)
    }

    /// Metadata of every capture, oldest first. Unreadable directories are
    /// skipped with a warning rather than failing the whole listing.
    fn all_meta(&self) -> Result<Vec<CaptureMeta>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let manifest = entry.path().join("capture.json");
            if !manifest.is_file() {
                continue;
            }
            match fs::read_to_string(&manifest)
                .map_err(CoreError::from)
                .and_then(|raw| serde_json::from_str::<CaptureMeta>(&raw).map_err(CoreError::from))
            {
                Ok(meta) => out.push(meta),
                Err(e) => tracing::warn!(
                    "skipping unreadable capture {}: {e}",
                    entry.path().display()
                ),
            }
        }
        // Ties happen: several takes recorded in the same second. The id
        // breaks them so "the oldest copy" is the same answer every time.
        out.sort_by_key(|m| (m.created_at, m.id.clone()));
        Ok(out)
    }

    fn dir(&self, id: &str) -> Result<PathBuf> {
        if !is_valid_id(id) {
            return Err(CoreError::NotFound(format!("capture {id}")));
        }
        let dir = self.root.join(id);
        if !dir.is_dir() {
            return Err(CoreError::NotFound(format!("capture {id}")));
        }
        Ok(dir)
    }

    pub fn meta(&self, id: &str) -> Result<CaptureMeta> {
        let dir = self.dir(id)?;
        let raw = fs::read_to_string(dir.join("capture.json"))?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn get(&self, id: &str) -> Result<(CaptureMeta, Vec<u8>)> {
        let dir = self.dir(id)?;
        let raw = fs::read_to_string(dir.join("capture.json"))?;
        let meta: CaptureMeta = serde_json::from_str(&raw)?;
        let audio = fs::read(dir.join(CAPTURE_FILE))?;
        Ok((meta, audio))
    }

    /// The upload exactly as it arrived, before trimming and enhancement.
    /// Only enhanced takes keep one; `None` means there is nothing to
    /// compare against.
    pub fn get_original(&self, id: &str) -> Result<Option<Vec<u8>>> {
        let path = self.dir(id)?.join(ORIGINAL_CAPTURE_FILE);
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(fs::read(path)?))
    }

    /// Duration (seconds) and size of a stored take, measured from disk.
    pub fn facts(&self, id: &str) -> (f32, u64) {
        clip_facts(&self.root.join(id).join(CAPTURE_FILE))
    }

    /// Store a new take. `clean` trims the dead air at its ends (see
    /// [`reference::prepare`]); imports and migrations pass `false` so the
    /// bytes — and therefore the content hash — stay untouched.
    ///
    /// Returns the stored bytes alongside, so a voice can use exactly the
    /// clip that was ingested instead of processing the upload twice.
    pub fn ingest(
        &self,
        name: &str,
        prompt_text: &str,
        wav: &[u8],
        clean: bool,
    ) -> Result<(CaptureMeta, Vec<u8>)> {
        self.ingest_enhanced(name, prompt_text, wav, clean, EnhanceMode::Off, None)
    }

    /// Like [`Self::ingest`], then run the requested enhancement stages on
    /// the stored take. The untouched upload is kept as `capture.original.wav`
    /// so the user can compare, revert, or re-run a different mode later.
    pub fn ingest_enhanced(
        &self,
        name: &str,
        prompt_text: &str,
        wav: &[u8],
        clean: bool,
        enhance: EnhanceMode,
        enhancer: Option<&Enhancer>,
    ) -> Result<(CaptureMeta, Vec<u8>)> {
        reference::check_size(wav)?;
        let mut prepared = reference::prepare(wav, clean)?;
        let enhancement = Self::apply_enhancement(&mut prepared, wav, enhance, enhancer)?;
        let meta = self.write_new(name, prompt_text, &prepared, enhancement)?;
        Ok((meta, prepared.wav))
    }

    pub fn create(
        &self,
        name: &str,
        prompt_text: &str,
        wav: &[u8],
        clean: bool,
    ) -> Result<CaptureMeta> {
        self.ingest(name, prompt_text, wav, clean).map(|(m, _)| m)
    }

    pub fn create_enhanced(
        &self,
        name: &str,
        prompt_text: &str,
        wav: &[u8],
        clean: bool,
        enhance: EnhanceMode,
        enhancer: Option<&Enhancer>,
    ) -> Result<CaptureMeta> {
        self.ingest_enhanced(name, prompt_text, wav, clean, enhance, enhancer)
            .map(|(m, _)| m)
    }

    /// Re-run enhancement on a stored take, starting from the untouched
    /// upload. `Off` reverts to the trimmed original and clears the flag.
    pub fn enhance(&self, id: &str, mode: EnhanceMode, enhancer: &Enhancer) -> Result<CaptureMeta> {
        let dir = self.dir(id)?;
        let raw = fs::read_to_string(dir.join("capture.json"))?;
        let mut meta: CaptureMeta = serde_json::from_str(&raw)?;

        // A run killed mid-swap leaves its staged files here; they are not
        // part of any manifest, so the next run starts from a clean slate.
        remove_stale_staged(&dir);

        let capture = dir.join(CAPTURE_FILE);
        let original = dir.join(ORIGINAL_CAPTURE_FILE);
        let source = if original.is_file() {
            fs::read(&original)?
        } else if mode.is_off() {
            // Nothing was processed before; there is nothing to revert.
            return Ok(meta);
        } else {
            fs::read(&capture)?
        };

        let mut prepared = reference::prepare(&source, true)?;
        let enhancement = Self::apply_enhancement(&mut prepared, &source, mode, Some(enhancer))?;

        // Stage every new file first, swap the audio in with a rename, and
        // write the manifest last. A crash before the final write keeps the
        // previous audio, and the clip is never truncated in place.
        let staged_capture = reference::write_staged(&capture, &prepared.wav)?;
        let staged_original = match &prepared.original {
            // The untouched upload stays byte-identical across runs, so it
            // is only written the first time.
            Some(bytes) if !original.is_file() => match reference::write_staged(&original, bytes) {
                Ok(staged) => Some(staged),
                Err(e) => {
                    let _ = fs::remove_file(&staged_capture);
                    return Err(e);
                }
            },
            _ => None,
        };
        let swap = || -> std::io::Result<()> {
            if let Some(staged) = &staged_original {
                fs::rename(staged, &original)?;
            }
            fs::rename(&staged_capture, &capture)
        };
        if let Err(e) = swap() {
            let _ = fs::remove_file(&staged_capture);
            if let Some(staged) = &staged_original {
                let _ = fs::remove_file(staged);
            }
            return Err(e.into());
        }
        meta.reference = Some(prepared.facts.clone());
        meta.sha256 = sha256_hex(&prepared.wav);
        meta.enhancement = enhancement;
        write_atomic(
            &dir.join("capture.json"),
            &serde_json::to_vec_pretty(&meta)?,
        )?;
        Ok(meta)
    }

    /// Run the stages on `prepared`, replacing its bytes and facts. The
    /// parameter list mirrors what both entry points have on hand; the
    /// untouched upload is passed as `raw`.
    fn apply_enhancement(
        prepared: &mut PreparedReference,
        raw: &[u8],
        mode: EnhanceMode,
        enhancer: Option<&Enhancer>,
    ) -> Result<Option<String>> {
        if mode.is_off() {
            return Ok(None);
        }
        let enhancer = enhancer.ok_or_else(|| {
            CoreError::UserError(laverock_core::i18n::Message::new(
                laverock_core::i18n::Key::EnhanceModelsMissing,
            ))
        })?;
        let (samples, rate) = decode_wav(&prepared.wav)?;
        let processed = enhancer.apply(mode, &samples, rate.max(1) as u32)?;
        let rate = processed.sample_rate.max(1) as u32;
        // Processing changes what counts as dead air: denoising turns a
        // mic thump into silence and separation can leave a quiet tail.
        // Trim both ends again, with the same margin ingest keeps, so the
        // stored take starts and ends at the voice.
        let trimmed = trim_silence(
            &processed.samples,
            rate,
            reference::REFERENCE_EDGE_KEEP_SECS,
        );
        let kept = if trimmed.is_empty() {
            &processed.samples[..]
        } else {
            trimmed.as_ref()
        };
        prepared.facts = reference::facts_for(&processed.samples, rate, kept.len());
        prepared.wav = encode_wav(kept, processed.sample_rate)?;
        prepared.original = Some(raw.to_vec());
        Ok(Some(mode.as_str().to_string()))
    }

    fn write_new(
        &self,
        name: &str,
        prompt_text: &str,
        prepared: &PreparedReference,
        enhancement: Option<String>,
    ) -> Result<CaptureMeta> {
        let created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let id = new_id('c');
        let dir = self.root.join(&id);
        fs::create_dir_all(&dir)?;
        let meta = CaptureMeta {
            id: id.clone(),
            name: name.trim().to_string(),
            prompt_text: prompt_text.trim().to_string(),
            transcript_segments: Vec::new(),
            created_at,
            reference: Some(prepared.facts.clone()),
            sha256: sha256_hex(&prepared.wav),
            enhancement,
        };
        // Manifest last and atomically, like the voice store: a directory
        // without capture.json is ignored by list().
        fs::write(dir.join(CAPTURE_FILE), &prepared.wav)?;
        if let Some(original) = &prepared.original {
            fs::write(dir.join(ORIGINAL_CAPTURE_FILE), original)?;
        }
        write_atomic(
            &dir.join("capture.json"),
            &serde_json::to_vec_pretty(&meta)?,
        )?;
        Ok(meta)
    }

    /// Rename a take and/or set its transcript. Both are optional; an
    /// empty transcript is allowed (the take simply is not transcribed).
    pub fn update(
        &self,
        id: &str,
        name: Option<&str>,
        prompt_text: Option<&str>,
    ) -> Result<CaptureMeta> {
        let dir = self.dir(id)?;
        let raw = fs::read_to_string(dir.join("capture.json"))?;
        let mut meta: CaptureMeta = serde_json::from_str(&raw)?;
        if let Some(name) = name {
            meta.name = name.trim().to_string();
        }
        if let Some(text) = prompt_text {
            meta.prompt_text = text.trim().to_string();
            // Timed cues describe the old text; a manual edit invalidates
            // them, and the next transcription rebuilds both.
            meta.transcript_segments.clear();
        }
        write_atomic(
            &dir.join("capture.json"),
            &serde_json::to_vec_pretty(&meta)?,
        )?;
        Ok(meta)
    }

    /// Store an automatic transcription's text and timed cues in one write.
    pub fn set_transcript(
        &self,
        id: &str,
        text: &str,
        segments: Vec<TranscriptSegment>,
    ) -> Result<CaptureMeta> {
        let dir = self.dir(id)?;
        let raw = fs::read_to_string(dir.join("capture.json"))?;
        let mut meta: CaptureMeta = serde_json::from_str(&raw)?;
        meta.prompt_text = text.trim().to_string();
        meta.transcript_segments = segments;
        write_atomic(
            &dir.join("capture.json"),
            &serde_json::to_vec_pretty(&meta)?,
        )?;
        Ok(meta)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let dir = self.dir(id)?;
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    /// Delete takes whose audio is byte-identical to an older one,
    /// keeping the oldest of each group. Returns `(removed, kept)` pairs
    /// so callers can repoint voices at the copy that survived.
    pub fn dedupe(&self) -> Result<Vec<(String, String)>> {
        let mut seen: HashMap<String, String> = HashMap::new();
        let mut removed = Vec::new();
        for meta in self.all_meta()? {
            if meta.sha256.is_empty() {
                continue;
            }
            match seen.get(&meta.sha256) {
                Some(kept) => {
                    self.delete(&meta.id)?;
                    removed.push((meta.id, kept.clone()));
                }
                None => {
                    seen.insert(meta.sha256.clone(), meta.id);
                }
            }
        }
        Ok(removed)
    }
}

/// Several captures joined into the single clip an engine is given.
#[derive(Debug, Clone)]
pub struct CombinedReference {
    pub wav: Vec<u8>,
    pub text: String,
    /// Captures that made it into `wav`.
    pub used: usize,
    /// Captures left out because the clip already reached the limit.
    pub dropped: usize,
    /// Whether `wav` was cut inside a take. The take's stored transcript
    /// then describes more audio than the clip and must be re-derived
    /// before an engine conditions on the pair.
    pub trimmed: bool,
}

/// Join captures, in the order given, into one reference clip of at most
/// `max_secs`.
///
/// Engines take one prompt clip, and they are sensitive to its length —
/// VoxCPM2's encoder input is a fixed 15 s tensor, LongCat budgets the
/// reference inside a ~30 s request — so the list is consumed in order
/// and cut at the engine's limit rather than concatenated blindly. Every
/// take is resampled to the first one's rate; takes are separated by
/// [`COMBINE_GAP_SECS`] of silence.
pub fn combine(clips: &[(CaptureMeta, Vec<u8>)], max_secs: f32) -> Result<CombinedReference> {
    if clips.is_empty() {
        return Err(CoreError::BadRequest("no captures to combine".into()));
    }
    let mut decoded = Vec::with_capacity(clips.len());
    let mut rate = 0u32;
    for (_, wav) in clips {
        let (samples, sr) = decode_wav(wav)?;
        let sr = sr.max(1) as u32;
        if rate == 0 {
            rate = sr;
        }
        decoded.push(resample_mono(&samples, sr, rate));
    }
    let rate_f = rate as f32;
    let gap = vec![0.0f32; (COMBINE_GAP_SECS * rate_f).round() as usize];

    let mut samples: Vec<f32> = Vec::new();
    let mut texts: Vec<&str> = Vec::new();
    let mut used = 0usize;
    let mut trimmed = false;
    for ((meta, _), clip) in clips.iter().zip(decoded.iter()) {
        let secs = clip.len() as f32 / rate_f;
        if used > 0 && (samples.len() as f32 + gap.len() as f32) / rate_f + secs > max_secs {
            break;
        }
        if used > 0 {
            samples.extend_from_slice(&gap);
        }
        if used == 0 && secs > max_secs {
            // A single long take is cut at the limit, at a quiet point.
            let cut = trim_reference(clip, rate, max_secs);
            samples.extend_from_slice(&cut);
            trimmed = true;
        } else {
            samples.extend_from_slice(clip);
        }
        if !meta.prompt_text.trim().is_empty() {
            texts.push(meta.prompt_text.trim());
        }
        used += 1;
    }

    Ok(CombinedReference {
        wav: encode_wav(&samples, rate as i32)?,
        text: texts.join(" "),
        used,
        dropped: clips.len() - used,
        trimmed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use laverock_core::encode_wav;

    fn tone(secs: f32) -> Vec<u8> {
        tone_at(secs, 220.0)
    }

    fn tone_at(secs: f32, hz: f32) -> Vec<u8> {
        let sr = 24_000u32;
        let samples: Vec<f32> = (0..(sr as f32 * secs) as usize)
            .map(|i| 0.3 * (i as f32 * hz * std::f32::consts::TAU / sr as f32).sin())
            .collect();
        encode_wav(&samples, sr as i32).expect("encode")
    }

    fn store() -> (CaptureStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "laverock-captures-{}-{}",
            std::process::id(),
            reference::random_suffix()
        ));
        let store = CaptureStore::open(&dir).expect("open");
        (store, dir)
    }

    fn meta(name: &str, text: &str) -> CaptureMeta {
        CaptureMeta {
            id: name.into(),
            name: name.into(),
            prompt_text: text.into(),
            transcript_segments: Vec::new(),
            created_at: 0,
            reference: None,
            sha256: String::new(),
            enhancement: None,
        }
    }

    #[test]
    fn meta_without_enhancement_field_still_loads() {
        let legacy = r#"{"id":"c1","name":"take","prompt_text":"你好","created_at":1}"#;
        let meta: CaptureMeta = serde_json::from_str(legacy).expect("legacy meta");
        assert_eq!(meta.id, "c1");
        assert_eq!(meta.enhancement, None);
        assert_eq!(meta.sha256, "");
        let round = serde_json::to_string(&meta).expect("serialize");
        assert!(!round.contains("enhancement"), "unset field is skipped");
    }

    #[test]
    fn transcripts_keep_timed_cues_until_edited_by_hand() {
        let (store, dir) = store();
        let take = store.create("a", "", &tone(2.0), false).expect("create");
        let cues = vec![TranscriptSegment {
            start: 0.0,
            end: 1.0,
            text: "你好".into(),
        }];
        let updated = store
            .set_transcript(&take.id, "你好世界", cues.clone())
            .expect("set");
        assert_eq!(updated.transcript_segments, cues);
        let (reloaded, _) = store.get(&take.id).expect("get");
        assert_eq!(reloaded.transcript_segments, cues);

        // A hand edit replaces the text, so the old timings no longer apply.
        let edited = store.update(&take.id, None, Some("手动改")).expect("edit");
        assert_eq!(edited.prompt_text, "手动改");
        assert!(edited.transcript_segments.is_empty());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn combine_stops_at_the_limit_and_keeps_transcripts_aligned() {
        let clips = vec![
            (meta("a", "第一段"), tone(2.0)),
            (meta("b", "第二段"), tone(2.0)),
            (meta("c", "第三段"), tone(2.0)),
        ];
        let joined = combine(&clips, 5.0).expect("combine");
        assert_eq!(joined.used, 2, "{joined:?}");
        assert_eq!(joined.dropped, 1);
        assert_eq!(joined.text, "第一段 第二段");
        let (samples, rate) = decode_wav(&joined.wav).expect("decode");
        assert!((samples.len() as f32 / rate as f32 - 4.12).abs() < 0.05);
    }

    #[test]
    fn combine_cuts_a_single_long_take() {
        let clips = vec![(meta("a", "长"), tone(9.0))];
        let joined = combine(&clips, 4.0).expect("combine");
        assert_eq!(joined.used, 1);
        let (samples, rate) = decode_wav(&joined.wav).expect("decode");
        assert!(samples.len() as f32 / rate as f32 <= 4.01);
    }

    #[test]
    fn list_flags_duplicates_and_missing_transcripts() {
        let (store, dir) = store();
        let wav = tone(2.0);
        let first = store.create("a", "文字", &wav, false).expect("create");
        let dup = store.create("b", "文字", &wav, false).expect("create");
        // A different pitch, so this take is not byte-identical too.
        let silent_text = store
            .create("c", "", &tone_at(2.0, 300.0), false)
            .expect("create");

        let views = store.list().expect("list");
        assert_eq!(views.len(), 3);
        let by_id = |id: &str| views.iter().find(|v| v.meta.id == id).expect(id);
        // Exactly one of the identical takes points at the other. Which
        // one is kept is deterministic (oldest, id as tie-break) but not
        // worth pinning down here.
        let (kept, dropped) = match (&by_id(&first.id).duplicate_of, &by_id(&dup.id).duplicate_of) {
            (None, Some(other)) if *other == first.id => (first.id.clone(), dup.id.clone()),
            (Some(other), None) if *other == dup.id => (dup.id.clone(), first.id.clone()),
            (a, b) => panic!("duplicates not paired: {a:?} / {b:?}"),
        };
        let codes: Vec<_> = by_id(&silent_text.id)
            .issues
            .iter()
            .map(|i| i.code)
            .collect();
        assert!(codes.contains(&"no_transcript"), "{codes:?}");

        let removed = store.dedupe().expect("dedupe");
        assert_eq!(removed, vec![(dropped.clone(), kept.clone())]);
        assert!(store.get(&dropped).is_err());
        assert!(store.get(&kept).is_ok());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn original_audio_exists_only_for_enhanced_takes() {
        let (store, dir) = store();
        let wav = tone(2.0);
        let take = store.create("a", "文字", &wav, false).expect("create");
        assert!(store.get_original(&take.id).expect("read").is_none());

        fs::write(
            dir.join("captures")
                .join(&take.id)
                .join(ORIGINAL_CAPTURE_FILE),
            &wav,
        )
        .expect("write");
        assert_eq!(
            store.get_original(&take.id).expect("read"),
            Some(wav),
            "the untouched upload is served back verbatim"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn enhancement_swaps_the_audio_atomically_and_keeps_the_hash_in_step() {
        let (store, dir) = store();
        let wav = tone(2.0);
        let take = store.create("a", "文字", &wav, false).expect("create");
        let take_dir = dir.join("captures").join(&take.id);
        // As if the take had been enhanced before: the untouched upload is
        // kept next to the processed audio.
        fs::write(take_dir.join(ORIGINAL_CAPTURE_FILE), &wav).expect("original");
        fs::write(take_dir.join(CAPTURE_FILE), tone_at(2.0, 330.0)).expect("processed");
        // A run killed mid-swap leaves a staged file behind.
        let stale = take_dir.join(".capture.wav.1.2.tmp");
        fs::write(&stale, b"stale").expect("staged");

        let enhancer = Enhancer::discover(&dir.join("models"), None);
        let reverted = store
            .enhance(&take.id, EnhanceMode::Off, &enhancer)
            .expect("revert");

        let audio = fs::read(take_dir.join(CAPTURE_FILE)).expect("audio");
        assert_eq!(audio, wav, "the original is restored byte for byte");
        assert_eq!(sha256_hex(&audio), reverted.sha256);
        assert!(
            !stale.exists(),
            "a staged file from a killed run is dropped"
        );
        let leftovers = fs::read_dir(&take_dir)
            .expect("dir")
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0, "the swap leaves no temp files behind");
        fs::remove_dir_all(&dir).ok();
    }
}
