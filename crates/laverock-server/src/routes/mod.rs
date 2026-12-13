//! HTTP surface, one module per feature.
//!
//! `main` owns process startup and the engine/data stores; this module owns
//! the state every handler shares, the auth and language middleware, and the
//! router that merges the feature modules. Adding a feature means adding a
//! module with a `router()` and one `merge` line below.

pub(crate) mod audio;
pub(crate) mod audiobooks;
pub(crate) mod captures;
pub(crate) mod core;
pub(crate) mod effects;
pub(crate) mod history;
pub(crate) mod jobs;
pub(crate) mod models;
pub(crate) mod openai;
pub(crate) mod profiles;
pub(crate) mod projects;
pub(crate) mod session;
pub(crate) mod settings;
pub(crate) mod synth;
pub(crate) mod system;

use axum::{
    body::{Body, Bytes},
    extract::{ConnectInfo, State},
    http::{header, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    Router,
};
use laverock_core::{CoreError, EngineManager};
use std::{net::SocketAddr, sync::Arc};
use tracing::error;

use crate::{
    audiobooks::AudiobookStore,
    history::HistoryStore,
    jobs::JobStore,
    models::ModelService,
    presets::PresetStore,
    profiles::ProfileStore,
    projects::ProjectStore,
    remote::{LanCmd, RemoteState},
    settings::SettingsStore,
};

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) manager: Arc<EngineManager>,
    pub(crate) profiles: Arc<ProfileStore>,
    pub(crate) presets: Arc<PresetStore>,
    pub(crate) projects: Arc<ProjectStore>,
    pub(crate) audiobooks: Arc<AudiobookStore>,
    pub(crate) history: Arc<HistoryStore>,
    pub(crate) remote: Arc<RemoteState>,
    pub(crate) settings: Arc<SettingsStore>,
    /// Launcher defaults for the storage paths, used when the settings
    /// leave the workspace/models directories empty.
    pub(crate) launcher_models: Vec<std::path::PathBuf>,
    pub(crate) launcher_tools: Option<std::path::PathBuf>,
    pub(crate) models: Arc<ModelService>,
    pub(crate) transcriber: Arc<laverock_core::Transcriber>,
    pub(crate) jobs: Arc<JobStore>,
    pub(crate) synth_cache: Arc<crate::synth_cache::SegmentCacheStore>,
    pub(crate) lan: tokio::sync::mpsc::Sender<LanCmd>,
    pub(crate) port: u16,
}

impl AppState {
    /// Re-resolve the storage paths from the saved settings and swap them
    /// into the engine registry, the transcriber and the model service, so
    /// editing the workspace/models directory applies without a restart.
    /// Changing the roots releases loaded engines first, since their
    /// manifests may live under the old ones.
    pub(crate) fn apply_storage_settings(&self) -> Result<(), ApiError> {
        let (models, tools) = self
            .settings
            .get()
            .storage_paths(&self.launcher_models, self.launcher_tools.as_deref());
        self.manager.set_roots(models.clone())?;
        self.transcriber.set_roots(models.clone());
        self.models.set_roots(models, tools);
        Ok(())
    }
}

tokio::task_local! {
    /// UI language of the request being served (see `lang_middleware`).
    static REQUEST_LANG: laverock_core::i18n::Lang;
}

/// Language of the current request; English outside one.
pub(crate) fn request_lang() -> laverock_core::i18n::Lang {
    REQUEST_LANG
        .try_with(|lang| *lang)
        .unwrap_or(laverock_core::i18n::Lang::En)
}

/// Rendered subtitle file download (SRT or WebVTT).
pub(crate) fn subtitle_response(
    segments: &[laverock_core::TranscriptSegment],
    format: crate::subtitles::Format,
    stem: &str,
) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, format.content_type().to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{stem}.{}\"", format.extension()),
            ),
        ],
        format.render(segments),
    )
        .into_response()
}

/// One framed Server-Sent Event.
pub(crate) fn sse_frame(event: &str, data: &str) -> Bytes {
    Bytes::from(format!("event: {event}\ndata: {data}\n\n"))
}

pub(crate) fn error_frame(message: &str) -> Bytes {
    sse_frame(
        "error",
        &serde_json::json!({ "message": message }).to_string(),
    )
}

