//! Audiobook projects: chapters of text segments, per-segment voices, and
//! whole-book WAV/MP3 export with chapter marks.

use axum::{
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use laverock_core::{encode_wav, i18n, CoreError, EffectChain};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

use super::{
    projects::{check_engine, check_voice},
    request_lang, ApiError, AppState,
};
use crate::{
    audiobooks::{self, Audiobook, Update},
    booktext,
    media::{Ffmpeg, M4bChapter},
    pdftext,
    reference::is_valid_id,
};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/audiobooks", get(list_books).post(create_book))
        .route(
            "/api/audiobooks/parse",
            post(parse_text).layer(DefaultBodyLimit::max(
                booktext::MAX_TEXT_BYTES + 1024 * 1024,
            )),
        )
        .route(
            "/api/audiobooks/import",
            post(import_book).layer(DefaultBodyLimit::max(pdftext::MAX_PDF_BYTES)),
        )
        .route(
            "/api/audiobooks/{id}",
            get(get_book).patch(update_book).delete(delete_book),
        )
        .route("/api/audiobooks/{id}/synthesize", post(synthesize_book))
        .route("/api/audiobooks/{id}/preview", post(preview_segment))
        .route("/api/audiobooks/{id}/export", post(export_book))
        .route(
            "/api/audiobooks/{id}/segments/{segment}/audio",
            get(segment_audio),
        )
        .route("/api/audiobooks/{id}/files/{name}", get(book_file))
}

async fn list_books(State(state): State<AppState>) -> Result<Json<Vec<Audiobook>>, ApiError> {
    Ok(Json(state.audiobooks.list()?))
}

#[derive(Debug, Deserialize)]
struct CreateBook {
    name: String,
    #[serde(default)]
    engine_id: String,
    #[serde(default)]
    voice_id: String,
}

async fn create_book(
    State(state): State<AppState>,
    Json(body): Json<CreateBook>,
) -> Result<Json<Audiobook>, ApiError> {
    validate_choice(&state, &body.engine_id, &body.voice_id)?;
    Ok(Json(state.audiobooks.create(
        &body.name,
        &body.engine_id,
        &body.voice_id,
    )?))
}

#[derive(Debug, Deserialize)]
struct ParseText {
    text: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    skip_front_matter: bool,
}

async fn parse_text(Json(body): Json<ParseText>) -> Result<Json<booktext::ParsedBook>, ApiError> {
    if body.text.len() > booktext::MAX_TEXT_BYTES {
        return Err(ApiError::bad_request(
            "the text is too large; 32 MB is the limit",
        ));
    }
    Ok(Json(booktext::parse(
        &body.text,
        &body.title,
        body.skip_front_matter,
    )))
}

/// `POST /api/audiobooks/import` — multipart `file` (a text-based PDF) and an
/// optional `skip_front_matter` flag. Returns the same parsed-book shape as
/// `/parse`, so the editor can share its import path. EPUB can use the same
/// endpoint once it has an extractor.
async fn import_book(mut multipart: Multipart) -> Result<Json<booktext::ParsedBook>, ApiError> {
    let mut filename = String::new();
    let mut bytes: Option<axum::body::Bytes> = None;
    let mut skip_front_matter = false;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("malformed multipart: {e}")))?
    {
        match field.name() {
            Some("file") => {
                filename = field.file_name().unwrap_or_default().to_string();
                bytes = Some(
                    field
                        .bytes()
                        .await
                        .map_err(|e| ApiError::bad_request(format!("bad file field: {e}")))?,
                );
            }
            Some("skip_front_matter") => {
                let raw = field.text().await.map_err(|e| {
                    ApiError::bad_request(format!("bad skip_front_matter field: {e}"))
                })?;
                skip_front_matter = matches!(raw.trim(), "1" | "true" | "yes");
            }
            _ => {}
        }
    }
    let bytes = bytes.ok_or_else(|| ApiError::bad_request("missing file"))?;
    let path = std::path::Path::new(&filename);
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if extension != "pdf" {
        return Err(ApiError::bad_request(
            "only text-based PDF files can be imported here",
        ));
    }
    let title = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    let text = pdftext::extract(&bytes, skip_front_matter).map_err(|error| match error {
        pdftext::ExtractError::NoText => user_error(i18n::Key::AudiobookImportPdfNoText),
        pdftext::ExtractError::Unreadable => user_error(i18n::Key::AudiobookImportPdfUnreadable),
    })?;
    Ok(Json(booktext::parse(&text, title, skip_front_matter)))
}

