//! Model catalog: list, install, delete and reload manifests.

use axum::{
    extract::{ConnectInfo, Path, Query, State},
    routing::{delete, get, post},
    Json, Router,
};
use std::net::SocketAddr;

use super::{is_loopback, ApiError, AppState};
use crate::models;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/models", get(list_models))
        .route("/api/models/reload", post(reload_models))
        .route("/api/models/{id}/install", post(install_model))
        .route("/api/models/{id}/cancel", post(cancel_model))
        .route("/api/models/{id}/verify", post(verify_model))
        .route("/api/models/{id}", delete(delete_model))
}

#[derive(serde::Deserialize)]
struct LangQuery {
    #[serde(default)]
    lang: String,
}

async fn list_models(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<LangQuery>,
) -> Result<Json<models::ModelList>, ApiError> {
    if !is_loopback(&peer) {
        return Err(ApiError::forbidden());
    }
    let lang = if query.lang == "en" { "en" } else { "zh" };
    Ok(Json(state.models.list(lang)))
}

#[derive(serde::Deserialize, Default)]
struct InstallRequest {
    /// Re-run the installer over a healthy copy (update or repair).
    #[serde(default)]
    force: bool,
}

async fn install_model(
    Path(id): Path<String>,
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Option<Json<InstallRequest>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !is_loopback(&peer) {
        return Err(ApiError::forbidden());
    }
    let force = body.is_some_and(|Json(body)| body.force);
    state.models.install(&id, force)?;
    Ok(Json(
        serde_json::json!({ "started": true, "id": id, "force": force }),
    ))
}

async fn verify_model(
    Path(id): Path<String>,
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Result<Json<models::VerifyReport>, ApiError> {
    if !is_loopback(&peer) {
        return Err(ApiError::forbidden());
    }
    Ok(Json(state.models.verify(&id)?))
}

async fn cancel_model(
    Path(id): Path<String>,
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !is_loopback(&peer) {
        return Err(ApiError::forbidden());
    }
    let cancelled = state.models.cancel(&id)?;
    Ok(Json(
        serde_json::json!({ "cancelled": cancelled, "id": id }),
    ))
}

async fn delete_model(
    Path(id): Path<String>,
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !is_loopback(&peer) {
        return Err(ApiError::forbidden());
    }
    state.models.remove(&id)?;
    Ok(Json(serde_json::json!({ "deleted": true, "id": id })))
}

async fn reload_models(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !is_loopback(&peer) {
        return Err(ApiError::forbidden());
    }
    let engines = state.models.reload()?;
    // Engine prompt limits can change with the manifests.
    state.profiles.clear_reference_cache();
    Ok(Json(serde_json::json!({ "engines": engines })))
}
