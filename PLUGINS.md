# Kairo plugins

Kairo supports two plugin kinds:

1. **Native Rust plugins (v2, recommended)** — ordinary Rust cdylibs (`.so`/`.dylib`/`.dll`) loaded into the
   Kairo process. No JVM, no external RPC; callbacks run in-process with a stable JSON-over-C ABI.
2. **Legacy external processes (v1)** — unchanged `command`/`args`/`env` plugins speaking the stdio
   framing below. Existing plugins such as `examples/plugins/audio-recorder.mjs` keep working as-is.

Both kinds appear in `GET /v4/info` under `plugins`. Native plugins also expose `apiVersion` and
`capabilities`.

## Configuration

```toml
# Scan a directory for native plugins (lib*.so / *.dylib / *.dll)
plugins_dir = "./plugins"

# Or load one native plugin explicitly with its own config table
[[plugins]]
name = "demo"
path = "./plugins/libkairo_plugin_demo.so"
enabled = true
[plugins.config]
localPath = "/music/sample.webm"
url = "https://example.com/stream.mp3"

# Legacy external process plugin (v1 protocol, unchanged)
[[plugins]]
name = "recorder"
command = "node"
args = ["examples/plugins/audio-recorder.mjs"]
[plugins.config]
guildId = "123456789012345678"
output = "audio.pcm"
```

Only run trusted plugins: both kinds run with Kairo's permissions and native plugins share its address space.

## Native Rust plugin API (v2)

Add `kairo-plugin-api` (crate path `crates/plugin-api`) and build a `cdylib`:

```rust
use kairo_plugin_api::{export_plugin, KairoPlugin, PluginMetadata, PluginRegistrar, Host};

#[derive(Default)]
struct MyPlugin;

impl KairoPlugin for MyPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "my-plugin".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            ..PluginMetadata::default()
        }
    }

    fn on_load(&mut self, registrar: &mut PluginRegistrar, host: &Host) -> Result<(), String> {
        host.call("log", serde_json::json!({ "level": "info", "message": "loaded" }))?;
        // registrar.register_source(...), register_filter(...), register_rest_route(...), ...
        Ok(())
    }
}

export_plugin!(MyPlugin);
```

See [`examples/plugins/rust-demo`](examples/plugins/rust-demo) for a complete cdylib that registers
every capability. Build it with `cargo build -p kairo-plugin-demo` (artifact:
`target/debug/libkairo_plugin_demo.so`).

### Lifecycle

`plugin.metadata` → load from `pluginsDir` or `[[plugins]].path` → verify ABI version (2) and
`metadata.apiVersion` → `configure(config)` → `on_load(&mut PluginRegistrar, &Host)` → active →
`on_shutdown()`. A plugin call that returns an error or panics is caught by the host and never crashes
Kairo. Each plugin instance is serialized by the host, so callbacks may mutate plugin state freely.
Callbacks must return promptly; do not block on network or long computations.

### Capabilities and registration

