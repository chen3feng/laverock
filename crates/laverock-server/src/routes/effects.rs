//! Post-processing effect catalog, saved presets, previews and history
//! rendering.
//!
//! The catalog is served so the web UI renders controls from the same
//! ranges the server validates. Presets are named chains; voices and
//! history entries reference them. Applying a chain to a history entry
//! keeps the original `audio.wav` and writes `processed.wav` next to it.

use axum::{
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use laverock_core::{decode_wav_channels, effect_catalog, encode_wav_channels, Audio, EffectChain};

use super::{ApiError, AppState};
use crate::{history::HistoryMeta, presets::EffectPreset};

/// Same ceiling as the other endpoints that accept an uploaded clip.
const MAX_AUDIO_BYTES: usize = 200 * 1024 * 1024;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/effects", get(list_effects))
        .route(
            "/api/effects/presets",
            get(list_presets).post(create_preset),
        )
        .route(
            "/api/effects/presets/{id}",
            axum::routing::put(update_preset).delete(delete_preset),
        )
        .route(
            "/api/effects/preview",
            axum::routing::post(preview).layer(DefaultBodyLimit::max(MAX_AUDIO_BYTES)),
        )
        .route(
            "/api/history/{id}/effects",
            axum::routing::post(apply_history_effects).delete(revert_history_effects),
        )
}

/// Effect definitions plus the saved presets, in one call for the editor.
async fn list_effects(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "catalog": effect_catalog(),
        "presets": state.presets.list(),
    }))
}

async fn list_presets(State(state): State<AppState>) -> Json<Vec<EffectPreset>> {
    Json(state.presets.list())
}

#[derive(serde::Deserialize)]
struct PresetBody {
    name: String,
    chain: EffectChain,
}

async fn create_preset(
    State(state): State<AppState>,
    Json(body): Json<PresetBody>,
) -> Result<Json<EffectPreset>, ApiError> {
    Ok(Json(state.presets.create(&body.name, body.chain)?))
}

async fn update_preset(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<PresetBody>,
) -> Result<Json<EffectPreset>, ApiError> {
    Ok(Json(state.presets.update(&id, &body.name, body.chain)?))
}

async fn delete_preset(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.presets.delete(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Apply a chain to an uploaded clip and return the result. Used by the
/// history editor's preview button; synthesis applies chains server-side
/// without a round trip.
async fn preview(
    State(_state): State<AppState>,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let mut audio: Option<Vec<u8>> = None;
    let mut chain: Option<EffectChain> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("malformed multipart: {e}")))?
    {
        match field.name() {
            Some("audio") => {
                audio = Some(
                    field
                        .bytes()
                        .await
                        .map_err(|e| ApiError::bad_request(format!("bad audio upload: {e}")))?
                        .to_vec(),
                )
            }
            Some("chain") => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad chain field: {e}")))?;
                let parsed: EffectChain = serde_json::from_str(&raw)
                    .map_err(|e| ApiError::bad_request(format!("invalid effect chain: {e}")))?;
                parsed.validate()?;
                chain = Some(parsed);
            }
            _ => {}
        }
    }
    let audio = audio
        .filter(|b| !b.is_empty())
        .ok_or_else(|| ApiError::bad_request("missing required field: audio"))?;
    let chain = chain.unwrap_or_default();
    let (samples, channels, rate) = decode_wav_channels(&audio)?;
    let input = Audio {
        samples,
        sample_rate: rate as i32,
        channels,
    };
    let output = chain.apply(&input)?;
    let wav = encode_wav_channels(&output.samples, output.sample_rate, output.channels)?;
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "audio/wav".to_string()),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"effect-preview.wav\"".to_string(),
            ),
        ],
        wav,
    )
        .into_response())
}

#[derive(serde::Deserialize)]
struct ApplyBody {
    chain: EffectChain,
    /// Preset name recorded on the entry for display, when the chain came
    /// from a saved preset.
    #[serde(default)]
    preset: Option<String>,
}

/// Render a history entry through a chain. The original stays untouched;
/// the result is stored as `processed.wav` and the entry's metadata gains
/// the chain so the UI can show and re-edit it.
async fn apply_history_effects(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ApplyBody>,
) -> Result<Json<HistoryMeta>, ApiError> {
    body.chain.validate()?;
    if body.chain.is_empty() {
        return Ok(Json(state.history.revert_processed(&id)?));
    }
    let path = state.history.audio_path(&id)?;
    let bytes = tokio::fs::read(path).await?;
    let (samples, channels, rate) = decode_wav_channels(&bytes)?;
    let input = Audio {
        samples,
        sample_rate: rate as i32,
        channels,
    };
    let output = body.chain.apply(&input)?;
    let wav = encode_wav_channels(&output.samples, output.sample_rate, output.channels)?;
    Ok(Json(state.history.attach_processed(
        &id,
        &wav,
        &body.chain,
        body.preset.as_deref(),
    )?))
}

/// Drop the processed rendering and return to the original.
async fn revert_history_effects(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<HistoryMeta>, ApiError> {
    Ok(Json(state.history.revert_processed(&id)?))
}
