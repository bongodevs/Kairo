use std::backtrace::Backtrace;

use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::utils::now_millis;

const MAX_ERROR_BODY: usize = 64 * 1024;

#[derive(Serialize)]
struct ErrorBody {
    timestamp: u64,
    status: u16,
    error: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace: Option<String>,
    message: String,
    path: String,
}

/// Formats 4xx/5xx REST responses into the standard v4 JSON error envelope.
pub(crate) async fn error_middleware(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let include_trace = trace_requested(req.uri().query());
    let response = next.run(req).await;
    if !response.status().is_client_error() && !response.status().is_server_error() {
        return response;
    }

    let (mut parts, body) = response.into_parts();
    if parts.status == StatusCode::UNPROCESSABLE_ENTITY {
        parts.status = StatusCode::BAD_REQUEST;
    }
    let reason = parts.status.canonical_reason().unwrap_or("Unknown Error");
    let message = read_message(body, reason).await;
    let trace = include_trace.then(|| format!("{message}\n{}", Backtrace::force_capture()));
    let payload = ErrorBody {
        timestamp: now_millis(),
        status: parts.status.as_u16(),
        error: reason,
        trace,
        message,
        path,
    };

    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    parts.headers.remove(CONTENT_LENGTH);
    parts.headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Response::from_parts(parts, Body::from(bytes))
}

async fn read_message(body: Body, fallback: &str) -> String {
    match to_bytes(body, MAX_ERROR_BODY).await {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let trimmed = text.trim();
            if trimmed.is_empty() { fallback.to_owned() } else { trimmed.to_owned() }
        }
        Err(_) => fallback.to_owned(),
    }
}

fn trace_requested(query: Option<&str>) -> bool {
    query.into_iter().flat_map(|q| q.split('&')).any(|pair| {
        pair.split_once('=').is_some_and(|(k, v)| k == "trace" && v.eq_ignore_ascii_case("true"))
    })
}
