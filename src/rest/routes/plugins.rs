use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::app::AppState;
use crate::plugins::{PluginEntry, ReloadError};
use crate::rest::extract::ApiPath;

pub(crate) async fn list(State(state): State<AppState>) -> Json<Vec<PluginEntry>> {
    Json(state.plugins().listing())
}

pub(crate) async fn reload(
    State(state): State<AppState>,
    ApiPath(name): ApiPath<String>,
) -> Response {
    match state.plugins().reload(&name).await {
        Ok(entry) => Json(entry).into_response(),
        Err(error) => reload_error(error).into_response(),
    }
}

/// Maps plugin reload failures to HTTP status codes.
///
/// Missing plugins return `404 Not Found`; plugins whose current or newly staged build is
/// quarantined (or failed initial startup) return `409 Conflict` without leaking host filesystem
/// paths or crash backtraces; other reload failures return `500 Internal Server Error`.
fn reload_error(error: ReloadError) -> Response {
    let status = match error {
        ReloadError::Unknown { .. } => StatusCode::NOT_FOUND,
        ReloadError::Quarantined { .. } | ReloadError::Unavailable { .. } => StatusCode::CONFLICT,
        ReloadError::Failed { .. } => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, error.to_string()).into_response()
}

#[cfg(test)]
mod tests {
    use axum::body::to_bytes;

    use super::*;

    #[tokio::test]
    async fn quarantined_reload_returns_409_without_paths_or_crash_details() {
        let response = reload_error(ReloadError::Quarantined {
            name: String::from("sources"),
            since: 1_700_000_000_000,
        });
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let bytes = to_bytes(response.into_body(), 8 * 1024).await.expect("body");
        let text = String::from_utf8(bytes.to_vec()).expect("utf8");
        assert!(text.contains("sources"), "{text}");
        assert!(text.contains("quarantined"), "{text}");
        assert!(!text.contains('/'), "must not expose paths: {text}");
        assert!(!text.contains('\\'), "must not expose paths: {text}");
        assert!(!text.contains("panic"), "must not expose crash details: {text}");
    }
}
