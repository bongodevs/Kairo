pub(crate) mod error;
pub(crate) mod players;
pub(crate) mod plugins;
pub(crate) mod routes;
pub(crate) mod streams;
pub(crate) mod tracks;

use std::net::SocketAddr;
use std::time::Instant;

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{ConnectInfo, FromRequest, FromRequestParts, MatchedPath, Request, State};
use axum::http::header::{AUTHORIZATION, HeaderName};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;

use crate::server::AppState;
use crate::telemetry::metrics::intern_route;

pub(crate) fn authorize_secret(provided: Option<&str>, expected: Option<&str>) -> bool {
    match (provided, expected) {
        (None, None) => true,
        (Some(a), Some(b)) => constant_time_eq(a.as_bytes(), b.as_bytes()),
        _ => false,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub(crate) async fn auth_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let provided = req.headers().get(AUTHORIZATION).and_then(|v| v.to_str().ok());
    if !authorize_secret(provided, state.password.as_deref()) {
        // Lavalink: 401 without credentials, 403 with wrong ones.
        let status =
            if provided.is_none() { StatusCode::UNAUTHORIZED } else { StatusCode::FORBIDDEN };
        return (status, "Invalid authorization").into_response();
    }
    next.run(req).await
}

pub(crate) async fn request_log_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let route = intern_route(
        req.extensions().get::<MatchedPath>().map_or("unmatched", MatchedPath::as_str),
    );
    let log_enabled = state.request_log.enabled;
    let path = if log_enabled { req.uri().path().to_owned() } else { String::new() };
    let query = (log_enabled && state.request_log.include_query_string)
        .then(|| req.uri().query().map(str::to_owned))
        .flatten();
    let remote = (log_enabled && state.request_log.include_client_info)
        .then(|| req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.to_string()))
        .flatten();

    if log_enabled && state.request_log.before_request {
        tracing::info!(
            %method,
            %path,
            query = query.as_deref(),
            remote = remote.as_deref(),
            "http request started"
        );
    }
    let started = Instant::now();
    let response = next.run(req).await;
    state.metrics.record_http(route, response.status().as_u16());
    if log_enabled {
        let elapsed_ms = started.elapsed().as_millis();
        tracing::info!(
            %method,
            %path,
            query = query.as_deref(),
            remote = remote.as_deref(),
            status = response.status().as_u16(),
            elapsed_ms,
            "http request completed"
        );
    }
    response
}

pub(crate) struct ApiJson<T>(pub(crate) T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(err) => Err(json_rejection(err)),
        }
    }
}

fn json_rejection(err: JsonRejection) -> Response {
    let text = err.body_text();
    tracing::warn!(error = %text, "invalid JSON request body");
    (StatusCode::BAD_REQUEST, text).into_response()
}

pub(crate) struct ApiQuery<T>(pub(crate) T);

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match axum::extract::Query::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Query(value)) => Ok(Self(value)),
            Err(err) => Err(query_rejection(err)),
        }
    }
}

fn query_rejection(err: QueryRejection) -> Response {
    let text = err.body_text();
    tracing::warn!(error = %text, "invalid query string");
    (StatusCode::BAD_REQUEST, text).into_response()
}

pub(crate) async fn api_version_header(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(HeaderName::from_static("lavalink-api-version"), HeaderValue::from_static("4"));
    response
}
