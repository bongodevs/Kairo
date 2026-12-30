# Kairo

[![License](https://img.shields.io/github/license/bongodevs/Kairo?style=for-the-badge)](LICENSE)

> Lavalink v4 compatible Discord audio node written in pure Rust

<p align="center">
  <img src="assets/logo.png" alt="Kairo" width="260" />
</p>

Kairo implements the Lavalink v4 REST and WebSocket protocol, so existing Lavalink-compatible clients can connect using the node's address and password.

- Pure-Rust audio and voice path: `opus-rs` Opus, `rustls-rustcrypto` TLS, and `davey` Discord DAVE E2EE (zero C dependencies in the audio/voice pipeline)
- Built-in sources, DSP filters (`volume`, `equalizer`, `karaoke`, `timescale`, `tremolo`, `vibrato`, `rotation`, `distortion`, `channelMix`, `lowPass`, `highPass`, `biquad`, `cutoffLowPass`, `echo`, `normalization`), crossfade/gapless playback, route planner, and Prometheus `/metrics`
- Workspace crates: `kairo` ([`src/`](src)), [`crates/core`](crates/core), [`crates/filter`](crates/filter), [`crates/sources`](crates/sources), and our Songbird fork [`bongodevs/songbird`](https://github.com/bongodevs/songbird) at [`crates/songbird`](crates/songbird)

## Why this exists

Kairo started as a hobby project. We wanted more control over the audio node we use, so we decided to build our own.

We have a lot of respect for Lavalink and the people behind it. The protocol and ecosystem it built gave us a solid foundation to work from. Without Lavalink, Kairo probably wouldn't exist.

Kairo isn't here to replace Lavalink. It's simply our own take on the problem, built because we wanted to learn, experiment, and make something of our own.

## Sources

Enabled in [`config.toml`](config.toml) by default:

- ✓ YouTube (`ytsearch:`, `ytmsearch:`) — resolved through [`kairo-yt-resolver`](https://github.com/bongodevs/kairo-yt-resolver) (`SABR`, `HLS`, `CDN`; set `[sources.youtube].resolverUrl` or `KAIRO_YT_RESOLVER_URL`)
- ✓ Spotify (`spsearch:`, `sprec:`), Apple Music (`amsearch:`), Tidal (`tdsearch:`), Pandora (`pdsearch:`), Amazon Music (`azsearch:`) — metadata + mirror playback
- ✓ Deezer (`dzsearch:`, `dzisrc:`) — plays via mirrors, or direct Blowfish with `masterDecryptionKey` and `arls` / `[sources.keysApi]`
- ✓ JioSaavn (`jssearch:`), Gaana (`gnsearch:`), SoundCloud (`scsearch:`), Bandcamp (`bcsearch:`), Audius (`ausearch:`), Mixcloud (`mcsearch:`), Twitch
- ✓ Bilibili, TikTok, Instagram, Reddit, Twitter/X, Vimeo, Telegram, HTTP

Disabled until configured:

- Audiomack (`amksearch:`) — `consumerKey` / `consumerSecret` ([audiomack.com/developers](https://www.audiomack.com/developers))
- Qobuz (`qbsearch:`, `qbisrc:`) — `userToken` ([qobuz.com](https://www.qobuz.com))
- Yandex Music (`ymsearch:`) — `token` ([music.yandex.ru](https://music.yandex.ru))
- VK Music (`vksearch:`) — `accessToken` ([vk.com](https://vk.com))
- Local files — set `local = true` in `[kairo.sources]`

## Build from source

`rust-toolchain.toml` pins the Rust components the checks need. Pull the [`crates/songbird`](https://github.com/bongodevs/songbird) submodule and build:

```sh
git submodule update --init --recursive
cargo build --release
```

The binary lands at `target/release/kairo`. Run the workspace checks with:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Run the node

```sh
cp config.toml config.local.toml   # optional local overrides, ignored by git
cargo run --release
```

If you enable YouTube, run [`kairo-yt-resolver`](https://github.com/bongodevs/kairo-yt-resolver) alongside Kairo (`resolverUrl = "http://127.0.0.1:8787"` by default).

Kairo reads the config path from the first command-line argument, then `KAIRO_CONFIG`, then the first file that exists of `config.local.toml` and `config.toml`. Missing files fall back to the built-in defaults, so the node starts and logs that it is running unconfigured.

Point your client at `http://<host>:2333` and use the password from `[kairo].password`. For a quick check:

```sh
curl -H 'Authorization: youshallnotpass' http://localhost:2333/v4/info
```

## Plugins

Kairo supports in-process Rust plugins (cdylibs, no JVM) covering sources, container probes, filters,
custom REST routes/interceptors, track/playlist `pluginInfo` modifiers, player/session/server handles,
event hooks and the headless WebM/Opus `/v4/streams` MediaStream API. The original external process
plugin protocol (v1) remains fully supported, so [`examples/plugins/audio-recorder.mjs`](examples/plugins/audio-recorder.mjs)
keeps working unchanged. See [`PLUGINS.md`](PLUGINS.md), the reference plugin
[`examples/plugins/rust-demo`](examples/plugins/rust-demo), and the config snippet in [`config.toml`](config.toml).

## Configuration

[`config.toml`](config.toml) documents every setting: `[sources].mirrors` (`%ISRC%`, `%QUERY%`, plus optional `dzisrc:%ISRC%`), `[sources.keysApi]` (`KAIRO_KEYS_API_URL` / `KAIRO_KEYS_API_TOKEN`), `[crossfade]`, `[kairo.ratelimit]`, and `[metrics.prometheus]`. Keep secrets in `config.local.toml` (ignored by git, wins over `config.toml`) or environment variables.

## License

Kairo is MIT licensed; see [LICENSE](LICENSE). Notice information is in [NOTICES.md](NOTICES.md).

## Star History

<a href="https://www.star-history.com/?type=date&legend=top-left&repos=bongodevs%2FKairo">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=bongodevs%2FKairo&type=date&theme=dark&legend=top-left" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/chart?repos=bongodevs%2FKairo&type=date&theme=light&legend=top-left" />
    <img alt="Star History Chart" src="https://api.star-history.com/chart?repos=bongodevs%2FKairo&type=date&theme=dark&legend=top-left" />
  </picture>
</a>