async fn get_book(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Audiobook>, ApiError> {
    Ok(Json(state.audiobooks.get(&id)?))
}

async fn update_book(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Update>,
) -> Result<Json<Audiobook>, ApiError> {
    // A voice may be validated against the engine the save is switching to,
    // not only the one currently on disk.
    let stored = state.audiobooks.get(&id)?;
    let engine = non_empty(&body.engine_id)
        .map(str::to_string)
        .unwrap_or_else(|| stored.engine_id.clone());
    if let Some(engine_id) = non_empty(&body.engine_id) {
        check_engine(&state, engine_id)?;
    }
    if let Some(voice) = non_empty(&body.voice_id) {
        check_book_voice(&state, &engine, voice)?;
    }
    // Engine parameters come from the same manifest list the synthesize
    // page renders, so validate them the same way before storing.
    if let Some(params) = &body.params {
        if !engine.trim().is_empty() {
            let specs = state.manager.parameters(engine.trim())?;
            crate::params::resolve(&specs, params)?;
        }
    }
    if let Some(preset) = non_empty(&body.effect_preset) {
        state.presets.get(preset)?;
    }
    // A stale per-segment voice should fail the save, not the synthesis job
    // after some segments have already been generated.
    if let Some(chapters) = &body.chapters {
        let mut seen = HashSet::new();
        for segment in chapters
            .iter()
            .flat_map(|chapter| chapter.segments.iter())
            .filter(|segment| !segment.text.trim().is_empty())
        {
            let voice = segment.voice_id.trim();
            if !voice.is_empty() && seen.insert(voice.to_string()) {
                check_book_voice(&state, &engine, voice)?;
            }
        }
    }
    Ok(Json(state.audiobooks.update(&id, body)?))
}

async fn delete_book(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.audiobooks.delete(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

fn validate_choice(state: &AppState, engine: &str, voice: &str) -> Result<(), ApiError> {
    if !engine.trim().is_empty() {
        check_engine(state, engine.trim())?;
    }
    if !voice.trim().is_empty() {
        check_book_voice(state, engine.trim(), voice.trim())?;
    }
    Ok(())
}

/// A voice selector is a saved profile or a `speaker:<value>` preset. A
/// preset is checked against the engine's own option list, so a stale or
/// mistyped speaker fails the save instead of the synthesis job.
fn check_book_voice(state: &AppState, engine: &str, voice: &str) -> Result<(), ApiError> {
    let voice = voice.trim();
    if voice.is_empty() {
        return Ok(());
    }
    if let Some(speaker) = audiobooks::preset_speaker(voice) {
        if engine.trim().is_empty() {
            return Err(ApiError::bad_request(
                "choose a synthesis engine before a preset voice",
            ));
        }
        let params = state.manager.parameters(engine.trim())?;
        let known = audiobooks::preset_param(&params)
            .is_some_and(|param| param.options.iter().any(|option| option.value == speaker));
        if !known {
            return Err(ApiError::bad_request(format!(
                "unknown preset voice for {engine}: {speaker}"
            )));
        }
        return Ok(());
    }
    check_voice(state, voice)
}

/// `POST /api/audiobooks/{id}/synthesize` — multipart; repeated `segment`
/// fields re-run only those segments, and `force=1` re-runs every spoken
/// segment instead of resuming. Returns `202` with a `job_id`.
async fn synthesize_book(
    State(state): State<AppState>,
    Path(id): Path<String>,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let mut only = Vec::new();
    let mut force = false;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("malformed multipart: {e}")))?
    {
        match field.name() {
            Some("segment") => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad segment field: {e}")))?;
                if !raw.trim().is_empty() {
                    only.push(raw.trim().to_string());
                }
            }
            Some("force") => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad force field: {e}")))?;
                force = matches!(raw.trim(), "1" | "true" | "yes");
            }
            _ => {}
        }
    }

    let book = state.audiobooks.get(&id)?;
    if book.engine_id.trim().is_empty() {
        return Err(user_error(i18n::Key::AudiobookSynthNoEngine));
    }
    check_engine(&state, &book.engine_id)?;
    // Resolve the book's parameters before starting the job, so a bad value
    // fails the request instead of every segment.
    audiobooks::synthesis_params(&state.manager, &book.engine_id, &book.params)?;
    let mut voices = HashSet::new();
    for segment in book
        .chapters
        .iter()
        .flat_map(|chapter| chapter.segments.iter())
        .filter(|segment| !segment.text.trim().is_empty())
    {
        let voice = if segment.voice_id.trim().is_empty() {
            book.voice_id.trim()
        } else {
            segment.voice_id.trim()
        };
        if !voice.is_empty() && voices.insert(voice.to_string()) {
            check_book_voice(&state, &book.engine_id, voice)?;
        }
    }
    let chain = if book.effect_preset.trim().is_empty() {
        EffectChain::default()
    } else {
        state.presets.get(&book.effect_preset)?.chain
    };

    let job = state.jobs.create("audiobook")?;
    let worker = job.clone();
    let supervisor = job.clone();
    let store = state.audiobooks.clone();
    let manager = state.manager.clone();
    let profiles = state.profiles.clone();
    let global_pronunciations = state.settings.get().pronunciation_list();
    let lang = request_lang();

    let handle = tokio::task::spawn_blocking(move || {
        worker.start();
        let mut book = match store.get(&id) {
            Ok(book) => book,
            Err(e) => {
                worker.fail(&render_error(&e, lang));
                return;
            }
        };
        let report = |step: usize, total: usize| {
            let value = if total == 0 {
                0.0
            } else {
                step as f32 / total as f32
            };
            let message = i18n::Message::new(i18n::Key::AudiobookSynthProgress)
                .arg("i", step + 1)
                .arg("n", total)
                .render(lang);
            worker.emit("stage", serde_json::json!({ "message": message }));
            worker.set_progress(value, Some(&message));
        };
        let segment_done = |id: &str, duration: f32| {
            worker.emit(
                "segment",
                serde_json::json!({
                    "id": id,
                    "path": format!("{}/{id}.mp3", audiobooks::SEGMENT_DIR),
                    "duration": duration,
                    "status": "done",
                }),
            );
        };
        let cancel_job = worker.clone();
        let control = laverock_core::RunControl {
            cancel: Some(std::sync::Arc::new(move || cancel_job.is_cancelled())),
            ..Default::default()
        };
        match audiobooks::synthesize(
            &store,
            &manager,
            &profiles,
            &chain,
            &global_pronunciations,
            &mut book,
            &only,
            force,
            &report,
            &segment_done,
            &control,
        ) {
            Ok(count) if worker.is_cancelled() => worker.finish_cancelled(count as u32),
            Ok(count) => worker.finish(count as u32),
            Err(e) if worker.is_cancelled() => {
                worker.log(&render_error(&e, lang));
                worker.finish_cancelled(0);
            }
            Err(e) => worker.fail(&render_error(&e, lang)),
        }
    });

    tokio::spawn(async move {
        if let Err(e) = handle.await {
            supervisor.fail(&format!("audiobook task failed: {e}"));
        }
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "job_id": job.id() })),
    )
        .into_response())
}

