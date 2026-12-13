//! Speech/music synthesis, blocking WAV or Server-Sent Events.

use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Router,
};
use base64::Engine as _;
use laverock_core::{
    decode_wav, encode_wav_channels, segment::SegmentCache, trim_silence, Audio, AudioSink,
    ConvertRequest, CoreError, EffectChain, EngineManager, SynthRequest, TaskKind,
};
use std::sync::Arc;

use super::{error_frame, sse_frame, ApiError, AppState};
use crate::synth_cache::request_key;

/// Upper bound on how many variant takes one streaming request may ask
/// for. Kept small because each take is a full inference run.
const MAX_SAMPLES: u32 = 4;

/// Source clips for conversion and music editing can be minutes long;
/// 200 MB matches the WAV import limit used by projects.
const MAX_AUDIO_BYTES: usize = 200 * 1024 * 1024;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/engines/{id}/synthesize",
            post(synthesize).layer(DefaultBodyLimit::max(MAX_AUDIO_BYTES)),
        )
        .route(
            "/api/engines/{id}/convert",
            post(convert).layer(DefaultBodyLimit::max(MAX_AUDIO_BYTES)),
        )
}

#[allow(clippy::too_many_arguments)]
async fn synthesize(
    Path(engine_id): Path<String>,
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let mut text: Option<String> = None;
    let mut prompt_bytes: Option<Vec<u8>> = None;
    let mut audio_bytes: Option<Vec<u8>> = None;
    let mut prompt_text: Option<String> = None;
    let mut profile_id: Option<String> = None;
    let mut samples: u32 = 1;
    // Stream audio as each sentence is ready (SSE path, single take only).
    let mut stream_audio = false;
    // Post-processing: an inline chain (JSON) or a saved preset by id.
    let mut effects_raw: Option<String> = None;
    let mut effect_preset: Option<String> = None;
    // Raw values for manifest-declared synthesis parameters.
    let mut raw_params: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    // Ad-hoc `原文 => 替换` overrides, applied only to the text sent to the
    // engine. One multipart field per entry; the displayed/history text is
    // unchanged.
    let mut pronunciations: Vec<laverock_core::pronounce::Replacement> = Vec::new();
    // Opt out of the settings page's global table for this request.
    let mut ignore_global_pronounce = false;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("malformed multipart: {e}")))?
    {
        let name = field.name().map(str::to_string);
        match name.as_deref() {
            Some("text") => {
                text = Some(
                    field
                        .text()
                        .await
                        .map_err(|e| ApiError::bad_request(format!("bad text field: {e}")))?,
                );
            }
            Some("prompt") => {
                prompt_bytes =
                    Some(
                        field.bytes().await.map(|v| v.to_vec()).map_err(|e| {
                            ApiError::bad_request(format!("bad prompt upload: {e}"))
                        })?,
                    );
            }
            Some("audio") => {
                // Source song for a music editing route (repaint, cover,
                // lego, extract, complete).
                audio_bytes = Some(
                    field
                        .bytes()
                        .await
                        .map(|v| v.to_vec())
                        .map_err(|e| ApiError::bad_request(format!("bad audio upload: {e}")))?,
                );
            }
            Some("prompt_text") => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad prompt_text: {e}")))?;
                if !raw.trim().is_empty() {
                    prompt_text = Some(raw);
                }
            }
            Some("profile_id") => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad profile_id: {e}")))?;
                if !raw.trim().is_empty() {
                    profile_id = Some(raw.trim().to_string());
                }
            }
            Some("samples") => {
                // Not an engine parameter: how many variant takes a single
                // streaming request should produce. Clamped to a sane cap.
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad samples field: {e}")))?;
                samples = match raw.trim().parse::<u32>() {
                    Ok(n) => n.clamp(1, MAX_SAMPLES),
                    Err(_) => 1,
                };
            }
            Some("stream_audio") => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad stream_audio: {e}")))?;
                stream_audio = matches!(
                    raw.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "on" | "yes"
                );
            }
            Some("effects") => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad effects field: {e}")))?;
                if !raw.trim().is_empty() {
                    effects_raw = Some(raw);
                }
            }
            Some("effect_preset") => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad effect_preset: {e}")))?;
                if !raw.trim().is_empty() {
                    effect_preset = Some(raw.trim().to_string());
                }
            }
            Some("pronounce") => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad pronounce field: {e}")))?;
                if let Some(entry) = laverock_core::pronounce::parse_entry(&raw) {
                    pronunciations.push(entry);
                }
            }
            Some("ignore_global_pronounce") => {
                let raw = field.text().await.map_err(|e| {
                    ApiError::bad_request(format!("bad ignore_global_pronounce field: {e}"))
                })?;
                ignore_global_pronounce = matches!(raw.trim(), "1" | "true" | "yes" | "on");
            }
            Some(other) => {
                // Anything else is a candidate engine parameter; validated
                // against the engine's declared parameter list below.
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad {other} field: {e}")))?;
                raw_params.insert(other.to_string(), raw);
            }
            None => {}
        }
    }

    let text = text
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ApiError::bad_request("missing required field: text"))?;
    laverock_core::pronounce::sanitize(&mut pronunciations);
    // The settings page's global table applies first; this request's entries
    // win on the same `from`, and the checkbox can skip the global table.
    let global = state.settings.get().pronunciation_list();
    let pronunciations =
        laverock_core::pronounce::combine(&global, &pronunciations, !ignore_global_pronounce);
    // The engine speaks the overridden text; history and the result card
    // keep the original the user typed, with inline pinyin annotations
    // stripped back to plain characters.
    let spoken_text = laverock_core::pronounce::apply(&text, &pronunciations)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    // Some clone engines read digits with a Chinese frontend even in English
    // sentences; spell them out after the user's own overrides.
    let spoken_text = laverock_core::textnorm::expand_english_numbers(&spoken_text).into_owned();
    let display_text = laverock_core::pronounce::strip_annotations(&text);
    // The voice's default chain is resolved before `profile_id` is consumed
    // below; an explicit chain or preset on the request wins over it.
    let profile_effect_preset = profile_id
        .as_deref()
        .and_then(|id| state.profiles.get(id).ok())
        .and_then(|(meta, _)| meta.effect_preset);

    // A saved voice takes precedence over an ad-hoc upload. Reference audio
    // is optional at the API level: preset/voice-design engines do not need
    // one, and each engine reports what it requires.
    //
    // A voice built from several takes is joined here, cut at the engine's
    // own reference limit — that is the clip the engine conditions on.
    let (prompt_bytes, prompt_text) = if let Some(id) = profile_id {
        let limit = state
            .manager
            .reference_limit_secs(&engine_id)
            .unwrap_or(15.0);
        let combined = state.profiles.reference(&id, limit)?;
        if combined.dropped > 0 {
            tracing::info!(
                "voice {id}: {} of {} takes used ({limit} s limit for {engine_id})",
                combined.used,
                combined.used + combined.dropped
            );
        }
        (Some(combined.wav), Some(combined.text))
    } else {
        let text = prompt_text
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        (prompt_bytes.filter(|b| !b.is_empty()), text)
    };

    // Validate all engine parameters against the manifest's list.
    let param_specs = state.manager.parameters(&engine_id)?;
    let params = crate::params::resolve(&param_specs, &raw_params)?;
    let (chain, chain_name) = resolve_effect_chain(
        &state,
        effects_raw.as_deref(),
        effect_preset.as_deref(),
        profile_effect_preset.as_deref(),
    )?;

    // The two historical typed fields live in the parameter list too.
    let defaults = state.manager.manifest_defaults(&engine_id)?;
    let (speed, num_steps) = crate::params::speed_and_steps(&params, &defaults);

    let (prompt_samples, prompt_sr) = match prompt_bytes {
        Some(bytes) => {
            let (samples, rate) = decode_wav(&bytes)?;
            // Temporary recordings usually start before the speaker does
            // (and linger after they stop). Trim that dead air exactly like
            // profile ingest does; internal pauses stay, since only some
            // engines need them fixed up (MOSS-TTS does it itself).
            let trimmed = trim_silence(&samples, rate.max(1) as u32, 0.10);
            if trimmed.is_empty() {
                return Err(CoreError::UserError(laverock_core::i18n::Message::new(
                    laverock_core::i18n::Key::ReferenceSilent,
                ))
                .into());
            }
            (trimmed.into_owned(), rate)
        }
        None => (Vec::new(), 0),
    };

    // A source song for a music editing route; plain synthesis has none.
    let (input_samples, input_sr) = match audio_bytes.filter(|b| !b.is_empty()) {
        Some(bytes) => {
            let (samples, rate) = decode_wav(&bytes)?;
            if samples.is_empty() {
                return Err(ApiError::bad_request("the source audio is empty"));
            }
            (samples, rate)
        }
        None => (Vec::new(), 0),
    };

    let manager = state.manager.clone();
    let history = state.history.clone();
    let info = state.manager.list().into_iter().find(|e| e.id == engine_id);
    let engine_name = info
        .as_ref()
        .map(|e| e.name.clone())
        .unwrap_or_else(|| engine_id.clone());
    // Music entries are flagged in history so the UI can label them and
    // offer the right actions; everything else is speech.
    let engine_kind = info
        .as_ref()
        .map(|e| e.kind.clone())
        .unwrap_or_else(|| "speech".to_string());
    let task = TaskKind::from_output_kind(&engine_kind);

    // Long-text runs that split (engines declaring a policy, or the
    // server-side streaming split) persist each finished piece, so a
    // cancelled or crashed run can resume from the last one. Multiple takes
    // each need their own audio, so only a single-take run is cached.
    let segment_cache: Option<Arc<dyn SegmentCache>> = if task == TaskKind::Tts && samples == 1 {
        let key = request_key(
            &engine_id,
            &spoken_text,
            prompt_text.as_deref(),
            &prompt_samples,
            prompt_sr,
            speed,
            num_steps,
            &params,
            &input_samples,
            input_sr,
        );
        Some(state.synth_cache.begin(&key))
    } else {
        None
    };

    // Opt-in background job: the client gets an id immediately and follows
    // the replayable event stream, so a refresh or reconnect no longer
    // loses a long generation. Without the header the response shape is
    // unchanged for existing clients.
    let wants_job = headers.get("x-laverock-job").and_then(|v| v.to_str().ok()) == Some("1");
    if wants_job {
        return start_job(
            &state,
            engine_id,
            engine_name,
            engine_kind,
            task,
            display_text,
            spoken_text,
            prompt_text,
            prompt_samples,
            prompt_sr,
            input_samples,
            input_sr,
            speed,
            num_steps,
            params,
            chain,
            chain_name,
            samples,
            segment_cache,
        );
    }

    // The desktop UI asks for a Server-Sent-Events stream so long Qwen
    // generations can report progress; other clients keep getting the WAV.
    let wants_stream = headers
        .get("x-laverock-stream")
        .and_then(|v| v.to_str().ok())
        == Some("1");
    // Audio streaming needs the SSE path and one take: multiple takes are
    // a variant gallery, and music has no sentence structure to stream.
    // Effects run on the finished clip (reverb tails, whole-clip
    // normalization), so a chain also turns streaming off.
    let stream_audio =
        wants_stream && stream_audio && samples == 1 && task == TaskKind::Tts && chain.is_empty();
    // The `samples` field only has meaning over the streaming/SSE path
    // (multiple WAV frames in one response). A blocking request keeps its
    // single `audio/wav` contract for OpenAI/curl-style callers, so the
    // extra takes are silently dropped here.
    let _ = samples;
    if !wants_stream {
        // Blocking inference off the async runtime.
        let request = SynthRequest {
            text: spoken_text.clone(),
            prompt_text: prompt_text.clone(),
            prompt_samples: prompt_samples.clone(),
            prompt_sr,
            speed,
            num_steps,
            params: params.clone(),
            input_samples: input_samples.clone(),
            input_sr,
            progress: None,
            audio: None,
            segment_cache: segment_cache.clone(),
            control: Default::default(),
        };
        let history_engine = engine_id.clone();
        let original =
            tokio::task::spawn_blocking(move || manager.synthesize(&history_engine, &request))
                .await
                .map_err(|e| ApiError {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    message: format!("engine task panicked: {e}"),
                })??;
        // A successful run (even one that never split) leaves nothing to
        // resume; drop pieces a previous interrupted attempt left behind.
        if let Some(cache) = &segment_cache {
            cache.complete();
        }
        let (wav, _, _) = encode_effect_take(
            history.as_ref(),
            &chain,
            chain_name.as_deref(),
            original,
            &engine_id,
            &engine_name,
            task,
            &engine_kind,
            history_route(&params).as_deref(),
            &display_text,
            None,
        )?;
        return Ok((
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "audio/wav".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"laverock.wav\"".to_string(),
                ),
            ],
            wav,
        )
            .into_response());
    }

    use axum::body::Bytes;
    use tokio::sync::mpsc;
    use tokio_stream::wrappers::ReceiverStream;

    let (tx, rx) = mpsc::channel::<std::result::Result<Bytes, std::io::Error>>(16);

    let history_text = display_text.clone();
    tokio::task::spawn_blocking(move || {
        let tx2 = tx.clone();
        let sink: laverock_core::ProgressSink = Arc::new(move |event| {
            let frame = match event {
                laverock_core::ProgressEvent::Stage(label) => sse_frame("stage", &label),
                laverock_core::ProgressEvent::Steps(n) => sse_frame("steps", &n.to_string()),
            };
            // Progress frames are lossy: never block the engine on a
            // disconnected or slow UI. The final WAV frame is allowed to
            // wait for buffer space (it errors immediately if closed).
            let _ = tx2.try_send(Ok(frame));
        });
        let mut params = params;
        let route = history_route(&params);
        // One shared group id ties all takes of this request together in
        // history, so the UI can show them as variants of a single try.
        let generation = history.new_generation_id();
        // Streamed take: each sentence is emitted as it finishes, then the
        // complete WAV so the result card and history still work.
        if stream_audio {
            let request = SynthRequest {
                text: spoken_text.clone(),
                prompt_text: prompt_text.clone(),
                prompt_samples: prompt_samples.clone(),
                prompt_sr,
                speed,
                num_steps,
                params: params.clone(),
                input_samples: input_samples.clone(),
                input_sr,
                progress: Some(sink.clone()),
                audio: None,
                segment_cache: segment_cache.clone(),
                control: Default::default(),
            };
            match stream_take(&manager, &engine_id, &request, &tx) {
                Ok(original) => match encode_effect_take(
                    history.as_ref(),
                    &chain,
                    chain_name.as_deref(),
                    original,
                    &engine_id,
                    &engine_name,
                    task,
                    &engine_kind,
                    route.as_deref(),
                    &history_text,
                    Some((generation, 0)),
                ) {
                    Ok((wav, _, channels)) => {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&wav);
                        let payload = serde_json::json!({ "i": 0, "n": 1, "wav": b64 });
                        let _ = tx.blocking_send(Ok(sse_frame("wav", &payload.to_string())));
                        let payload = serde_json::json!({ "count": 1, "channels": channels, "streamed": true });
                        let _ = tx.blocking_send(Ok(sse_frame("done", &payload.to_string())));
                    }
                    Err(e) => {
                        let _ = tx.blocking_send(Ok(error_frame(&e.to_string())));
                    }
                },
                Err(e) => {
                    let _ = tx.blocking_send(Ok(error_frame(&e.to_string())));
                }
            }
            return;
        }
        let mut produced = 0u32;
        let mut last_channels: Option<u16> = None;
        let mut failed = false;
        for index in 0..samples {
            // Deterministic engines expose a `seed` parameter; bump it so
            // each additional take actually differs. Engines that sample
            // internally already vary between runs without this.
            if index > 0 {
                if let Some(seed) = params.get("seed").and_then(|v| v.as_i64()) {
                    params.insert("seed".to_string(), serde_json::json!(seed + index as i64));
                }
            }
            let request = SynthRequest {
                text: spoken_text.clone(),
                prompt_text: prompt_text.clone(),
                prompt_samples: prompt_samples.clone(),
                prompt_sr,
                speed,
                num_steps,
                params: params.clone(),
                input_samples: input_samples.clone(),
                input_sr,
                progress: Some(sink.clone()),
                audio: None,
                segment_cache: segment_cache.clone(),
                control: Default::default(),
            };
            match manager.synthesize(&engine_id, &request) {
                Ok(original) => match encode_effect_take(
                    history.as_ref(),
                    &chain,
                    chain_name.as_deref(),
                    original,
                    &engine_id,
                    &engine_name,
                    task,
                    &engine_kind,
                    route.as_deref(),
                    &history_text,
                    Some((generation.clone(), index)),
                ) {
                    Ok((wav, _, channels)) => {
                        produced += 1;
                        last_channels = Some(channels);
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&wav);
                        // Envelope carries index/total so the UI lays out a
                        // variant gallery without an extra batch-end marker.
                        let payload = serde_json::json!({ "i": index, "n": samples, "wav": b64 });
                        let _ = tx.blocking_send(Ok(sse_frame("wav", &payload.to_string())));
                    }
                    Err(e) => {
                        failed = true;
                        let _ = tx.blocking_send(Ok(error_frame(&e.to_string())));
                        break;
                    }
                },
                Err(e) => {
                    failed = true;
                    let _ = tx.blocking_send(Ok(error_frame(&e.to_string())));
                    break;
                }
            }
        }
        if !failed {
            // A successful run (even one that never split) leaves nothing
            // to resume; drop pieces a previous attempt left behind.
            if let Some(cache) = &segment_cache {
                cache.complete();
            }
            let payload = serde_json::json!({
                "count": produced,
                "channels": last_channels.unwrap_or(1),
            });
            let _ = tx.blocking_send(Ok(sse_frame("done", &payload.to_string())));
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .map_err(|e| ApiError {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: e.to_string(),
        })
}

