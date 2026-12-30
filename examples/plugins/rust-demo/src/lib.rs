//! Complete example Kairo Rust plugin (cdylib).
//!
//! Registers a source, container probe, audio filter, REST routes + interceptor,
//! pluginInfo modifiers, a PlayerManager hook and an event handler.

use std::collections::{BTreeMap, HashMap};

use base64::Engine;
use kairo_plugin_api::{
    API_VERSION, EventHandlerRegistration, FilterCreateRequest, FilterInstanceDto,
    FilterProcessRequest, FilterProcessResponse, FilterRegistration, HlsMode, Host,
    InfoModifierRegistration, KairoPlugin, LoadOutcomeDto, OpenStreamDto,
    PlayerManagerHookRegistration, PluginMetadata, PluginRegistrar, ProbeRegistration,
    ProbeRequest, RestInterceptRequestDto, RestInterceptResponseDto, RestRequestDto,
    RestResponseDto, RestRouteRegistration, SourceLoadRequest, SourceOpenRequest,
    SourceRegistration, TrackDto,
};
use serde_json::{Map, Value, json};

#[derive(Default)]
struct DemoPlugin {
    url: Option<String>,
    local_path: Option<String>,
    filters: HashMap<String, f32>,
    next_filter: u64,
    events: Vec<String>,
    host: Option<Host>,
    hooks: Option<Value>,
}