| Registration | Callback methods | Notes |
|---|---|---|
| `SourceRegistration { name, patterns, search, fallback }` | `source.load`, `source.open` | Regex `patterns` match identifiers; `fallback` sources run last. `source.load` returns `LoadOutcomeDto` (track, playlist, search, empty or error); `source.open` returns `OpenStreamDto { url?, localPath?, headers, hls?: "live"\|"vod" }` for Kairo's shared decoder. |
| `ProbeRegistration` | `container.probe` | `MediaContainerProbe` equivalent: inspect an identifier/URI and optionally return `OpenStreamDto` for formats Kairo should probe. |
| `FilterRegistration { name }` | `filter.create`, `filter.process`, `filter.destroy` | Clients enable it with `filters.pluginFilters[name]` on player PATCH. PCM is base64 `s16le`, 48 kHz stereo, one 20 ms frame per call. Errors pass audio through unchanged. |
| `RestRouteRegistration { method, path, auth, streaming }` | `rest.handle` | Paths support `{param}` segments and a trailing `*`/`{*rest}` wildcard. `auth = true` requires the normal `Authorization` header; `auth = false` routes are public. Conflicting routes are skipped with a warning. `RestRequestDto` carries `method, path, query, headers, params, bodyBase64`; reply with `RestResponseDto { status, headers, bodyBase64 }`. |
| `RestInterceptorRegistration { pattern }` | `rest.intercept` | Regex matched against request paths. Runs for `"request"` (mutate request or short-circuit with a response) and `"response"` (mutate response) phases on Kairo REST and plugin routes. |
| `InfoModifierRegistration { track, playlist }` | `info.modifyTrack`, `info.modifyPlaylist` | Returned map entries are merged into track/playlist `pluginInfo`. Plugin sources also get a payload codec so `pluginInfo` and opaque `sourceData` survive track encoding/decoding. |
| `PlayerManagerHookRegistration { name }` | `playerManager.configure` | AudioPlayerManagerConfiguration equivalent; invoked once at load with `{ kairoVersion, hooks }`. |
| `EventHandlerRegistration { name, events }` | `event.handle` | Empty `events` subscribes to all events. |

### Event names

Events are delivered off the async runtime with `data` containing `sessionId` and, for player events,
`guildId`:

- `websocket.open` — `{ sessionId, userId, resumed }`
- `websocket.messageOut` — `{ sessionId, message }` (outgoing JSON text frame)
- `socketContext.paused`, `socketContext.destroyed` — `{ sessionId }`
- `player.new`, `player.destroy` — `{ sessionId, guildId }`
- `track.start` — `{ sessionId, guildId, track, position }`
- `track.end` — `{ sessionId, guildId, track, reason }`
- `track.exception` — `{ sessionId, guildId, track, message }`
- `track.stuck` — `{ sessionId, guildId, track, position, thresholdMs }`
- `track.update` — `{ sessionId, guildId, position, connected, ping }`

### Host calls

Plugins reach real Kairo state from `Host::call(method, params)`:

| Method | Parameters | Result |
|---|---|---|
| `log` | `{ level, message }` | `null` — routed through Kairo's tracing/logging config |
| `server.info` | `{}` | version + loaded plugins |
| `server.stats` | `{}` | session/player/stream counts |
| `session.list` / `session.get` | `{}` / `{ sessionId }` | open sessions and players |
| `player.get` / `player.list` | `{ sessionId, guildId }` / `{ sessionId }` | player snapshot(s) |
| `player.create` / `player.update` | `{ sessionId, guildId, encodedTrack?\|identifier?, paused?, volume?, position?, endTime?, stop? }` | creates/updates the real player |
| `player.play` | `{ sessionId, guildId, encodedTrack?\|identifier?, startTime?, endTime?, pause? }` | loads track through Kairo sources and plays |
| `player.stop` / `player.seek` / `player.setPaused` / `player.setVolume` / `player.destroy` | player key + `position`/`paused`/`volume` | operates on the real player |
| `media.stream.create` | `{ encodedTrack?\|identifier?, publicBase? }` | `{ id, url, format, expiresAt }` |
| `media.stream.get` / `media.stream.list` / `media.stream.delete` | `{ id, publicBase? }` / `{ publicBase? }` / `{ id }` | stream descriptor(s) / deletion flag |

## MediaStream (headless WebM/Opus)

MediaStream turns a track into a token-protected WebM/Opus HTTP stream without a fake guild or private
WebSocket session. Bots (for example Fluxer voice bridges) can hand the URL straight to their voice
transport (LiveKit, FFmpeg, etc.).

| Request | Auth | Result |
|---|---|---|
| `POST /v4/streams` with `{ "encodedTrack": "..." }` or `{ "identifier": "..." }` (optional `publicBase`) | normal `Authorization` | `201` `{ id, url, format: "webm/opus", expiresAt }` |
| `GET /v4/streams` | normal `Authorization` | `{ streams: [...active...] }` |
| `GET /v4/streams/{id}` | normal `Authorization` | stream descriptor (`404` when gone) |
| `DELETE /v4/streams/{id}` | normal `Authorization` | `204`, stops the producer and closes consumers |
| `GET /v4/streams/{id}/audio?token=...` | stream token in query (no password) | `200 audio/webm` stream |