/// Voice conversion: a source clip plus a target voice from the library
/// (or an uploaded reference), run through a `vc` engine.
///
/// Returns the WAV directly, or a background job when the client sends
/// `x-laverock-job: 1` (the UI's path, so progress survives a reload).
async fn convert(
    Path(engine_id): Path<String>,
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let mut audio_bytes: Option<Vec<u8>> = None;
    let mut source_name: Option<String> = None;
    let mut prompt_bytes: Option<Vec<u8>> = None;
    let mut profile_id: Option<String> = None;
    let mut raw_params: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("malformed multipart: {e}")))?
    {
        let name = field.name().map(str::to_string);
        match name.as_deref() {
            Some("audio") => {
                source_name = field.file_name().map(str::to_string);
                audio_bytes = Some(
                    field
                        .bytes()
                        .await
                        .map(|v| v.to_vec())
                        .map_err(|e| ApiError::bad_request(format!("bad audio upload: {e}")))?,
                );
            }
            Some("prompt") => {
                prompt_bytes =
                    Some(
                        field.bytes().await.map(|v| v.to_vec()).map_err(|e| {
                            ApiError::bad_request(format!("bad prompt upload: {e}"))
                        })?,
                    );
            }
            Some("profile_id") => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad profile_id: {e}")))?;
                if !raw.trim().is_empty() {
                    profile_id = Some(raw.trim().to_string());
                }
            }
            // The target transcript is not part of a VC request; accept
            // and ignore it so a client can reuse the synthesis form.
            Some("prompt_text") => {
                let _ = field.text().await;
            }
            Some(other) => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("bad {other} field: {e}")))?;
                raw_params.insert(other.to_string(), raw);
            }
            None => {}
        }
    }

    let audio_bytes = audio_bytes
        .filter(|b| !b.is_empty())
        .ok_or_else(|| ApiError::bad_request("missing required field: audio"))?;
    let (input_samples, input_sr) = decode_wav(&audio_bytes)?;
    if input_samples.is_empty() {
        return Err(ApiError::bad_request("the source audio is empty"));
    }

    // A saved voice takes precedence over an ad-hoc reference, exactly as
    // on the synthesis endpoint.
    let (prompt_samples, prompt_sr) = if let Some(id) = profile_id {
        let limit = state
            .manager
            .reference_limit_secs(&engine_id)
            .unwrap_or(15.0);
        let combined = state.profiles.reference(&id, limit)?;
        decode_wav(&combined.wav)?
    } else {
        match prompt_bytes.filter(|b| !b.is_empty()) {
            Some(bytes) => {
                let (samples, rate) = decode_wav(&bytes)?;
                let trimmed = trim_silence(&samples, rate.max(1) as u32, 0.10);
                if trimmed.is_empty() {
                    return Err(CoreError::UserError(laverock_core::i18n::Message::new(
                        laverock_core::i18n::Key::ReferenceSilent,
                    ))
                    .into());
                }
                (trimmed.into_owned(), rate)
            }
            None => (Vec::new(), 0),
        }
    };

    let param_specs = state.manager.parameters(&engine_id)?;
    let params = crate::params::resolve(&param_specs, &raw_params)?;

    let info = state.manager.list().into_iter().find(|e| e.id == engine_id);
    let engine_name = info
        .as_ref()
        .map(|e| e.name.clone())
        .unwrap_or_else(|| engine_id.clone());
    let engine_kind = info
        .as_ref()
        .map(|e| e.kind.clone())
        .unwrap_or_else(|| "audio_cpp".to_string());
    let history_text = source_name.clone().unwrap_or_default();
    // Keep the source as mono WAV so the history card can play it next to
    // the converted take. `decode_wav` already downmixed it.
    let source_wav = encode_wav_channels(&input_samples, input_sr, 1).ok();

    let wants_job = headers.get("x-laverock-job").and_then(|v| v.to_str().ok()) == Some("1");
    if wants_job {
        return start_convert_job(
            &state,
            engine_id,
            engine_name,
            engine_kind,
            history_text,
            ConvertRequest {
                input_samples,
                input_sr,
                prompt_samples,
                prompt_sr,
                params,
                progress: None,
            },
        );
    }

    let manager = state.manager.clone();
    let id = engine_id.clone();
    let request = ConvertRequest {
        input_samples,
        input_sr,
        prompt_samples,
        prompt_sr,
        params,
        progress: None,
    };
    let Audio {
        samples,
        sample_rate,
        channels,
    } = tokio::task::spawn_blocking(move || manager.convert(&id, &request))
        .await
        .map_err(|e| ApiError {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: format!("engine task panicked: {e}"),
        })??;
    let wav = encode_wav_channels(&samples, sample_rate, channels)?;
    match state.history.add_typed(
        &engine_id,
        &engine_name,
        TaskKind::Vc,
        &engine_kind,
        None,
        &history_text,
        &wav,
        sample_rate,
        channels,
        None,
    ) {
        Ok(meta) => {
            if let Some(source) = &source_wav {
                if let Err(e) = state
                    .history
                    .attach_input(&meta.id, source, source_name.as_deref())
                {
                    tracing::warn!("history source attach failed: {e}");
                }
            }
        }
        Err(e) => tracing::warn!("history add failed: {e}"),
    }
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "audio/wav".to_string()),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"converted.wav\"".to_string(),
            ),
        ],
        wav,
    )
        .into_response())
}

