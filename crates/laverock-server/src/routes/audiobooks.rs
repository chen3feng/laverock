//! Audiobook projects: chapters of text segments, per-segment voices, and
//! whole-book WAV/MP3 export with chapter marks.

use axum::{
    extract::{Multipart, Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use laverock_core::{i18n, EffectChain};
use serde::Deserialize;
use std::collections::HashSet;

use super::{
    projects::{check_engine, check_voice},
    request_lang, ApiError, AppState,
};
use crate::{
    audiobooks::{self, Audiobook, Update},
    reference::is_valid_id,
};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/audiobooks", get(list_books).post(create_book))
        .route(
            "/api/audiobooks/{id}",
            get(get_book).patch(update_book).delete(delete_book),
        )
        .route("/api/audiobooks/{id}/synthesize", post(synthesize_book))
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
    if let Some(engine) = non_empty(&body.engine_id) {
        check_engine(&state, engine)?;
    }
    if let Some(voice) = non_empty(&body.voice_id) {
        check_voice(&state, voice)?;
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
                check_voice(&state, voice)?;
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
        check_voice(state, voice.trim())?;
    }
    Ok(())
}

/// `POST /api/audiobooks/{id}/synthesize` — multipart; repeated `segment`
/// fields re-run only those segments. Returns `202` with a `job_id`.
async fn synthesize_book(
    State(state): State<AppState>,
    Path(id): Path<String>,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let mut only = Vec::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("malformed multipart: {e}")))?
    {
        if field.name() == Some("segment") {
            let raw = field
                .text()
                .await
                .map_err(|e| ApiError::bad_request(format!("bad segment field: {e}")))?;
            if !raw.trim().is_empty() {
                only.push(raw.trim().to_string());
            }
        }
    }

    let book = state.audiobooks.get(&id)?;
    if book.engine_id.trim().is_empty() {
        return Err(user_error(i18n::Key::AudiobookSynthNoEngine));
    }
    check_engine(&state, &book.engine_id)?;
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
            check_voice(&state, voice)?;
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
        let cancelled = || worker.is_cancelled();
        match audiobooks::synthesize(
            &store, &manager, &profiles, &chain, &mut book, &only, &report, &cancelled,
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

/// `POST /api/audiobooks/{id}/export` — multipart `format=wav|mp3`.
async fn export_book(
    State(state): State<AppState>,
    Path(id): Path<String>,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let mut format = String::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("malformed multipart: {e}")))?
    {
        if field.name() == Some("format") {
            format = field
                .text()
                .await
                .map_err(|e| ApiError::bad_request(format!("bad format field: {e}")))?
                .trim()
                .to_ascii_lowercase();
        }
    }
    if format.is_empty() {
        format = "wav".to_string();
    }
    if format != "wav" && format != "mp3" {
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
        let (name, kind, bytes) = if format == "mp3" {
            let stage = i18n::Message::new(i18n::Key::AudiobookMp3Stage).render(lang);
            worker.emit("stage", serde_json::json!({ "message": stage }));
            match audiobooks::export_mp3(&audio, &book.name, &marks) {
                Ok(bytes) => ("book.mp3", "mp3", bytes),
                Err(e) => {
                    worker.fail(&render_error(&e, lang));
                    return;
                }
            }
        } else {
            match audiobooks::export_wav(&audio) {
                Ok(bytes) => ("book.wav", "wav", bytes),
                Err(e) => {
                    worker.fail(&render_error(&e, lang));
                    return;
                }
            }
        };
        worker.set_progress(0.85, None);
        if worker.is_cancelled() {
            worker.finish_cancelled(0);
            return;
        }
        if let Err(e) = store.write_export(&id, name, kind, &bytes) {
            worker.fail(&render_error(&e, lang));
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
    let bytes = state.audiobooks.segment_audio(&id, &segment)?;
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "audio/wav".to_string())],
        bytes,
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