/// `POST /api/audiobooks/{id}/export` — multipart `format=wav|mp3` and an
/// optional `bitrate` in kbps for the lossy formats.
async fn export_book(
    State(state): State<AppState>,
    Path(id): Path<String>,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let mut format = String::new();
    let mut bitrate = audiobooks::SEGMENT_BITRATE_KBPS;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("malformed multipart: {e}")))?
    {
        match field.name() {
            Some("format") => {
                format = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad format field: {e}")))?
                    .trim()
                    .to_ascii_lowercase();
            }
            Some("bitrate") => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad bitrate field: {e}")))?;
                if let Ok(value) = raw.trim().parse::<u32>() {
                    // The segment cache is the source for exports, so a
                    // higher bitrate would only re-encode it.
                    bitrate = audiobooks::clamp_export_bitrate(value);
                }
            }
            _ => {}
        }
    }
    if format.is_empty() {
        format = "wav".to_string();
    }
    if !matches!(format.as_str(), "wav" | "mp3" | "mp3-split" | "m4b") {
        return Err(ApiError::bad_request(format!(
            "unknown export format: {format}"
        )));
    }
    // Fail early on a missing/empty book instead of inside the job.
    let book = state.audiobooks.get(&id)?;
    if !book
        .chapters
        .iter()
        .flat_map(|chapter| chapter.segments.iter())
        .any(|segment| !segment.tts_path.is_empty())
    {
        return Err(user_error(i18n::Key::AudiobookNoAudio));
    }
    let ffmpeg = if format == "m4b" {
        let configured = state.settings.get().ffmpeg_path;
        Some(
            Ffmpeg::discover(&configured)
                .ok_or_else(|| user_error(i18n::Key::AudiobookM4bNoFfmpeg))?,
        )
    } else {
        None
    };

    let job = state.jobs.create("audiobook-export")?;
    let worker = job.clone();
    let supervisor = job.clone();
    let store = state.audiobooks.clone();
    let lang = request_lang();

    let handle = tokio::task::spawn_blocking(move || {
        worker.start();
        if worker.is_cancelled() {
            worker.finish_cancelled(0);
            return;
        }
        let book = match store.get(&id) {
            Ok(book) => book,
            Err(e) => {
                worker.fail(&render_error(&e, lang));
                return;
            }
        };
        let stage = i18n::Message::new(i18n::Key::AudiobookExportStage).render(lang);
        worker.emit("stage", serde_json::json!({ "message": stage }));
        worker.set_progress(0.1, None);
        let (audio, marks) = match audiobooks::assemble(&store, &book) {
            Ok(result) => result,
            Err(e) => {
                worker.fail(&render_error(&e, lang));
                return;
            }
        };
        worker.set_progress(0.5, None);
        if worker.is_cancelled() {
            worker.finish_cancelled(0);
            return;
        }

        let written = match format.as_str() {
            "wav" => audiobooks::export_wav(&audio).and_then(|bytes| {
                store
                    .write_export(&id, "book.wav", "wav", &book.name, &bytes)
                    .map(|_| ())
            }),
            "mp3" => {
                let stage = i18n::Message::new(i18n::Key::AudiobookMp3Stage).render(lang);
                worker.emit("stage", serde_json::json!({ "message": stage }));
                audiobooks::export_mp3(&audio, &book.name, &marks, bitrate).and_then(|bytes| {
                    store
                        .write_export(&id, "book.mp3", "mp3", &book.name, &bytes)
                        .map(|_| ())
                })
            }
            "mp3-split" => {
                let stage = i18n::Message::new(i18n::Key::AudiobookMp3SplitStage).render(lang);
                worker.emit("stage", serde_json::json!({ "message": stage }));
                match audiobooks::export_mp3_chapters(&audio, &marks, bitrate)
                    .and_then(|files| crate::zipstore::zip_store(&files).map_err(CoreError::from))
                {
                    Ok(bytes) => store
                        .write_export(&id, "book-chapters.zip", "zip", &book.name, &bytes)
                        .map(|_| ()),
                    Err(e) => Err(e),
                }
            }
            "m4b" => {
                let stage = i18n::Message::new(i18n::Key::AudiobookM4bStage).render(lang);
                worker.emit("stage", serde_json::json!({ "message": stage }));
                let ffmpeg = match ffmpeg.as_ref() {
                    Some(ffmpeg) => ffmpeg,
                    None => {
                        worker.fail("ffmpeg is required for M4B export");
                        return;
                    }
                };
                let chapters: Vec<M4bChapter<'_>> = marks
                    .iter()
                    .map(|mark| M4bChapter {
                        title: &mark.title,
                        start_ms: mark.start_ms,
                        end_ms: mark.end_ms,
                    })
                    .collect();
                let dir = match store.export_dir(&id) {
                    Ok(dir) => dir,
                    Err(e) => {
                        worker.fail(&render_error(&e, lang));
                        return;
                    }
                };
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    worker.fail(&e.to_string());
                    return;
                }
                let tmp = dir.join(".book.m4b.tmp");
                let result = ffmpeg
                    .encode_m4b(
                        &audio.samples,
                        audio.sample_rate.max(1) as u32,
                        &book.name,
                        &chapters,
                        bitrate,
                        &tmp,
                    )
                    .and_then(|_| {
                        store.write_export_from_path(&id, "book.m4b", "m4b", &book.name, &tmp)
                    });
                if result.is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
                result.map(|_| ())
            }
            _ => unreachable!("format is validated above"),
        };
        if let Err(e) = written {
            worker.fail(&render_error(&e, lang));
            return;
        }
        worker.set_progress(0.85, None);
        if worker.is_cancelled() {
            worker.finish_cancelled(0);
            return;
        }
        worker.finish(1);
    });

    tokio::spawn(async move {
        if let Err(e) = handle.await {
            supervisor.fail(&format!("audiobook export task failed: {e}"));
        }
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "job_id": job.id() })),
    )
        .into_response())
}