/// Run a voice conversion as a background job. The result is recorded in
/// history and exposed both as an `audio` event and a job artifact.
fn start_convert_job(
    state: &AppState,
    engine_id: String,
    engine_name: String,
    engine_kind: String,
    history_text: String,
    request: ConvertRequest,
) -> Result<Response, ApiError> {
    use laverock_core::ProgressEvent;

    let job = state.jobs.create("convert")?;
    let manager = state.manager.clone();
    let history = state.history.clone();
    let worker = job.clone();
    let supervisor = job.clone();

    let handle = tokio::task::spawn_blocking(move || {
        worker.start();
        if worker.is_cancelled() {
            worker.finish_cancelled(0);
            return;
        }
        let sink_job = worker.clone();
        let sink: laverock_core::ProgressSink = Arc::new(move |event| {
            if let ProgressEvent::Stage(label) = event {
                sink_job.emit("stage", serde_json::json!({ "message": label }));
            }
        });
        let source_wav = encode_wav_channels(&request.input_samples, request.input_sr, 1).ok();
        let request = ConvertRequest {
            progress: Some(sink),
            ..request
        };
        let audio = match manager.convert(&engine_id, &request) {
            Ok(audio) => audio,
            Err(e) => {
                worker.fail(&e.to_string());
                return;
            }
        };
        let Audio {
            samples,
            sample_rate,
            channels,
        } = audio;
        let wav = match encode_wav_channels(&samples, sample_rate, channels) {
            Ok(wav) => wav,
            Err(e) => {
                worker.fail(&e.to_string());
                return;
            }
        };
        match history.add_typed(
            &engine_id,
            &engine_name,
            TaskKind::Vc,
            &engine_kind,
            None,
            &history_text,
            &wav,
            sample_rate,
            channels,
            None,
        ) {
            Ok(meta) => {
                if let Some(source) = &source_wav {
                    if let Err(e) = history.attach_input(&meta.id, source, Some(&history_text)) {
                        tracing::warn!("history source attach failed: {e}");
                    }
                }
            }
            Err(e) => tracing::warn!("history add failed: {e}"),
        }

        let name = "converted.wav";
        let url = match worker.artifact(name, &wav) {
            Ok(view) => view.url,
            Err(e) => {
                worker.log(&format!("artifact {name}: {e}"));
                format!("/api/jobs/{}/files/{name}", worker.id())
            }
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(&wav);
        worker.emit(
            "audio",
            serde_json::json!({
                "i": 0,
                "n": 1,
                "sr": sample_rate,
                "ch": channels,
                "wav": b64,
                "url": url,
            }),
        );
        if worker.is_cancelled() {
            worker.finish_cancelled(1);
        } else {
            worker.finish(1);
        }
    });

    tokio::spawn(async move {
        if let Err(e) = handle.await {
            supervisor.fail(&format!("conversion task failed: {e}"));
        }
    });

    Ok((
        StatusCode::ACCEPTED,
        axum::Json(serde_json::json!({ "job_id": job.id() })),
    )
        .into_response())
}

/// Start a synthesis run as a background job and return its id.
///
/// Mirrors the SSE loop: each take is recorded in history, written as a
/// downloadable artifact (so a reconnecting client can recover finished
/// takes) and pushed as an `audio` event for live listeners.
#[allow(clippy::too_many_arguments)]
fn start_job(
    state: &AppState,
    engine_id: String,
    engine_name: String,
    engine_kind: String,
    task: TaskKind,
    text: String,
    spoken_text: String,
    prompt_text: Option<String>,
    prompt_samples: Vec<f32>,
    prompt_sr: i32,
    input_samples: Vec<f32>,
    input_sr: i32,
    speed: f32,
    num_steps: i32,
    params: std::collections::BTreeMap<String, serde_json::Value>,
    chain: EffectChain,
    chain_name: Option<String>,
    samples: u32,
    segment_cache: Option<Arc<dyn SegmentCache>>,
) -> Result<Response, ApiError> {
    use laverock_core::ProgressEvent;

    let job = state.jobs.create("synthesize")?;
    let manager = state.manager.clone();
    let history = state.history.clone();
    let worker = job.clone();
    let supervisor = job.clone();

    let handle = tokio::task::spawn_blocking(move || {
        worker.start();
        let generation = history.new_generation_id();
        let mut params = params;
        let route = history_route(&params);
        let mut produced = 0u32;
        let mut cancelled = false;

        for index in 0..samples {
            // Cancellation is polled between takes: the engine call itself
            // is blocking, so a running take finishes before the job stops.
            if worker.is_cancelled() {
                cancelled = true;
                break;
            }
            if index > 0 {
                if let Some(seed) = params.get("seed").and_then(|v| v.as_i64()) {
                    params.insert("seed".to_string(), serde_json::json!(seed + index as i64));
                }
            }
            if samples > 1 {
                worker.set_progress(
                    index as f32 / samples as f32,
                    Some(&format!("take {}/{}", index + 1, samples)),
                );
            }

            let sink_job = worker.clone();
            let sink: laverock_core::ProgressSink = Arc::new(move |event| match event {
                ProgressEvent::Stage(label) => {
                    sink_job.emit("stage", serde_json::json!({ "message": label }));
                }
                // Codec step counts have no known total here; #119 turns
                // them into real progress once engines report it.
                ProgressEvent::Steps(_) => {}
            });
            // The engine polls this while its subprocess runs, so a cancel
            // stops a stuck runtime instead of waiting for the take.
            let cancel_job = worker.clone();
            let control = laverock_core::RunControl {
                cancel: Some(Arc::new(move || cancel_job.is_cancelled())),
                ..Default::default()
            };
            let request = SynthRequest {
                text: spoken_text.clone(),
                prompt_text: prompt_text.clone(),
                prompt_samples: prompt_samples.clone(),
                prompt_sr,
                speed,
                num_steps,
                params: params.clone(),
                input_samples: input_samples.clone(),
                input_sr,
                progress: Some(sink),
                audio: None,
                segment_cache: segment_cache.clone(),
                control,
            };

            let audio = match manager.synthesize(&engine_id, &request) {
                Ok(audio) => audio,
                Err(e) => {
                    worker.fail(&e.to_string());
                    return;
                }
            };
            let (wav, sample_rate, channels) = match encode_effect_take(
                history.as_ref(),
                &chain,
                chain_name.as_deref(),
                audio,
                &engine_id,
                &engine_name,
                task,
                &engine_kind,
                route.as_deref(),
                &text,
                Some((generation.clone(), index)),
            ) {
                Ok(take) => take,
                Err(e) => {
                    worker.fail(&e.to_string());
                    return;
                }
            };

            let name = format!("take-{index}.wav");
            let url = match worker.artifact(&name, &wav) {
                Ok(view) => view.url,
                Err(e) => {
                    worker.log(&format!("artifact {name}: {e}"));
                    format!("/api/jobs/{}/files/{name}", worker.id())
                }
            };
            produced += 1;
            let b64 = base64::engine::general_purpose::STANDARD.encode(&wav);
            worker.emit(
                "audio",
                serde_json::json!({
                    "i": index,
                    "n": samples,
                    "sr": sample_rate,
                    "ch": channels,
                    "wav": b64,
                    "url": url,
                }),
            );
        }

        if cancelled || worker.is_cancelled() {
            worker.finish_cancelled(produced);
        } else {
            // A successful run leaves nothing to resume; a cancelled one
            // keeps its pieces for the next attempt.
            if let Some(cache) = &segment_cache {
                cache.complete();
            }
            worker.finish(produced);
        }
    });

    // A panic inside the engine must not leave the job "running" forever.
    tokio::spawn(async move {
        if let Err(e) = handle.await {
            supervisor.fail(&format!("synthesis task failed: {e}"));
        }
    });

    Ok((
        StatusCode::ACCEPTED,
        axum::Json(serde_json::json!({ "job_id": job.id() })),
    )
        .into_response())
}

/// Sentence budget for server-side streaming splits. Engines that declare a
/// `LongTextPolicy` split themselves; this matches the range those policies
/// use (80–120 characters).
const STREAM_CHUNK_CHARS: usize = 100;
/// Silence between streamed pieces, so the joined file does not run
/// sentences together.
const STREAM_PAUSE_MS: u32 = 120;

/// Stream one take: emit each synthesized piece as an `audio` event and
/// return the complete audio for history and the final `wav` frame.
fn stream_take(
    manager: &EngineManager,
    engine_id: &str,
    request: &SynthRequest,
    tx: &tokio::sync::mpsc::Sender<std::result::Result<Bytes, std::io::Error>>,
) -> Result<Audio, CoreError> {
    use std::sync::atomic::{AtomicU32, Ordering};

    if manager.long_text_policy(engine_id).is_some() {
        // The engine's own splitter drives the sink, including the pause
        // between pieces.
        let frames = AtomicU32::new(0);
        let sink_tx = tx.clone();
        let sink: AudioSink = Arc::new(move |audio| {
            let index = frames.fetch_add(1, Ordering::SeqCst);
            send_audio_frame(&sink_tx, index, &audio)
        });
        let mut request = request.clone();
        request.audio = Some(sink);
        return manager.synthesize(engine_id, &request);
    }

    // No policy: split here so the first sentence can play while the rest
    // is still being generated.
    let pieces = laverock_core::segment::split(&request.text, STREAM_CHUNK_CHARS);
    if pieces.len() < 2 {
        let audio = manager.synthesize(engine_id, request)?;
        if let Some(cache) = request.segment_cache.as_deref() {
            cache.complete();
        }
        send_audio_frame(tx, 0, &audio);
        return Ok(audio);
    }

    let cache = request.segment_cache.as_deref();
    let total = pieces.len();
    let mut resumed = 0usize;
    let mut merged: Option<Audio> = None;
    for (index, piece) in pieces.iter().enumerate() {
        let cached = cache.and_then(|cache| cache.get(index));
        let audio = match cached {
            Some(audio) => {
                resumed += 1;
                audio
            }
            None => {
                if let Some(progress) = &request.progress {
                    progress(laverock_core::ProgressEvent::Stage(segment_stage(
                        index, total, resumed,
                    )));
                }
                let mut piece_request = request.clone();
                piece_request.text = piece.clone();
                piece_request.audio = None;
                piece_request.segment_cache = None;
                let audio = manager.synthesize(engine_id, &piece_request)?;
                // Persist before streaming, so a dropped connection keeps
                // the piece that just finished.
                if let Some(cache) = cache {
                    cache.put(index, &audio);
                }
                audio
            }
        };
        let audio = if index > 0 {
            laverock_core::segment::with_leading_pause(audio, STREAM_PAUSE_MS)
        } else {
            audio
        };
        if !send_audio_frame(tx, index as u32, &audio) {
            return Err(CoreError::Synth("audio stream closed".into()));
        }
        match &mut merged {
            None => merged = Some(audio),
            Some(merged) => {
                if merged.sample_rate != audio.sample_rate {
                    return Err(CoreError::Synth(format!(
                        "engine returned mixed sample rates ({} Hz then {} Hz)",
                        merged.sample_rate, audio.sample_rate
                    )));
                }
                merged.samples.extend_from_slice(&audio.samples);
            }
        }
    }
    // Every piece was already on disk; there is no fresh synthesis stage to
    // carry the count, so report the resume on its own.
    if resumed == total {
        report_resume(request, resumed, total);
    }
    if let Some(cache) = cache {
        cache.complete();
    }
    merged.ok_or_else(|| CoreError::Synth("streaming split produced no segments".into()))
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
fn report_resume(request: &SynthRequest, resumed: usize, total: usize) {
    if let Some(progress) = &request.progress {
        progress(laverock_core::ProgressEvent::Stage(format!(
            "Resuming: {resumed}/{total} segments already done"
        )));
    }
}

/// Encode one piece and push it as an `audio` event. Returns false when the
/// client is gone, which stops the engine before it generates more.
fn send_audio_frame(
    tx: &tokio::sync::mpsc::Sender<std::result::Result<Bytes, std::io::Error>>,
    index: u32,
    audio: &Audio,
) -> bool {
    let wav = match encode_wav_channels(&audio.samples, audio.sample_rate, audio.channels) {
        Ok(wav) => wav,
        Err(e) => {
            tracing::warn!("streaming encode failed: {e}");
            return true;
        }
    };
    let b64 = base64::engine::general_purpose::STANDARD.encode(&wav);
    let payload = serde_json::json!({
        "i": index,
        "sr": audio.sample_rate,
        "ch": audio.channels,
        "wav": b64,
    });
    tx.blocking_send(Ok(sse_frame("audio", &payload.to_string())))
        .is_ok()
}

/// Resolve the post-processing chain for one synthesis request.
///
/// Precedence: an inline chain on the request, then an explicit preset id,
/// then the saved voice's default preset. A voice that points at a deleted
/// preset degrades to no chain instead of failing the synthesis.
fn resolve_effect_chain(
    state: &AppState,
    inline: Option<&str>,
    preset_id: Option<&str>,
    profile_preset_id: Option<&str>,
) -> Result<(EffectChain, Option<String>), ApiError> {
    if let Some(raw) = inline.map(str::trim).filter(|raw| !raw.is_empty()) {
        let chain: EffectChain = serde_json::from_str(raw)
            .map_err(|e| ApiError::bad_request(format!("bad effects chain: {e}")))?;
        chain.validate()?;
        return Ok((chain, None));
    }
    if let Some(id) = preset_id {
        let preset = state.presets.get(id)?;
        return Ok((preset.chain, Some(preset.name)));
    }
    if let Some(id) = profile_preset_id {
        match state.presets.get(id) {
            Ok(preset) => return Ok((preset.chain, Some(preset.name))),
            Err(e) => tracing::warn!("voice effect preset {id}: {e}"),
        }
    }
    Ok((EffectChain::default(), None))
}

/// Encode one synthesized take, apply the effect chain and record both
/// versions in history.
///
/// The returned WAV is what the client gets: the processed rendering when
/// a chain is active, otherwise the untouched synthesis. History always
/// keeps the original as `audio.wav`, with the processed version stored
/// alongside it so the UI can offer a revert.
#[allow(clippy::too_many_arguments)]
fn encode_effect_take(
    history: &crate::history::HistoryStore,
    chain: &EffectChain,
    chain_name: Option<&str>,
    original: Audio,
    engine_id: &str,
    engine_name: &str,
    task: TaskKind,
    engine_kind: &str,
    route: Option<&str>,
    text: &str,
    batch: Option<(String, u32)>,
) -> Result<(Vec<u8>, i32, u16), CoreError> {
    let Audio {
        samples,
        sample_rate,
        channels,
    } = original;
    let original_wav = encode_wav_channels(&samples, sample_rate, channels)?;
    let processed = if chain.is_empty() {
        None
    } else {
        let audio = Audio {
            samples,
            sample_rate,
            channels,
        };
        Some(chain.apply(&audio)?)
    };
    let (out_wav, out_sr, out_ch) = match &processed {
        Some(audio) => (
            encode_wav_channels(&audio.samples, audio.sample_rate, audio.channels)?,
            audio.sample_rate,
            audio.channels,
        ),
        None => (original_wav.clone(), sample_rate, channels),
    };
    // Best-effort: a prune failure must not drop the audio the client
    // just generated.
    match history.add_typed(
        engine_id,
        engine_name,
        task,
        engine_kind,
        route,
        text,
        &original_wav,
        sample_rate,
        channels,
        batch,
    ) {
        Ok(meta) => {
            if let Some(audio) = &processed {
                let processed_wav =
                    encode_wav_channels(&audio.samples, audio.sample_rate, audio.channels)?;
                if let Err(e) =
                    history.attach_processed(&meta.id, &processed_wav, chain, chain_name)
                {
                    tracing::warn!("history processed attach failed: {e}");
                }
            }
        }
        Err(e) => tracing::warn!("history add failed: {e}"),
    }
    Ok((out_wav, out_sr, out_ch))
}

/// The music route to record in history: ACE-Step's `task_route`, or the
/// Stable Audio source mode when it conditions on an uploaded song.
/// Speech requests carry neither parameter and record `None`.
fn history_route(params: &std::collections::BTreeMap<String, serde_json::Value>) -> Option<String> {
    if let Some(route) = params.get("task_route").and_then(|v| v.as_str()) {
        return Some(route.to_string());
    }
    match params.get("audio_input_kind").and_then(|v| v.as_str()) {
        Some(kind) if kind != "none" => Some(kind.to_string()),
        _ => None,
    }
}
