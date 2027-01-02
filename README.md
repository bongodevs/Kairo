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
- ✓ Gaana (`gnsearch:`), SoundCloud (`scsearch:`), Bandcamp (`bcsearch:`), Audius (`ausearch:`), Mixcloud (`mcsearch:`), Twitch
- ✓ Bilibili, TikTok, Instagram, Reddit, Twitter/X, Vimeo, Telegram, HTTP

Disabled until configured:

- Audiomack (`amksearch:`) — `consumerKey` / `consumerSecret` ([audiomack.com/developers](https://www.audiomack.com/developers))
- Qobuz (`qbsearch:`, `qbisrc:`) — `userToken` ([qobuz.com](https://www.qobuz.com))
- Yandex Music (`ymsearch:`) — `token` ([music.yandex.ru](https://music.yandex.ru))
- VK Music (`vksearch:`) — `accessToken` ([vk.com](https://vk.com))
- Local files — set `local = true` in `[kairo.sources]`

### JioSaavn migration

JioSaavn requires [kairo-sources-plugin 0.1.0-beta](https://github.com/bongodevs/kairo-sources-plugin/releases/tag/0.1.0-beta) (ABI 3.0). This pre-release contains JioSaavn only. **Gaana remains built into Kairo and is absent from the plugin.** Downloads are available for Linux x86_64, Linux ARM64 and Windows x86_64. **There is no macOS build.** If you need JioSaavn on macOS, keep the previous Kairo build with the built-in provider.

Before upgrading, download the matching `.kai` and `.kai.sha256` files. Verify the SHA-256 checksum before renaming the library. Stop Kairo, install the verified file as `plugins/sources.kai` in the server working directory, set `KAIRO_JIOSAAVN_SECRET_KEY` to your authorized eight-byte key and add this entry. After restarting, check `/v4/info` for `sources` version `0.1.0-beta` in `plugins` and `jiosaavn` in `sourceManagers`.

```toml
[[plugin]]
name = "sources"

[plugin.config.jiosaavn]
mirror = false
```

Remove `source:jiosaavn` from old `replaces` lists. It still works with a warning. Move `endpoint`, `artistTopTracks` and any explicit `secretKey` from `[sources.jiosaavn]` to the plugin table. Kairo never copies credentials automatically. Keep proxy policy under `[sources.jiosaavn.proxy]`. An explicit `false` for `kairo.sources.jiosaavn` or `sources.jiosaavn.enabled` still disables the provider.

Use `mirror = false` to retain direct playback and let other providers use `jssearch:` as a mirror. With `mirror = true`, full tracks use other mirrors and `directFallback = true` opts into a direct retry. Previews stay direct. An absent or mirroring provider cannot serve as a mirror backend. Without the plugin saved tracks still decode, but JioSaavn playback and loads require reinstalling the plugin or rolling back Kairo.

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