The producer is started on first subscribe: Kairo decodes with Songbird/Symphonia, resamples to 48 kHz
stereo if needed, encodes 20 ms Opus frames, muxes a streaming WebM container (EBML header, Info, Tracks
with `OpusHead` CodecPrivate, one Cluster/SimpleBlock per frame) and paces output on a 20 ms clock.
Each consumer has a bounded queue (~1.9 s); a slow consumer is disconnected and counted rather than
blocking the producer. Streams support multiple concurrent consumers, expire after 1 hour unless deleted,
end when the track ends, and end 30 seconds after the last consumer disconnects.

`url` is absolute when `publicBase` is supplied or when the request carries a `Host` header (respecting
`X-Forwarded-Proto`). A relative URL is returned only when no base can be derived.

### Metrics

`/metrics` exposes `kairo_plugin_loaded` (plugin/version/capabilities),
`kairo_plugin_streams_active`, `kairo_plugin_streams_created_total`, `kairo_plugin_stream_frames_total`,
`kairo_plugin_stream_backpressure_total`, `kairo_plugin_streams_dropped_total`,
`kairo_plugin_rest_requests_total` and `kairo_plugin_rest_errors_total`.

## Audio tap and passthrough

Kairo installs the Songbird audio tap permanently but `AudioTap::is_active()` is driven by the
subscription registry (legacy v1 `audio.subscribe`). With no subscriber the tap is inactive and the
mixer keeps upstream's zero-copy Opus passthrough; with a subscriber the mixed PCM path runs and tapped
frames are published. An active subscription also keeps the mixer alive without a Discord voice connection.

## Legacy external process plugins (v1, unchanged)

```toml
[[plugins]]
name = "recorder"
command = "node"
args = ["examples/plugins/audio-recorder.mjs"]
enabled = true
env = { OUTPUT = "audio.pcm" }
[plugins.config]
guildId = "123456789012345678"
output = "audio.pcm"
```

Each plugin has a unique name. `command` is executed directly with `args` and `env`; `config` is sent
in the `init` message.

### Framing

Communication happens over the plugin's stdin (host to plugin) and stdout (plugin to host). Every frame is:

| Bytes | Content |
|-------|---------|
| 0-3 | payload length, big-endian `u32`, including the kind byte |
| 4 | frame kind: `0` JSON control, `1` PCM audio (host to plugin only) |
| 5- | payload |

Plugin stdout is reserved for frames; write diagnostics to stderr (logged at debug level).

### Control messages (JSON)

Host to plugin:

- `{"type":"init","protocol":1,"name":"…","kairoVersion":"…","audio":{"codec":"pcm_s16le","sampleRate":48000,"channels":2,"frameDurationMs":20},"config":{…}}`
- `{"type":"shutdown"}`

Plugin to host:

- `{"type":"ready","version":"1.0.0","capabilities":["audio"]}`
- `{"type":"log","level":"info","message":"…"}`
- `{"type":"audio.subscribe","guildId":"123"}` — omit `guildId` or use `null`/`"all"` for every guild
- `{"type":"audio.unsubscribe","guildId":"123"}` — omit `guildId` to clear all subscriptions

### Audio frames

Kind `1` frames are sent at 20 ms intervals while a subscribed guild is playing and are never sent for
silence:

- bytes 0-7: guild id, big-endian `u64`
- bytes 8-: interleaved `s16le` PCM, 48 kHz, 2 channels (3,840 bytes for a full frame)

A plugin that falls behind drops older frames rather than blocking the mixer.

### Example

[`examples/plugins/audio-recorder.mjs`](examples/plugins/audio-recorder.mjs) writes the subscribed
guild's PCM to a raw file suitable for `ffplay -f s16le -ar 48000 -ac 2 audio.pcm`.
