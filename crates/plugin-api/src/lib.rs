#![deny(unsafe_code)]

//! Rust plugin API for Kairo.
//!
//! Plugins are ordinary Rust crates built as dynamic libraries (\`.so\`, \`.dylib\`, \`.dll\`)
//! and loaded into the Kairo process. A plugin implements [\`KairoPlugin\`] and exports its
//! entrypoints with [\`export_plugin!\`]. The host calls plugin methods over a small C ABI
//! carrying JSON DTOs; plugins call back into Kairo through [\`Host\`].

use std::collections::BTreeMap;
use std::ffi::c_void;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Version of the host/plugin ABI implemented by this crate.
pub const API_VERSION: u32 = 2;

const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Manifest and registration descriptors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginMetadata {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default = "default_api_version")]
    pub api_version: u32,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

fn default_api_version() -> u32 {
    API_VERSION
}

impl Default for PluginMetadata {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            version: String::from("0.0.0"),
            api_version: API_VERSION,
            description: String::new(),
            capabilities: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceRegistration {
    pub name: String,
    /// Regex patterns matched against the identifier in registration order.
    #[serde(default)]
    pub patterns: Vec<String>,
    #[serde(default = "yes")]
    pub search: bool,
    #[serde(default)]
    pub fallback: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeRegistration {
    pub name: String,
    #[serde(default)]
    pub patterns: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterRegistration {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestRouteRegistration {
    pub method: String,
    pub path: String,
    #[serde(default = "yes")]
    pub auth: bool,
    #[serde(default)]
    pub streaming: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestInterceptorRegistration {
    /// Regex pattern matched against the request path.
    pub pattern: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoModifierRegistration {
    #[serde(default = "yes")]
    pub track: bool,
    #[serde(default = "yes")]
    pub playlist: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerManagerHookRegistration {
    pub name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventHandlerRegistration {
    pub name: String,
    #[serde(default)]
    pub events: Vec<String>,
}

const fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginRegistrar {
    #[serde(default)]
    pub sources: Vec<SourceRegistration>,
    #[serde(default)]
    pub probes: Vec<ProbeRegistration>,
    #[serde(default)]
    pub filters: Vec<FilterRegistration>,
    #[serde(default)]
    pub rest_routes: Vec<RestRouteRegistration>,
    #[serde(default)]
    pub rest_interceptors: Vec<RestInterceptorRegistration>,
    #[serde(default)]
    pub info_modifiers: Vec<InfoModifierRegistration>,
    #[serde(default)]
    pub player_manager_hooks: Vec<PlayerManagerHookRegistration>,
    #[serde(default)]
    pub event_handlers: Vec<EventHandlerRegistration>,
}

impl PluginRegistrar {
    pub fn register_source(&mut self, registration: SourceRegistration) {
        self.sources.push(registration);
    }

    pub fn register_probe(&mut self, registration: ProbeRegistration) {
        self.probes.push(registration);
    }

    pub fn register_filter(&mut self, registration: FilterRegistration) {
        self.filters.push(registration);
    }

    pub fn register_rest_route(&mut self, registration: RestRouteRegistration) {
        self.rest_routes.push(registration);
    }

    pub fn register_rest_interceptor(&mut self, registration: RestInterceptorRegistration) {
        self.rest_interceptors.push(registration);
    }

    pub fn register_info_modifier(&mut self, registration: InfoModifierRegistration) {
        self.info_modifiers.push(registration);
    }

    pub fn register_player_manager_hook(&mut self, registration: PlayerManagerHookRegistration) {
        self.player_manager_hooks.push(registration);
    }

    pub fn register_event_handler(&mut self, registration: EventHandlerRegistration) {
        self.event_handlers.push(registration);
    }
}

// ---------------------------------------------------------------------------
// Source and container DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackDto {
    pub identifier: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub length: Option<u64>,
    #[serde(default)]
    pub is_stream: bool,
    #[serde(default)]
    pub is_seekable: bool,
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(default)]
    pub artwork_url: Option<String>,
    #[serde(default)]
    pub isrc: Option<String>,
    #[serde(default)]
    pub source_name: String,
    #[serde(default)]
    pub plugin_info: Map<String, Value>,
    #[serde(default)]
    pub user_data: Map<String, Value>,
    /// Opaque source payload stored in the encoded track and returned to \`source.open\`.
    #[serde(default)]
    pub source_data: Option<String>,
}

impl TrackDto {
    pub fn new(
        identifier: impl Into<String>,
        title: impl Into<String>,
        author: impl Into<String>,
    ) -> Self {
        Self {
            identifier: identifier.into(),
            title: title.into(),
            author: author.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistDto {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub selected_track: i32,
    #[serde(default)]
    pub tracks: Vec<TrackDto>,
    #[serde(default)]
    pub plugin_info: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "loadType", rename_all = "camelCase")]
pub enum LoadOutcomeDto {
    Track {
        track: TrackDto,
    },
    Playlist {
        playlist: PlaylistDto,
    },
    Search {
        tracks: Vec<TrackDto>,
    },
    Empty,
    Error {
        message: String,
        #[serde(default = "common_severity")]
        severity: String,
        #[serde(default)]
        cause: String,
    },
}

fn common_severity() -> String {
    String::from("common")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceLoadRequest {
    pub identifier: String,
    pub source_name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceOpenRequest {
    pub source_name: String,
    pub identifier: String,
    pub track: TrackDto,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HlsMode {
    Live,
    Vod,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenStreamDto {
    /// HTTP(S) URL for Songbird's HTTP input.
    #[serde(default)]
    pub url: Option<String>,
    /// Local file path (alternative to \`url\`).
    #[serde(default)]
    pub local_path: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub hls: Option<HlsMode>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeRequest {
    pub source_name: String,
    pub identifier: String,
    #[serde(default)]
    pub uri: Option<String>,
}

// ---------------------------------------------------------------------------
// Filter DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterCreateRequest {
    pub player_id: String,
    pub guild_id: u64,
    pub name: String,
    #[serde(default)]
    pub config: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterInstanceDto {
    pub handle: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterProcessRequest {
    pub handle: String,
    pub pcm_base64: String,
    pub channels: u16,
    pub sample_rate: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterProcessResponse {
    pub pcm_base64: String,
}

// ---------------------------------------------------------------------------
// REST DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestRequestDto {
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default)]
    pub body_base64: String,
}

impl RestRequestDto {
    pub fn body_text(&self) -> Option<String> {
        base64::engine::general_purpose::STANDARD
            .decode(self.body_base64.as_bytes())
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestResponseDto {
    #[serde(default = "ok_status")]
    pub status: u16,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body_base64: String,
}

fn ok_status() -> u16 {
    200
}

impl Default for RestResponseDto {
    fn default() -> Self {
        Self { status: 200, headers: BTreeMap::new(), body_base64: String::new() }
    }
}

impl RestResponseDto {
    pub fn text(status: u16, body: impl AsRef<str>) -> Self {
        Self {
            status,
            headers: BTreeMap::new(),
            body_base64: base64::engine::general_purpose::STANDARD.encode(body.as_ref()),
        }
    }

    pub fn json(status: u16, value: &Value) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_default();
        Self {
            status,
            headers: BTreeMap::from([(
                String::from("content-type"),
                String::from("application/json"),
            )]),
            body_base64: base64::engine::general_purpose::STANDARD.encode(body),
        }
    }

    pub fn body_bytes(&self) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(self.body_base64.as_bytes())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestInterceptRequestDto {
    /// \`"request"\` before dispatching or \`"response"\` after the handler ran.
    pub phase: String,
    pub request: RestRequestDto,
    #[serde(default)]
    pub response: Option<RestResponseDto>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestInterceptResponseDto {
    #[serde(default)]
    pub request: Option<RestRequestDto>,
    #[serde(default)]
    pub response: Option<RestResponseDto>,
}

// ---------------------------------------------------------------------------
// Plugin trait
// ---------------------------------------------------------------------------

/// The single trait implemented by Rust Kairo plugins.
///
/// Every capability method has a default implementation, so a plugin only overrides what it
/// uses and registers descriptors from [\`KairoPlugin::on_load\`].
pub trait KairoPlugin: Send + 'static {
    fn metadata(&self) -> PluginMetadata;

    /// Receives the plugin's `[plugins.config]` table as JSON before `on_load`.
    fn configure(&mut self, _config: &Value) -> Result<(), String> {
        Ok(())
    }

    fn on_load(&mut self, _registrar: &mut PluginRegistrar, _host: &Host) -> Result<(), String> {
        Ok(())
    }

    fn on_shutdown(&mut self) {}

    fn source_load(&mut self, _request: SourceLoadRequest) -> Result<LoadOutcomeDto, String> {
        Err(String::from("source.load is not implemented"))
    }

    fn source_open(&mut self, _request: SourceOpenRequest) -> Result<OpenStreamDto, String> {
        Err(String::from("source.open is not implemented"))
    }

    fn container_probe(&mut self, _request: ProbeRequest) -> Result<Option<OpenStreamDto>, String> {
        Ok(None)
    }

    fn filter_create(
        &mut self,
        _request: FilterCreateRequest,
    ) -> Result<FilterInstanceDto, String> {
        Err(String::from("filter.create is not implemented"))
    }

    fn filter_process(
        &mut self,
        request: FilterProcessRequest,
    ) -> Result<FilterProcessResponse, String> {
        Ok(FilterProcessResponse { pcm_base64: request.pcm_base64 })
    }

    fn filter_destroy(&mut self, _handle: &str) {}

    fn rest_handle(&mut self, _request: RestRequestDto) -> RestResponseDto {
        RestResponseDto::text(404, "plugin route is not implemented")
    }

    fn rest_intercept(
        &mut self,
        _request: RestInterceptRequestDto,
    ) -> Result<RestInterceptResponseDto, String> {
        Ok(RestInterceptResponseDto::default())
    }

    fn modify_track_plugin_info(
        &mut self,
        _plugin_info: &Map<String, Value>,
        _track: &Value,
    ) -> Result<Map<String, Value>, String> {
        Ok(Map::new())
    }

    fn modify_playlist_plugin_info(
        &mut self,
        _plugin_info: &Map<String, Value>,
        _playlist: &Value,
    ) -> Result<Map<String, Value>, String> {
        Ok(Map::new())
    }

    fn player_manager_configure(&mut self, config: &Value) -> Result<Value, String> {
        Ok(config.clone())
    }

    fn handle_event(&mut self, _event: &str, _data: &Value) {}
}

// ---------------------------------------------------------------------------
// Host callback
// ---------------------------------------------------------------------------

pub type HostCallFn = extern "C" fn(
    ctx: *mut c_void,
    request_ptr: *const u8,
    request_len: usize,
    out_ptr: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct HostApi {
    pub abi_version: u32,
    pub ctx: *mut c_void,
    pub call: HostCallFn,
}

// The host guarantees the context is valid for the plugin's lifetime and its callback is
// internally synchronized. Plugin instances are serialized by Kairo's plugin host.
#[allow(unsafe_code)]
unsafe impl Send for HostApi {}

#[derive(Clone)]
pub struct Host {
    api: HostApi,
}

#[allow(unsafe_code)]
unsafe impl Send for Host {}

impl Host {
    pub fn from_raw(api: HostApi) -> Self {
        Self { api }
    }

    pub fn abi_version(&self) -> u32 {
        self.api.abi_version
    }

    /// Calls a host capability and returns its JSON result.
    pub fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let request = serde_json::to_vec(&serde_json::json!({
            "method": method,
            "params": params,
        }))
        .map_err(|err| err.to_string())?;
        let api = &self.api;
        let raw = call_two_phase(
            |ptr, len, out, cap, out_len| (api.call)(api.ctx, ptr, len, out, cap, out_len),
            &request,
        )?;
        decode_envelope(&raw)
    }
}

fn decode_envelope(raw: &[u8]) -> Result<Value, String> {
    let envelope: Value = serde_json::from_slice(raw)
        .map_err(|err| format!("invalid plugin/host response: {err}"))?;
    let ok = envelope.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if ok {
        Ok(envelope.get("result").cloned().unwrap_or(Value::Null))
    } else {
        Err(envelope
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("plugin call failed")
            .to_owned())
    }
}

fn ok_envelope(result: Value) -> Value {
    serde_json::json!({ "ok": true, "result": result })
}

fn error_envelope(error: impl AsRef<str>) -> Value {
    serde_json::json!({ "ok": false, "error": error.as_ref() })
}

fn call_two_phase(
    mut call: impl FnMut(*const u8, usize, *mut u8, usize, *mut usize) -> i32,
    request: &[u8],
) -> Result<Vec<u8>, String> {
    let mut capacity = 16 * 1024usize;
    loop {
        let mut output = vec![0u8; capacity];
        let mut needed = 0usize;
        let code =
            call(request.as_ptr(), request.len(), output.as_mut_ptr(), output.len(), &mut needed);
        if code == 0 {
            output.truncate(needed.min(output.len()));
            return Ok(output);
        }
        if code == 1 {
            if needed > MAX_RESPONSE_BYTES {
                return Err(String::from("plugin response exceeds size limit"));
            }
            capacity = needed.max(capacity.saturating_mul(2));
            continue;
        }
        return Err(format!("plugin call failed with code {code}"));
    }
}

// ---------------------------------------------------------------------------
// Plugin-side dispatch and export macro
// ---------------------------------------------------------------------------

/// Handles one JSON request against a plugin instance. Exposed for the generated exports and
/// for in-process tests.
pub fn dispatch_plugin<P: KairoPlugin>(adapter: &mut PluginAdapter<P>, request: &Value) -> Value {
    let method = request.get("method").and_then(Value::as_str).unwrap_or_default();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dispatch_inner(adapter, method, params)
    }));
    match result {
        Ok(Ok(value)) => ok_envelope(value),
        Ok(Err(err)) => error_envelope(err),
        Err(_) => error_envelope("plugin panicked while handling request"),
    }
}

fn dispatch_inner<P: KairoPlugin>(
    adapter: &mut PluginAdapter<P>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let plugin = &mut adapter.plugin;
    match method {
        "plugin.metadata" => json_value(plugin.metadata()),
        "plugin.load" => {
            let config = params.get("config").cloned().unwrap_or(Value::Null);
            plugin.configure(&config)?;
            let mut registrar = PluginRegistrar::default();
            plugin.on_load(&mut registrar, &adapter.host)?;
            json_value(registrar)
        }
        "plugin.shutdown" => {
            plugin.on_shutdown();
            Ok(Value::Null)
        }
        "source.load" => json_value(plugin.source_load(from_value(params)?)?),
        "source.open" => json_value(plugin.source_open(from_value(params)?)?),
        "container.probe" => {
            let request: ProbeRequest = from_value(params)?;
            json_value(plugin.container_probe(request)?)
        }
        "filter.create" => json_value(plugin.filter_create(from_value(params)?)?),
        "filter.process" => json_value(plugin.filter_process(from_value(params)?)?),
        "filter.destroy" => {
            let handle = params
                .get("handle")
                .and_then(Value::as_str)
                .ok_or_else(|| String::from("filter.destroy requires handle"))?;
            plugin.filter_destroy(handle);
            Ok(Value::Null)
        }
        "rest.handle" => json_value(plugin.rest_handle(from_value(params)?)),
        "rest.intercept" => json_value(plugin.rest_intercept(from_value(params)?)?),
        "info.modifyTrack" => {
            let plugin_info =
                params.get("pluginInfo").and_then(Value::as_object).cloned().unwrap_or_default();
            let track = params.get("track").cloned().unwrap_or(Value::Null);
            json_value(plugin.modify_track_plugin_info(&plugin_info, &track)?)
        }
        "info.modifyPlaylist" => {
            let plugin_info =
                params.get("pluginInfo").and_then(Value::as_object).cloned().unwrap_or_default();
            let playlist = params.get("playlist").cloned().unwrap_or(Value::Null);
            json_value(plugin.modify_playlist_plugin_info(&plugin_info, &playlist)?)
        }
        "playerManager.configure" => json_value(plugin.player_manager_configure(&params)?),
        "event.handle" => {
            let event = params.get("event").and_then(Value::as_str).unwrap_or_default();
            let data = params.get("data").cloned().unwrap_or(Value::Null);
            plugin.handle_event(event, &data);
            Ok(Value::Null)
        }
        other => Err(format!("unknown plugin method: {other}")),
    }
}

fn json_value<T: Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|err| err.to_string())
}

fn from_value<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|err| err.to_string())
}

/// Encodes a response value into the two-call output buffer protocol.
///
/// # Safety
/// `out_ptr` must be valid for writes of `out_cap` bytes and `out_len` must be valid for writes,
/// matching the C ABI contract used by [`export_plugin!`].
#[allow(unsafe_code)]
pub unsafe fn write_response(
    response: &Value,
    out_ptr: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32 {
    let bytes = serde_json::to_vec(response)
        .unwrap_or_else(|_| b"{\"ok\":false,\"error\":\"response serialization failed\"}".to_vec());
    #[allow(unsafe_code)]
    unsafe {
        if out_len.is_null() {
            return -1;
        }
        *out_len = bytes.len();
        if out_cap < bytes.len() || out_ptr.is_null() {
            return 1;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, bytes.len());
    }
    0
}

/// Exports the C ABI entrypoints for a plugin type. The type must implement
/// [\`KairoPlugin\`] + [\`Default\`].
#[macro_export]
macro_rules! export_plugin {
    ($plugin:ty) => {
        #[allow(unsafe_code, clippy::not_unsafe_ptr_arg_deref)]
        #[unsafe(no_mangle)]
        pub extern "C" fn kairo_plugin_abi_version() -> u32 {
            $crate::API_VERSION
        }

        #[allow(unsafe_code, clippy::not_unsafe_ptr_arg_deref)]
        #[unsafe(no_mangle)]
        pub extern "C" fn kairo_plugin_create(
            host: *const $crate::HostApi,
        ) -> *mut ::std::ffi::c_void {
            if host.is_null() {
                return ::std::ptr::null_mut();
            }
            let host = unsafe { ::std::ptr::read(host) };
            let adapter = $crate::PluginAdapter::new(
                <$plugin as ::std::default::Default>::default(),
                $crate::Host::from_raw(host),
            );
            Box::into_raw(Box::new(adapter)).cast::<::std::ffi::c_void>()
        }

        #[allow(unsafe_code, clippy::not_unsafe_ptr_arg_deref)]
        #[unsafe(no_mangle)]
        pub extern "C" fn kairo_plugin_call(
            handle: *mut ::std::ffi::c_void,
            request_ptr: *const u8,
            request_len: usize,
            out_ptr: *mut u8,
            out_cap: usize,
            out_len: *mut usize,
        ) -> i32 {
            if handle.is_null() {
                return -1;
            }
            let adapter = unsafe { &mut *handle.cast::<$crate::PluginAdapter<$plugin>>() };
            let request = if request_ptr.is_null() || request_len == 0 {
                Vec::new()
            } else {
                unsafe { ::std::slice::from_raw_parts(request_ptr, request_len) }.to_vec()
            };
            let response = match ::serde_json::from_slice::<::serde_json::Value>(&request) {
                Ok(value) => $crate::dispatch_plugin(adapter, &value),
                Err(err) => $crate::dispatch_error(format!("invalid request: {err}")),
            };
            unsafe { $crate::write_response(&response, out_ptr, out_cap, out_len) }
        }

        #[allow(unsafe_code, clippy::not_unsafe_ptr_arg_deref)]
        #[unsafe(no_mangle)]
        pub extern "C" fn kairo_plugin_destroy(handle: *mut ::std::ffi::c_void) {
            if !handle.is_null() {
                drop(unsafe { Box::from_raw(handle.cast::<$crate::PluginAdapter<$plugin>>()) });
            }
        }
    };
}

#[doc(hidden)]
pub struct PluginAdapter<P: KairoPlugin> {
    plugin: P,
    host: Host,
}

impl<P: KairoPlugin> PluginAdapter<P> {
    pub fn new(plugin: P, host: Host) -> Self {
        Self { plugin, host }
    }
}

/// Builds an error envelope for malformed requests. Used by the export macro.
pub fn dispatch_error(error: impl AsRef<str>) -> Value {
    error_envelope(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Default)]
    struct MockPlugin {
        greeting: String,
        host_pong: bool,
    }

    impl KairoPlugin for MockPlugin {
        fn metadata(&self) -> PluginMetadata {
            PluginMetadata {
                id: String::from("mock"),
                name: String::from("mock-plugin"),
                version: String::from("1.2.3"),
                ..PluginMetadata::default()
            }
        }

        fn configure(&mut self, config: &Value) -> Result<(), String> {
            self.greeting =
                config.get("greeting").and_then(Value::as_str).unwrap_or("hello").to_owned();
            Ok(())
        }

        fn on_load(&mut self, registrar: &mut PluginRegistrar, host: &Host) -> Result<(), String> {
            let reply = host.call("test.ping", json!({}))?;
            self.host_pong = reply.get("pong").and_then(Value::as_bool) == Some(true);
            registrar.register_source(SourceRegistration {
                name: String::from("mock"),
                patterns: vec![String::from("^mock:")],
                search: true,
                fallback: false,
            });
            registrar.register_filter(FilterRegistration {
                name: String::from("mockFilter"),
                description: String::new(),
            });
            registrar.register_rest_route(RestRouteRegistration {
                method: String::from("GET"),
                path: String::from("/v4/mock"),
                auth: true,
                streaming: false,
            });
            registrar.register_event_handler(EventHandlerRegistration {
                name: String::from("mock-events"),
                events: vec![String::from("track.start")],
            });
            Ok(())
        }

        fn source_load(&mut self, request: SourceLoadRequest) -> Result<LoadOutcomeDto, String> {
            Ok(LoadOutcomeDto::Track {
                track: TrackDto::new(request.identifier, self.greeting.clone(), "Mock"),
            })
        }

        fn filter_create(
            &mut self,
            request: FilterCreateRequest,
        ) -> Result<FilterInstanceDto, String> {
            Ok(FilterInstanceDto { handle: format!("h-{}", request.guild_id) })
        }

        fn filter_process(
            &mut self,
            request: FilterProcessRequest,
        ) -> Result<FilterProcessResponse, String> {
            Ok(FilterProcessResponse { pcm_base64: request.pcm_base64 })
        }

        fn rest_handle(&mut self, request: RestRequestDto) -> RestResponseDto {
            RestResponseDto::json(200, &json!({ "path": request.path }))
        }
    }

    #[allow(unsafe_code)]
    extern "C" fn test_host_call(
        _ctx: *mut c_void,
        _request_ptr: *const u8,
        _request_len: usize,
        out_ptr: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> i32 {
        let response = json!({ "ok": true, "result": { "pong": true } });
        unsafe { write_response(&response, out_ptr, out_cap, out_len) }
    }

    fn test_host() -> Host {
        Host::from_raw(HostApi {
            abi_version: API_VERSION,
            ctx: std::ptr::null_mut(),
            call: test_host_call,
        })
    }

    fn ok_result(response: Value) -> Value {
        assert_eq!(response.get("ok").and_then(Value::as_bool), Some(true), "envelope: {response}");
        response.get("result").cloned().unwrap_or(Value::Null)
    }

    #[test]
    fn dispatches_full_plugin_lifecycle_and_capabilities() {
        let mut adapter = PluginAdapter::new(MockPlugin::default(), test_host());
        let metadata =
            ok_result(dispatch_plugin(&mut adapter, &json!({ "method": "plugin.metadata" })));
        assert_eq!(metadata["name"], "mock-plugin");
        assert_eq!(metadata["apiVersion"], API_VERSION);

        let loaded = ok_result(dispatch_plugin(
            &mut adapter,
            &json!({ "method": "plugin.load", "params": { "config": { "greeting": "hi" } } }),
        ));
        assert_eq!(loaded["sources"][0]["name"], "mock");
        assert_eq!(loaded["filters"][0]["name"], "mockFilter");
        assert_eq!(loaded["restRoutes"][0]["path"], "/v4/mock");
        assert!(adapter.plugin.host_pong, "host callback succeeded during on_load");

        let outcome = ok_result(dispatch_plugin(
            &mut adapter,
            &json!({
                "method": "source.load",
                "params": { "identifier": "mock:1", "sourceName": "mock" }
            }),
        ));
        assert_eq!(outcome["loadType"], "track");
        assert_eq!(outcome["track"]["title"], "hi");

        let filter = ok_result(dispatch_plugin(
            &mut adapter,
            &json!({
                "method": "filter.create",
                "params": { "playerId": "s:1", "guildId": 42, "name": "mockFilter" }
            }),
        ));
        assert_eq!(filter["handle"], "h-42");

        let rest = ok_result(dispatch_plugin(
            &mut adapter,
            &json!({
                "method": "rest.handle",
                "params": { "method": "GET", "path": "/v4/mock" }
            }),
        ));
        assert_eq!(rest["status"], 200);
        assert_eq!(rest["bodyBase64"], "eyJwYXRoIjoiL3Y0L21vY2sifQ==");
    }

    #[test]
    fn surfaces_plugin_errors_as_envelopes() {
        let mut adapter = PluginAdapter::new(MockPlugin::default(), test_host());
        let response = dispatch_plugin(
            &mut adapter,
            &json!({ "method": "source.open", "params": { "identifier": "x" } }),
        );
        assert_eq!(response["ok"], false);
        assert!(response["error"].as_str().unwrap_or_default().contains("missing field"));

        let unknown = dispatch_plugin(&mut adapter, &json!({ "method": "nope" }));
        assert_eq!(unknown["ok"], false);
    }
}