async fn segment_audio(
    State(state): State<AppState>,
    Path((id, segment)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    if !is_valid_id(&segment) {
        return Err(ApiError::not_found(segment));
    }
    let (bytes, content_type) = state.audiobooks.segment_media(&id, &segment)?;
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, content_type.to_string())],
        bytes,
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
struct PreviewRequest {
    text: String,
    /// Engine picked in the editor. A newly imported book is still
    /// engine-less on disk until the first save, so preview must accept
    /// the unsaved choice instead of failing on the stored book.
    #[serde(default)]
    engine_id: String,
    #[serde(default)]
    voice_id: String,
    /// Unsaved engine parameter values from the editor's control grid.
    #[serde(default)]
    params: std::collections::BTreeMap<String, String>,
    #[serde(default = "default_trim")]
    trim: bool,
    #[serde(default)]
    gain_db: f32,
    /// Ad-hoc pronunciation overrides for this audition only.
    #[serde(default)]
    pronunciations: Vec<laverock_core::pronounce::Replacement>,
    /// The editor's book-wide table (possibly unsaved). It applies after the
    /// global table and before the segment's own entries.
    #[serde(default)]
    book_pronunciations: Vec<laverock_core::pronounce::Replacement>,
    /// Skip the global and book-wide tables for this audition.
    #[serde(default)]
    ignore_global_pronounce: bool,
}

