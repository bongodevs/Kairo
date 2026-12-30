use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Path, Request, State};
use axum::http::header::CONTENT_LENGTH;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use base64::Engine;

use crate::plugins::rest;
use crate::server::AppState;
use kairo_plugin_api::{RestRequestDto, RestResponseDto};

const MAX_BODY: usize = 8 * 1024 * 1024;

fn axum_path(pattern: &str) -> Option<String> {
    let trimmed = pattern.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut out = String::new();
    for part in trimmed.split('/').filter(|part| !part.is_empty()) {
        out.push('/');
        if part == "*" {
            out.push_str("{*rest}");
        } else if part.starts_with('{') && part.ends_with('}') {
            let inner = &part[1..part.len() - 1];
            if inner.is_empty() {
                return None;
            }
            out.push_str(part);
        } else if part.contains('{') || part.contains('}') || part.contains('*') {
            return None;
        } else {
            out.push_str(part);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn shape(path: &str) -> String {
    let mut out = String::new();
    for part in path.split('/').filter(|part| !part.is_empty()) {
        out.push('/');
        if part.starts_with('{') && part.ends_with('}') {
            out.push_str(if part.starts_with("{*") { "{*}" } else { "{}" });
        } else {
            out.push_str(part);
        }
    }
    out
}

pub(crate) fn register_routes(
    mut router: Router<AppState>,
    state: &AppState,
    auth_required: bool,
    builtin_paths: &[&str],
) -> Router<AppState> {
    let mut seen: HashSet<String> = builtin_paths.iter().map(|path| shape(path)).collect();
    for route in rest::routes(&state.plugins) {
        if route.auth != auth_required {
            continue;
        }
        let Some(path) = axum_path(&route.path) else {
            tracing::warn!(
                plugin = %route.plugin,
                path = %route.path,
                "skipping plugin REST route with invalid path"
            );
            continue;
        };
        let key = shape(&path);
        if !seen.insert(key) {
            tracing::warn!(
                plugin = %route.plugin,
                path = %route.path,
                "plugin REST route conflicts with an existing route; skipping"
            );
            continue;
        }
        tracing::info!(
            plugin = %route.plugin,
            method = %route.method,
            path = %path,
            auth = route.auth,
            streaming = route.streaming,
            "registering plugin REST route"
        );
        router = router.route(&path, any(plugin_route_handler));
    }
    router
}

fn headers_to_map(headers: &HeaderMap) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (name, value) in headers {
        if let Ok(text) = value.to_str() {
            out.insert(name.as_str().to_ascii_lowercase(), text.to_owned());
        }
    }
    out
}

fn headers_from_map(headers: &BTreeMap<String, String>) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        let Ok(header_name) = HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let Ok(header_value) = HeaderValue::from_str(value) else {
            continue;
        };
        out.append(header_name, header_value);
    }
    out
}

fn encode_body(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub(crate) fn request_dto(
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: &[u8],
    params: BTreeMap<String, String>,
) -> RestRequestDto {
    RestRequestDto {
        method: method.as_str().to_owned(),
        path: uri.path().to_owned(),
        query: uri.query().unwrap_or_default().to_owned(),
        headers: headers_to_map(headers),
        params,
        body_base64: encode_body(body),
    }
}

fn decode_body(encoded: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(encoded.as_bytes()).ok()
}

fn dto_to_response(dto: RestResponseDto) -> Response {
    let status = StatusCode::from_u16(dto.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut builder = Response::builder().status(status);
    for (name, value) in &dto.headers {
        let lower = name.to_ascii_lowercase();
        if lower == "content-length" || lower == "transfer-encoding" {
            continue;
        }
        let Ok(header_name) = HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let Ok(header_value) = HeaderValue::from_str(value) else {
            continue;
        };
        builder = builder.header(header_name, header_value);
    }
    let body = decode_body(&dto.body_base64).unwrap_or_default();
    match builder.body(Body::from(body)) {
        Ok(response) => response,
        Err(err) => {
            tracing::error!(%err, "failed to build plugin REST response");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn plugin_route_handler(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path(params): Path<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let dto = request_dto(&method, &uri, &headers, &body, params.into_iter().collect());
    let manager = Arc::clone(&state.plugins);
    let result = tokio::task::spawn_blocking(move || rest::handle_route(&manager, dto)).await;
    match result {
        Ok(Some(response)) => {
            let status = response.status;
            state.metrics.record_plugin_rest(status >= 500);
            dto_to_response(response)
        }
        Ok(None) => {
            state.metrics.record_plugin_rest(false);
            (StatusCode::NOT_FOUND, "Not Found").into_response()
        }
        Err(err) => {
            state.metrics.record_plugin_rest(true);
            tracing::error!(%err, "plugin REST task failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

pub(crate) async fn interceptor_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if !rest::has_interceptors(&state.plugins) {
        return next.run(req).await;
    }
    let (mut parts, body) = req.into_parts();
    let bytes = match to_bytes(body, MAX_BODY).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response();
        }
    };
    let dto = request_dto(&parts.method, &parts.uri, &parts.headers, &bytes, BTreeMap::new());
    let manager = Arc::clone(&state.plugins);
    let intercept =
        match tokio::task::spawn_blocking(move || rest::intercept_request(&manager, dto)).await {
            Ok(intercept) => intercept,
            Err(err) => {
                tracing::error!(%err, "REST request interceptor task failed");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        };
    if let Some(response) = intercept.response {
        state.metrics.record_plugin_rest(false);
        return dto_to_response(response);
    }
    let dto = intercept.request;
    if let Ok(method) = Method::from_bytes(dto.method.as_bytes()) {
        parts.method = method;
    }
    let uri_text =
        if dto.query.is_empty() { dto.path.clone() } else { format!("{}?{}", dto.path, dto.query) };
    match uri_text.parse::<Uri>() {
        Ok(uri) => parts.uri = uri,
        Err(err) => tracing::warn!(%err, "interceptor produced an invalid URI"),
    }
    parts.headers = headers_from_map(&dto.headers);
    let body_bytes = decode_body(&dto.body_base64).unwrap_or_else(|| bytes.to_vec());
    let response = next.run(Request::from_parts(parts, Body::from(body_bytes))).await;

    let (resp_parts, resp_body) = response.into_parts();
    let declared_too_large = resp_parts
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|len| len > MAX_BODY);
    if declared_too_large {
        return Response::from_parts(resp_parts, resp_body);
    }
    let resp_bytes = match to_bytes(resp_body, MAX_BODY).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return (StatusCode::BAD_GATEWAY, "response body too large to intercept")
                .into_response();
        }
    };
    let mut resp_headers = headers_to_map(&resp_parts.headers);
    resp_headers.remove("content-length");
    resp_headers.remove("transfer-encoding");
    let status = resp_parts.status.as_u16();
    let dto_for_response = dto.clone();
    let response_dto =
        RestResponseDto { status, headers: resp_headers, body_base64: encode_body(&resp_bytes) };
    let manager = Arc::clone(&state.plugins);
    let updated = tokio::task::spawn_blocking(move || {
        rest::intercept_response(&manager, &dto_for_response, response_dto)
    })
    .await;
    match updated {
        Ok(response) => dto_to_response(response),
        Err(err) => {
            tracing::error!(%err, "REST response interceptor task failed");
            Response::from_parts(resp_parts, Body::from(resp_bytes))
        }
    }
}

use std::collections::HashMap;
