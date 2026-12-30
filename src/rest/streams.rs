use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, HOST, HeaderMap};
use axum::response::{IntoResponse, Response};
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;

use crate::plugins::media_stream::StreamError;
use crate::rest::ApiJson;
use crate::server::AppState;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateStreamRequest {
    #[serde(default)]
    encoded_track: Option<String>,
    #[serde(default)]
    identifier: Option<String>,
    #[serde(default)]
    public_base: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AudioQuery {
    #[serde(default)]
    token: Option<String>,
}

fn error_response(err: StreamError) -> Response {
    let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, axum::Json(json!({ "error": err.message }))).into_response()
}

fn derived_public_base(headers: &HeaderMap, explicit: Option<&str>) -> Option<String> {
    if let Some(base) = explicit.map(str::trim).filter(|value| !value.is_empty()) {
        return Some(base.to_owned());
    }
    let host = headers.get(HOST).and_then(|value| value.to_str().ok())?;
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .filter(|value| *value == "https" || *value == "http")
        .unwrap_or("http");
    Some(format!("{proto}://{host}"))
}

pub(crate) async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<CreateStreamRequest>,
) -> Response {
    let base = derived_public_base(&headers, body.public_base.as_deref());
    match state
        .streams
        .create_from_request(
            body.encoded_track.as_deref(),
            body.identifier.as_deref(),
            base.as_deref(),
        )
        .await
    {
        Ok(descriptor) => (StatusCode::CREATED, axum::Json(descriptor.to_json())).into_response(),
        Err(err) => error_response(err),
    }
}

pub(crate) async fn list(State(state): State<AppState>) -> Response {
    axum::Json(json!({ "streams": state.streams.list_json(None) })).into_response()
}

pub(crate) async fn get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.streams.get_descriptor(&id, None) {
        Some(descriptor) => axum::Json(descriptor.to_json()).into_response(),
        None => (StatusCode::NOT_FOUND, axum::Json(json!({ "error": "Stream not found" })))
            .into_response(),
    }
}

pub(crate) async fn delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if state.streams.delete(&id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, axum::Json(json!({ "error": "Stream not found" }))).into_response()
    }
}

pub(crate) async fn audio(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AudioQuery>,
) -> Response {
    let Some(token) = query.token.as_deref().filter(|value| !value.is_empty()) else {
        return (StatusCode::UNAUTHORIZED, axum::Json(json!({ "error": "Missing stream token" })))
            .into_response();
    };
    let (rx, expires_at) = match state.streams.subscribe(&id, token) {
        Ok(subscription) => subscription,
        Err(err) => return error_response(err),
    };
    let body_stream = stream::unfold(rx, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (Ok::<Vec<u8>, std::io::Error>(chunk), receiver))
    });
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "audio/webm")
        .header(CACHE_CONTROL, "no-store")
        .header("x-kairo-stream-expires-at", expires_at.to_string());
    let _ = &mut builder;
    match builder.body(Body::from_stream(body_stream)) {
        Ok(response) => response,
        Err(err) => {
            tracing::error!(stream = %id, %err, "failed to build stream response");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(json!({ "error": "stream response failed" })),
            )
                .into_response()
        }
    }
}