fn default_trim() -> bool {
    true
}

/// `POST /api/audiobooks/{id}/preview` — synthesize one unsaved segment with
/// the book's engine and effect preset and return the WAV directly. Nothing
/// is written to the book, so the editor can audition text before saving or
/// generating the whole book.
async fn preview_segment(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<PreviewRequest>,
) -> Result<Response, ApiError> {
    let book = state.audiobooks.get(&id)?;
    let engine_id = if body.engine_id.trim().is_empty() {
        book.engine_id.trim().to_string()
    } else {
        body.engine_id.trim().to_string()
    };
    if engine_id.is_empty() {
        return Err(user_error(i18n::Key::AudiobookSynthNoEngine));
    }
    check_engine(&state, &engine_id)?;
    let text = body.text.trim().to_string();
    if text.is_empty() {
        return Err(ApiError::bad_request("segment text is empty"));
    }
    if text.chars().count() > 20_000 {
        return Err(ApiError::bad_request("segment text is too long"));
    }
    if !body.gain_db.is_finite() || !(-24.0..=24.0).contains(&body.gain_db) {
        return Err(ApiError::bad_request("gain_db must be between -24 and 24"));
    }
    let voice_id = if body.voice_id.trim().is_empty() {
        book.voice_id.trim().to_string()
    } else {
        body.voice_id.trim().to_string()
    };
    if !voice_id.is_empty() {
        check_book_voice(&state, &engine_id, &voice_id)?;
    }
    let chain = if book.effect_preset.trim().is_empty() {
        EffectChain::default()
    } else {
        state.presets.get(&book.effect_preset)?.chain
    };

    let manager = state.manager.clone();
    let profiles = state.profiles.clone();
    let default_voice = book.voice_id.clone();
    let raw_params = body.params.clone();
    let ignore_global = body.ignore_global_pronounce;
    let mut book_pronunciations = body.book_pronunciations;
    let mut pronunciations = body.pronunciations;
    laverock_core::pronounce::sanitize(&mut book_pronunciations);
    laverock_core::pronounce::sanitize(&mut pronunciations);
    let global = state.settings.get().pronunciation_list();
    let pronunciations = if ignore_global {
        pronunciations
    } else {
        let book_level = laverock_core::pronounce::combine(&global, &book_pronunciations, true);
        laverock_core::pronounce::combine(&book_level, &pronunciations, true)
    };
    let audio = tokio::task::spawn_blocking(move || {
        let defaults = manager.manifest_defaults(&engine_id)?;
        let params = audiobooks::synthesis_params(&manager, &engine_id, &raw_params)?;
        let (speed, num_steps) = crate::params::speed_and_steps(&params, &defaults);
        let mut voices = HashMap::new();
        audiobooks::synthesize_segment(
            &manager,
            &profiles,
            &chain,
            &engine_id,
            &default_voice,
            speed,
            num_steps,
            &params,
            audiobooks::SegmentInput {
                text: &text,
                pronunciations: &pronunciations,
                voice_id: &voice_id,
                trim: body.trim,
                gain_db: body.gain_db,
            },
            &mut voices,
            &laverock_core::RunControl::default(),
        )
    })
    .await
    .map_err(|e| ApiError::internal(format!("preview task failed: {e}")))??;

    let wav = encode_wav(&audio.samples, audio.sample_rate)?;
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "audio/wav".to_string())],
        wav,
    )
        .into_response())
}

async fn book_file(
    State(state): State<AppState>,
    Path((id, name)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let bytes = state.audiobooks.export_file(&id, &name)?;
    let content_type = if name.ends_with(".mp3") {
        "audio/mpeg"
    } else if name.ends_with(".m4b") {
        "audio/mp4"
    } else if name.ends_with(".zip") {
        "application/zip"
    } else {
        "audio/wav"
    };
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, content_type.to_string())],
        bytes,
    )
        .into_response())
}

fn user_error(key: i18n::Key) -> ApiError {
    ApiError::from(laverock_core::CoreError::UserError(i18n::Message::new(key)))
}

fn render_error(err: &laverock_core::CoreError, lang: i18n::Lang) -> String {
    match err {
        laverock_core::CoreError::UserError(message) => message.render(lang),
        other => other.to_string(),
    }
}
