//! Session configuration endpoint (`PATCH /v4/sessions/{sessionId}`).

use axum::extract::{Path, State};
use axum::Json;

use crate::node::AppState;
use crate::protocol::omissible::Omissible;
use crate::protocol::session::{Session, SessionUpdate};
use crate::rest::error::{RestError, RestResult};
use crate::rest::json::JsonBody;

/// `PATCH /v4/sessions/{sessionId}`, turn resuming on or off and set the resume timeout.
pub async fn patch_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    JsonBody(update): JsonBody<SessionUpdate>,
) -> RestResult<Json<Session>> {
    let context = state
        .sockets()
        .get_any(&session_id)
        .ok_or_else(|| RestError::not_found(format!("Session {session_id} not found")))?;

    if let Omissible::Present(resuming) = update.resuming {
        context.set_resuming(resuming);
    }
    if let Omissible::Present(timeout) = update.timeout {
        // A zero (or negative, which the reference's `inWholeSeconds` also rejects) timeout would
        // park a session that expires instantly; reject it rather than clamp.
        if timeout <= 0 {
            return Err(RestError::bad_request("Timeout must be greater than 0"));
        }
        context.set_resume_timeout_secs(timeout as u64);
    }

    Ok(Json(Session {
        resuming: context.is_resuming(),
        timeout: context.resume_timeout_secs() as i64,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SocketContext;

    // The reference rejects a zero timeout instead of clamping it; clamping would park a session
    // that expires instantly, and hide the client's bug.
    #[tokio::test]
    async fn a_non_positive_timeout_is_rejected() {
        let state = AppState::test_state();
        let (sender, _receiver) = tokio::sync::mpsc::channel(crate::session::OUTBOUND_CAPACITY);
        let context = SocketContext::new(
            "s".into(),
            1,
            player::AudioPlayerManager::new(),
            None,
            None,
            sender,
        );
        context.set_resume_timeout_secs(60);
        state.sockets().insert(context);

        for timeout in [0, -5] {
            let update = SessionUpdate {
                resuming: Omissible::Omitted,
                timeout: Omissible::Present(timeout),
            };
            let error = patch_session(State(state.clone()), Path("s".into()), JsonBody(update))
                .await
                .expect_err("a non-positive timeout must be rejected");

            assert_eq!(error.status, axum::http::StatusCode::BAD_REQUEST);
            assert_eq!(
                state
                    .sockets()
                    .get_any("s")
                    .expect("session")
                    .resume_timeout_secs(),
                60,
                "the rejected value must not be applied"
            );
        }
    }
}
