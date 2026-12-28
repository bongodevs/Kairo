# Kairo plugins

Kairo can run external plugin processes that receive mixed audio from players,
including players with no Discord voice connection. Plugins are ordinary
executables or scripts; they do not need to be written in Rust.

## Configuration

```toml
[[plugins]]
name = "recorder"
command = "node"
args = ["examples/plugins/audio-recorder.mjs"]
# enabled = true
env = { OUTPUT = "audio.pcm" }

[plugins.config]
guildId = "123456789012345678"
output = "audio.pcm"
```

Each plugin has a unique lowercase name (letters, digits and dashes are
recommended). `command` is executed directly with `args` and `env`. The
`config` table is sent to the plugin in the `init` message. A plugin process
runs with the same permissions as Kairo; only run trusted plugins.

Loaded plugins and their reported versions appear in `GET /v4/info` under
`plugins`.

## Framing

Communication happens over the plugin's stdin (host to plugin) and stdout
(plugin to host). Every frame is:

| Bytes | Content |
|-------|---------|
| 0-3 | payload length, big-endian `u32`, including the kind byte |
| 4 | frame kind: `0` JSON control, `1` PCM audio (host to plugin only) |
| 5- | payload |

The plugin's stdout is reserved for frames. Write diagnostics to stderr (Kairo
logs stderr lines at debug level).

## Control messages (JSON)

Host to plugin:

- `{"type":"init","protocol":1,"name":"…","kairoVersion":"…","audio":{"codec":"pcm_s16le","sampleRate":48000,"channels":2,"frameDurationMs":20},"config":{…}}`
- `{"type":"shutdown"}`

Plugin to host:

- `{"type":"ready","version":"1.0.0","capabilities":["audio"]}`
- `{"type":"log","level":"info","message":"…"}`
- `{"type":"audio.subscribe","guildId":"123"}` — omit `guildId` or use `null`/`"all"` for every guild
- `{"type":"audio.unsubscribe","guildId":"123"}` — omit `guildId` to clear all subscriptions

## Audio frames

Kind `1` frames are sent at 20 ms intervals while a subscribed guild is
playing and are never sent for silence:

- bytes 0-7: guild id, big-endian `u64`
- bytes 8-: interleaved `s16le` PCM, 48 kHz, 2 channels (3,840 bytes for a full frame)

Kairo installs an audio tap on the mixer only when a plugin has subscribed, so
unused plugins add no per-frame conversion cost. A player with an active audio
subscription keeps mixing even without a Discord voice connection. A plugin
that falls behind drops older frames rather than blocking the mixer.

## Example

[`examples/plugins/audio-recorder.mjs`](examples/plugins/audio-recorder.mjs)
writes the subscribed guild's PCM to a raw file suitable for:
`ffplay -f s16le -ar 48000 -ac 2 audio.pcm`.