impl KairoPlugin for DemoPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: String::from("kairo-demo"),
            name: String::from("kairo-demo"),
            version: String::from(env!("CARGO_PKG_VERSION")),
            api_version: API_VERSION,
            description: String::from(
                "Reference Rust plugin covering every Kairo plugin capability",
            ),
            capabilities: vec![
                String::from("sources"),
                String::from("mediaContainerProbe"),
                String::from("filters"),
                String::from("restRoutes"),
                String::from("restInterceptors"),
                String::from("infoModifiers"),
                String::from("playerManagerHooks"),
                String::from("eventHandlers"),
            ],
        }
    }

    fn configure(&mut self, config: &Value) -> Result<(), String> {
        self.url = config
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|value| !value.trim().is_empty());
        self.local_path = config
            .get("localPath")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|value| !value.trim().is_empty());
        Ok(())
    }

    fn on_load(&mut self, registrar: &mut PluginRegistrar, host: &Host) -> Result<(), String> {
        let _ =
            host.call("log", json!({ "level": "info", "message": "kairo-demo plugin loaded" }))?;
        self.host = Some(host.clone());
        registrar.register_source(SourceRegistration {
            name: String::from("demo"),
            patterns: vec![String::from("^demo:")],
            search: false,
            fallback: false,
        });
        registrar.register_probe(ProbeRegistration {
            name: String::from("demo-probe"),
            patterns: vec![String::from("^demoprobe:")],
        });
        registrar.register_filter(FilterRegistration {
            name: String::from("demoGain"),
            description: String::from("Demo PCM gain filter"),
        });
        registrar.register_rest_route(RestRouteRegistration {
            method: String::from("GET"),
            path: String::from("/v4/plugins/demo/status"),
            auth: true,
            streaming: false,
        });
        registrar.register_rest_route(RestRouteRegistration {
            method: String::from("GET"),
            path: String::from("/v4/plugins/demo/echo/{name}"),
            auth: false,
            streaming: false,
        });
        registrar.register_rest_interceptor(kairo_plugin_api::RestInterceptorRegistration {
            pattern: String::from("^/v4/(info|plugins/demo/.*)$"),
        });
        registrar.register_info_modifier(InfoModifierRegistration { track: true, playlist: true });
        registrar.register_player_manager_hook(PlayerManagerHookRegistration {
            name: String::from("demo-defaults"),
        });
        registrar.register_event_handler(EventHandlerRegistration {
            name: String::from("demo-events"),
            events: Vec::new(),
        });
        Ok(())
    }

    fn source_load(&mut self, request: SourceLoadRequest) -> Result<LoadOutcomeDto, String> {
        let mut plugin_info = Map::new();
        plugin_info.insert(String::from("demo"), Value::Bool(true));
        let track = TrackDto {
            identifier: request.identifier.clone(),
            title: format!("Demo {}", request.identifier),
            author: String::from("Kairo Demo"),
            length: None,
            is_stream: false,
            is_seekable: true,
            uri: Some(request.identifier.clone()),
            artwork_url: None,
            isrc: None,
            source_name: request.source_name,
            plugin_info,
            user_data: Map::new(),
            source_data: Some(format!("demo-source:{}", request.identifier)),
        };
        Ok(LoadOutcomeDto::Track { track })
    }

    fn source_open(&mut self, request: SourceOpenRequest) -> Result<OpenStreamDto, String> {
        if request.identifier == "demo:local" || request.identifier.starts_with("demo:local") {
            if let Some(path) = &self.local_path {
                return Ok(OpenStreamDto {
                    local_path: Some(path.clone()),
                    ..OpenStreamDto::default()
                });
            }
            return Err(String::from("demo plugin requires config.localPath for demo:local"));
        }
        let url =
            self.url.clone().or_else(|| request.track.uri.clone()).ok_or_else(|| {
                String::from("demo plugin requires config.url for stream playback")
            })?;
        Ok(OpenStreamDto { url: Some(url), local_path: None, headers: BTreeMap::new(), hls: None })
    }

    fn container_probe(&mut self, request: ProbeRequest) -> Result<Option<OpenStreamDto>, String> {
        let candidate = request.uri.as_deref().unwrap_or(&request.identifier);
        if candidate.starts_with("demo:local") {
            return Ok(self
                .local_path
                .clone()
                .map(|path| OpenStreamDto { local_path: Some(path), ..OpenStreamDto::default() }));
        }
        if candidate.starts_with("demoprobe:") {
            return Ok(self.url.clone().map(|url| OpenStreamDto {
                url: Some(url),
                local_path: None,
                headers: BTreeMap::new(),
                hls: None::<HlsMode>,
            }));
        }
        Ok(None)
    }

    fn filter_create(&mut self, request: FilterCreateRequest) -> Result<FilterInstanceDto, String> {
        if request.name != "demoGain" {
            return Err(format!("unknown demo filter {}", request.name));
        }
        let gain = request.config.get("gain").and_then(Value::as_f64).unwrap_or(0.5).clamp(0.0, 4.0)
            as f32;
        self.next_filter = self.next_filter.saturating_add(1);
        let handle = format!("demo-{}", self.next_filter);
        self.filters.insert(handle.clone(), gain);
        Ok(FilterInstanceDto { handle })
    }

    fn filter_process(
        &mut self,
        request: FilterProcessRequest,
    ) -> Result<FilterProcessResponse, String> {
        let gain = *self
            .filters
            .get(&request.handle)
            .ok_or_else(|| format!("unknown filter handle {}", request.handle))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(request.pcm_base64.as_bytes())
            .map_err(|err| format!("invalid pcm: {err}"))?;
        let mut out = Vec::with_capacity(bytes.len());
        for chunk in bytes.as_chunks::<2>().0 {
            let sample = i16::from_le_bytes([chunk[0], chunk[1]]);
            let scaled = (f32::from(sample) * gain).clamp(f32::from(i16::MIN), f32::from(i16::MAX));
            #[allow(clippy::cast_possible_truncation)]
            let value = scaled.round() as i16;
            out.extend_from_slice(&value.to_le_bytes());
        }
        Ok(FilterProcessResponse {
            pcm_base64: base64::engine::general_purpose::STANDARD.encode(out),
        })
    }

    fn filter_destroy(&mut self, handle: &str) {
        self.filters.remove(handle);
    }

    fn rest_handle(&mut self, request: RestRequestDto) -> RestResponseDto {
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/v4/plugins/demo/status") => {
                let server =
                    self.host.as_ref().and_then(|host| host.call("server.info", json!({})).ok());
                RestResponseDto::json(
                    200,
                    &json!({
                        "plugin": "kairo-demo",
                        "filters": self.filters.len(),
                        "events": self.events.len(),
                        "recentEvents": self.events,
                        "hooks": self.hooks,
                        "server": server,
                    }),
                )
            }
            ("GET", path) if path.starts_with("/v4/plugins/demo/echo/") => RestResponseDto::json(
                200,
                &json!({
                    "name": request.params.get("name"),
                    "params": request.params,
                    "query": request.query,
                }),
            ),
            _ => RestResponseDto::text(404, "not found"),
        }
    }

    fn rest_intercept(
        &mut self,
        request: RestInterceptRequestDto,
    ) -> Result<RestInterceptResponseDto, String> {
        let mut response = RestInterceptResponseDto::default();
        if request.phase == "request" {
            let mut updated = request.request;
            updated.headers.insert(String::from("x-demo-interceptor"), String::from("1"));
            response.request = Some(updated);
        } else if let Some(mut reply) = request.response {
            reply.headers.insert(String::from("x-demo-intercepted"), String::from("yes"));
            response.response = Some(reply);
        }
        Ok(response)
    }

    fn modify_track_plugin_info(
        &mut self,
        plugin_info: &Map<String, Value>,
        _track: &Value,
    ) -> Result<Map<String, Value>, String> {
        let mut out = plugin_info.clone();
        out.insert(
            String::from("demo"),
            json!({ "modifiedBy": "kairo-demo", "version": env!("CARGO_PKG_VERSION") }),
        );
        Ok(out)
    }

    fn modify_playlist_plugin_info(
        &mut self,
        plugin_info: &Map<String, Value>,
        _playlist: &Value,
    ) -> Result<Map<String, Value>, String> {
        let mut out = plugin_info.clone();
        out.insert(String::from("demoPlaylist"), Value::Bool(true));
        Ok(out)
    }

    fn player_manager_configure(&mut self, config: &Value) -> Result<Value, String> {
        let result = json!({
            "hook": "demo-defaults",
            "applied": true,
            "kairoVersion": config.get("kairoVersion"),
        });
        self.hooks = Some(result.clone());
        Ok(result)
    }

    fn handle_event(&mut self, event: &str, _data: &Value) {
        if self.events.len() >= 32 {
            self.events.remove(0);
        }
        self.events.push(event.to_owned());
    }
}

kairo_plugin_api::export_plugin!(DemoPlugin);