/// Make the request's language available to handlers and error mapping.
async fn lang_middleware(req: Request<Body>, next: Next) -> Response {
    let lang = req
        .headers()
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        .map(|v| laverock_core::i18n::Lang::from_accept_language(Some(v)))
        // An explicit ?lang= wins (the SPA sends it).
        .or_else(|| {
            req.uri().query().and_then(|q| {
                q.split('&')
                    .find_map(|pair| pair.strip_prefix("lang="))
                    .map(laverock_core::i18n::Lang::parse)
            })
        })
        .unwrap_or_default();
    REQUEST_LANG.scope(lang, next.run(req)).await
}

/// Error type mapping core errors to HTTP.
#[derive(Debug)]
pub(crate) struct ApiError {
    pub(crate) status: StatusCode,
    pub(crate) message: String,
}

impl ApiError {
    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    pub(crate) fn forbidden() -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: laverock_core::i18n::Message::new(laverock_core::i18n::Key::LoopbackOnly)
                .render(request_lang()),
        }
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }

    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }

    pub(crate) fn bad_gateway(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            message: message.into(),
        }
    }
}

/// Map a failed multipart read. A request that exceeded the route's
/// `DefaultBodyLimit` gets the same "file too large" message as the
/// store's own size check, instead of a misleading parse error.
pub(crate) fn multipart_error(
    label: &str,
    e: axum::extract::multipart::MultipartError,
) -> ApiError {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return ApiError {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            message: laverock_core::i18n::Message::new(laverock_core::i18n::Key::ReferenceTooLarge)
                .render(request_lang()),
        };
    }
    ApiError::bad_request(format!("{label}: {e}"))
}

impl From<std::io::Error> for ApiError {
    fn from(err: std::io::Error) -> Self {
        error!(error = %err, "io error");
        Self::internal(err.to_string())
    }
}

impl From<CoreError> for ApiError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::NotFound(id) => Self {
                status: StatusCode::NOT_FOUND,
                message: format!("not found: {id}"),
            },
            CoreError::Wav(msg) => Self {
                status: StatusCode::BAD_REQUEST,
                message: msg,
            },
            CoreError::BadRequest(msg) => Self {
                status: StatusCode::BAD_REQUEST,
                message: msg,
            },
            CoreError::UserError(message) => Self {
                status: StatusCode::BAD_REQUEST,
                message: message.render(request_lang()),
            },
            other => {
                error!(error = %other, "request failed");
                Self {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    message: other.to_string(),
                }
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            axum::Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

/// Paths a browser may reach before pairing: the SPA itself and the
/// endpoints needed to pair.
fn is_public_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/api/session" | "/api/pair/claim" | "/favicon.ico"
    )
}

pub(crate) fn token_from_headers(headers: &axum::http::HeaderMap) -> Option<String> {
    if let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        return Some(token.trim().to_string());
    }
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|part| {
        part.trim()
            .strip_prefix("laverock_device=")
            .map(|v| v.trim().to_string())
    })
}

/// Whether `host` is a name a local browser may use for this server.
///
/// A malicious page that rebinds its own domain to 127.0.0.1 still sends
/// that domain in `Host`, so only loopback literals and `localhost` pass.
/// A missing port is accepted (the desktop's HTTP/1.0 health probe sends
/// `Host: localhost`); when present it must be this server's port.
fn is_trusted_host(host: &str, port: u16) -> bool {
    let Some((name, host_port)) = split_authority(host) else {
        return false;
    };
    if host_port.is_some_and(|host_port| host_port != port) {
        return false;
    }
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Split `host[:port]`, accepting a bracketed IPv6 literal.
fn split_authority(authority: &str) -> Option<(&str, Option<u16>)> {
    let authority = authority.trim();
    if authority.is_empty() {
        return None;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let (name, tail) = rest.split_once(']')?;
        let port = match tail {
            "" => None,
            tail => Some(tail.strip_prefix(':')?.parse().ok()?),
        };
        return Some((name, port));
    }
    match authority.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') => Some((name, Some(port.parse().ok()?))),
        // A bare IPv6 address (not valid in `Host`, tolerated from CLIs).
        _ => Some((authority, None)),
    }
}

/// Whether a browser `Origin` names the same authority as `Host`.
fn is_same_origin(origin: &str, host: &str) -> bool {
    let Some((_, authority)) = origin.split_once("://") else {
        return false; // `null` and other opaque origins
    };
    match (split_authority(authority), split_authority(host)) {
        (Some((origin_name, origin_port)), Some((host_name, host_port))) => {
            origin_name.eq_ignore_ascii_case(host_name) && origin_port == host_port
        }
        _ => false,
    }
}

