use std::collections::BTreeMap;

use kairo_plugin_api::{RestInterceptRequestDto, RestInterceptResponseDto};
pub(crate) use kairo_plugin_api::{RestRequestDto, RestResponseDto};
use regex::Regex;

use super::PluginManager;

#[derive(Clone, Debug)]
pub(crate) struct RestRouteInfo {
    pub(crate) plugin: String,
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) auth: bool,
    pub(crate) streaming: bool,
}

pub(crate) struct RequestIntercept {
    pub(crate) request: RestRequestDto,
    pub(crate) response: Option<RestResponseDto>,
}

pub(crate) fn routes(manager: &PluginManager) -> Vec<RestRouteInfo> {
    let mut routes = Vec::new();
    for entry in manager.native_entries() {
        for route in &entry.registrar.rest_routes {
            routes.push(RestRouteInfo {
                plugin: entry.plugin.name.clone(),
                method: route.method.to_ascii_uppercase(),
                path: route.path.clone(),
                auth: route.auth,
                streaming: route.streaming,
            });
        }
    }
    routes
}

pub(crate) fn has_interceptors(manager: &PluginManager) -> bool {
    manager.native_entries().iter().any(|entry| !entry.registrar.rest_interceptors.is_empty())
}

pub(crate) fn find_route(
    manager: &PluginManager,
    method: &str,
    path: &str,
) -> Option<(RestRouteInfo, BTreeMap<String, String>)> {
    let method = method.to_ascii_uppercase();
    for route in routes(manager) {
        if route.method != method {
            continue;
        }
        if let Some(params) = match_path(&route.path, path) {
            return Some((route, params));
        }
    }
    None
}

fn interceptors(manager: &PluginManager) -> Vec<(String, Regex)> {
    let mut out = Vec::new();
    for entry in manager.native_entries() {
        for interceptor in &entry.registrar.rest_interceptors {
            match Regex::new(&interceptor.pattern) {
                Ok(regex) => out.push((entry.plugin.name.clone(), regex)),
                Err(err) => tracing::warn!(
                    plugin = %entry.plugin.name,
                    pattern = %interceptor.pattern,
                    %err,
                    "invalid REST interceptor pattern"
                ),
            }
        }
    }
    out
}

pub(crate) fn intercept_request(
    manager: &PluginManager,
    mut request: RestRequestDto,
) -> RequestIntercept {
    for (plugin, regex) in &interceptors(manager) {
        if !regex.is_match(&request.path) {
            continue;
        }
        let payload = RestInterceptRequestDto {
            phase: String::from("request"),
            request: request.clone(),
            response: None,
        };
        let result = serde_json::to_value(payload)
            .map_err(|err| err.to_string())
            .and_then(|value| manager.call_plugin(plugin, "rest.intercept", value))
            .and_then(|value| {
                serde_json::from_value::<RestInterceptResponseDto>(value).map_err(|e| e.to_string())
            });
        match result {
            Ok(intercepted) => {
                if let Some(updated) = intercepted.request {
                    request = updated;
                }
                if let Some(response) = intercepted.response {
                    return RequestIntercept { request, response: Some(response) };
                }
            }
            Err(err) => tracing::warn!(plugin = %plugin, %err, "REST request interceptor failed"),
        }
    }
    RequestIntercept { request, response: None }
}

pub(crate) fn intercept_response(
    manager: &PluginManager,
    request: &RestRequestDto,
    mut response: RestResponseDto,
) -> RestResponseDto {
    for (plugin, regex) in &interceptors(manager) {
        if !regex.is_match(&request.path) {
            continue;
        }
        let payload = RestInterceptRequestDto {
            phase: String::from("response"),
            request: request.clone(),
            response: Some(response.clone()),
        };
        let result = serde_json::to_value(payload)
            .map_err(|err| err.to_string())
            .and_then(|value| manager.call_plugin(plugin, "rest.intercept", value))
            .and_then(|value| {
                serde_json::from_value::<RestInterceptResponseDto>(value).map_err(|e| e.to_string())
            });
        match result {
            Ok(intercepted) => {
                if let Some(updated) = intercepted.response {
                    response = updated;
                }
            }
            Err(err) => tracing::warn!(plugin = %plugin, %err, "REST response interceptor failed"),
        }
    }
    response
}

/// Dispatches a matched plugin route without running interceptors.
pub(crate) fn handle_route(
    manager: &PluginManager,
    mut request: RestRequestDto,
) -> Option<RestResponseDto> {
    let (route, params) = find_route(manager, &request.method, &request.path)?;
    for (key, value) in params {
        request.params.entry(key).or_insert(value);
    }
    let response = match manager.call_plugin(
        &route.plugin,
        "rest.handle",
        serde_json::to_value(&request).unwrap_or_default(),
    ) {
        Ok(value) => serde_json::from_value::<RestResponseDto>(value).unwrap_or_else(|err| {
            RestResponseDto::json(500, &serde_json::json!({ "error": err.to_string() }))
        }),
        Err(err) => RestResponseDto::json(500, &serde_json::json!({ "error": err })),
    };
    Some(response)
}

fn match_path(pattern: &str, path: &str) -> Option<BTreeMap<String, String>> {
    let pattern_parts: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let path_parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut params = BTreeMap::new();
    let mut pi = 0usize;
    for (idx, part) in pattern_parts.iter().enumerate() {
        if *part == "*" || *part == "{*rest}" {
            let rest = path_parts.get(pi..).unwrap_or_default().join("/");
            params.insert(String::from("rest"), rest);
            return Some(params);
        }
        let value = *path_parts.get(pi)?;
        if let Some(name) = part.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
            params.insert(name.to_owned(), value.to_owned());
        } else if *part != value {
            return None;
        }
        pi += 1;
        if idx + 1 == pattern_parts.len() && pi != path_parts.len() {
            return None;
        }
    }
    (pi == path_parts.len()).then_some(params)
}

#[cfg(test)]
mod tests {
    use super::match_path;

    #[test]
    fn matches_static_and_parameter_paths() {
        let params = match_path("/plugins/demo/{id}", "/plugins/demo/42").expect("match");
        assert_eq!(params.get("id").map(String::as_str), Some("42"));
        assert!(match_path("/plugins/demo/{id}", "/plugins/demo").is_none());
        assert!(match_path("/plugins/demo/{id}", "/plugins/demo/42/extra").is_none());
        let params = match_path("/plugins/demo/*", "/plugins/demo/a/b").expect("wildcard");
        assert_eq!(params.get("rest").map(String::as_str), Some("a/b"));
    }
}