fn untrusted_origin() -> Response {
    (
        StatusCode::FORBIDDEN,
        axum::Json(
            serde_json::json!({ "error": laverock_core::i18n::Message::new(
                laverock_core::i18n::Key::UntrustedOrigin,
            ).render(request_lang()) }),
        ),
    )
        .into_response()
}

/// Loopback is trusted; LAN requests need a paired device token, either
/// as `Authorization: Bearer …` or as the pairing cookie (needed for
/// `<audio src>` and EventSource, which cannot set headers).
///
/// Loopback trust alone is not enough: any page in a local browser can
/// reach 127.0.0.1, and a DNS-rebinding page can read the responses. So a
/// loopback request must carry a loopback `Host`, and a state-changing
/// request with an `Origin` must come from the same authority.
async fn auth_middleware(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok());

    // Browsers attach Origin to state-changing requests. A local CLI sends
    // none and stays compatible.
    if !matches!(
        *req.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    ) {
        if let Some(origin) = req.headers().get(header::ORIGIN) {
            let same_origin = origin
                .to_str()
                .ok()
                .zip(host)
                .is_some_and(|(origin, host)| is_same_origin(origin, host));
            if !same_origin {
                return untrusted_origin();
            }
        }
    }

    if peer.ip().is_loopback() && !host.is_some_and(|host| is_trusted_host(host, state.port)) {
        return untrusted_origin();
    }

    if peer.ip().is_loopback() || is_public_path(req.uri().path()) {
        return next.run(req).await;
    }

    let authorized = token_from_headers(req.headers())
        .and_then(|token| state.remote.authorize(&token))
        .is_some();

    if authorized {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            axum::Json(
                serde_json::json!({ "error": laverock_core::i18n::Message::new(
                laverock_core::i18n::Key::DeviceUnpaired,
            ).render(request_lang()) }),
            ),
        )
            .into_response()
    }
}

pub(crate) fn is_loopback(peer: &SocketAddr) -> bool {
    peer.ip().is_loopback()
}

/// Every feature router, wrapped in the shared middleware layers.
pub(crate) fn router(state: AppState) -> Router {
    Router::new()
        .merge(core::router())
        .merge(effects::router())
        .merge(synth::router())
        .merge(profiles::router())
        .merge(captures::router())
        .merge(projects::router())
        .merge(audiobooks::router())
        .merge(history::router())
        .merge(audio::router())
        .merge(session::router())
        .merge(settings::router())
        .merge(models::router())
        .merge(openai::router())
        .merge(jobs::router())
        .merge(system::router())
        .merge(crate::tools::router())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        // Outermost: every handler and error mapping sees the request language.
        .layer(middleware::from_fn(lang_middleware))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::{is_same_origin, is_trusted_host};

    #[test]
    fn only_loopback_hosts_are_trusted() {
        assert!(is_trusted_host("127.0.0.1:8787", 8787));
        assert!(is_trusted_host("localhost:8787", 8787));
        assert!(is_trusted_host("LOCALHOST:8787", 8787));
        assert!(is_trusted_host("[::1]:8787", 8787));
        // The desktop health probe uses HTTP/1.0 with no port.
        assert!(is_trusted_host("localhost", 8787));

        assert!(!is_trusted_host("evil.example:8787", 8787));
        assert!(!is_trusted_host("127.0.0.1.evil.example:8787", 8787));
        assert!(!is_trusted_host("127.0.0.1:9999", 8787));
        assert!(!is_trusted_host("0.0.0.0:8787", 8787));
        assert!(!is_trusted_host("", 8787));
    }

    #[test]
    fn state_changing_requests_must_match_the_page_origin() {
        assert!(is_same_origin("http://127.0.0.1:8787", "127.0.0.1:8787"));
        assert!(is_same_origin(
            "https://192.168.1.5:8787",
            "192.168.1.5:8787"
        ));
        assert!(is_same_origin("http://[::1]:8787", "[::1]:8787"));
        assert!(is_same_origin("http://localhost:8787", "localhost:8787"));

        assert!(!is_same_origin(
            "http://evil.example:8787",
            "127.0.0.1:8787"
        ));
        assert!(!is_same_origin("null", "127.0.0.1:8787"));
        assert!(!is_same_origin("http://127.0.0.1:9999", "127.0.0.1:8787"));
        assert!(!is_same_origin("http://127.0.0.1:8787", "127.0.0.1"));
    }
}
