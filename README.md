# Kairo

[![License](https://img.shields.io/github/license/bongodevs/Kairo?style=for-the-badge)](LICENSE)

Kairo is a pure-Rust audio node for Discord bots compatible with the Lavalink v4 REST and WebSocket protocol. Existing Lavalink v4 clients can connect directly using the node address and configured password.

- Pure-Rust audio and voice pipeline: pure-Rust Opus (`opus-rs`), pure-Rust TLS (`rustls-rustcrypto`), and Discord DAVE end-to-end encryption (`davey`)
- Built-in audio sources (`crates/sources`), mirror fallback engine, DSP filters (`crates/filter`), crossfade/gapless transitions, route planner, and optional Prometheus metrics
- Custom pure-Rust Songbird driver submodule at [`crates/songbird`](crates/songbird)

## Workspace Layout

- `kairo` (`src/`) — REST/WebSocket server, player registry, crossfade scheduler, telemetry, and configuration
- [`crates/core`](crates/core) — Track/playlist models, binary track codecs, and core protocol types
- [`crates/filter`](crates/filter) — Real-time DSP filters (`volume`, `equalizer`, `karaoke`, `timescale`, `tremolo`, `vibrato`, `rotation`, `distortion`, `channelMix`, `lowPass`, `highPass`, `biquad`, `cutoffLowPass`, `echo`, `normalization`)
- [`crates/sources`](crates/sources) — Built-in music, creator, live-stream, and social media extractors plus mirror resolution and `keysApi` leasing
- [`crates/songbird`](crates/songbird) — Pure-Rust Songbird voice driver fork with filter hooks and mixer crossfade

## Built-in Sources

All sources live in [`crates/sources`](crates/sources) and are configured in [`config.toml`](config.toml):

| Source | Prefixes / URLs | Playback | Notes / Optional Config |
| --- | --- | --- | --- |
| `youtube` | `ytsearch:`, `ytmsearch:`, YouTube / YT Music URLs, video/playlist IDs | Direct CDN, HLS, SABR | External `kairo-yt-resolver` (`resolverUrl`, `apiToken`, `KAIRO_YT_RESOLVER_URL` / `KAIRO_YT_RESOLVER_TOKEN`) |
| `jiosaavn` | `jssearch:`, `jsrec:`, `jsprev:`, `jiosaavn.com` | Direct AES-CBC CDN | Optional `secretKey` / `secretKeyIv` for direct streams |
| `gaana` | `gnsearch:`, `gaana.com` | Direct / HLS AES-CBC | Optional `streamKey` / `streamIv` |
| `spotify` | `spsearch:`, `sprec:`, `spprev:`, `open.spotify.com`, `spotify:` | Mirrors (direct previews) | Auto embed token + `spclient` ISRC lookup; optional `spDc` |
| `applemusic` | `amsearch:`, `amprev:`, `music.apple.com` | Mirrors (direct previews) | Auto storefront token or `mediaApiToken` |
| `deezer` | `dzsearch:`, `dzisrc:`, `dzrec:`, `dzprev:`, `deezer.com`, `deezer.page.link` | Blowfish-CBC or mirror fallback | Needs `masterDecryptionKey` + `arls`/`[sources.keysApi]` for direct streams; `mirrorFallback = true` |
| `tidal` | `tdsearch:`, `tdrec:`, `tidal.com` | Mirrors | Optional `token` (required by Tidal for search; public track/album metadata works unauthenticated) |
| `pandora` | `pdsearch:`, `pdrec:`, `pandora.com` | Mirrors | Anonymous auth + optional `csrfToken` |
| `amazonmusic` | `azsearch:`, `music.amazon.*` | Mirrors | Metadata only |
| `soundcloud` | `scsearch:`, `soundcloud.com`, `on.soundcloud.com` | HLS (Opus/AAC/MP3) / MP3 | Auto `client_id` discovery + `track_authorization` support |
| `qobuz` | `qbsearch:`, `qbisrc:`, `qbrec:`, `qobuz.com` | Direct CDN | Disabled by default; requires `userToken` |
| `yandexmusic` | `ymsearch:`, `ymrec:`, `music.yandex.*` | Direct CDN | Disabled by default; requires `token` |
| `vkmusic` | `vksearch:`, `vkrec:`, `vk.com` | Direct / HLS | Disabled by default; requires `accessToken` |
| `bandcamp` | `bcsearch:`, `*.bandcamp.com/{track,album}` | Direct MP3 CDN | Autocomplete search + `data-tralbum` page parsing |
| `audiomack` | `amksearch:`, `audiomack.com` | Direct / HLS | Disabled by default; requires `consumerKey` + `consumerSecret` (or env vars) |
| `audius` | `ausearch:`, `audius.co` | Direct CDN | Public Audius read & stream API (`appName`) |
| `mixcloud` | `mcsearch:`, `mixcloud.com` | HLS / HTTP | REST + GraphQL metadata with XOR stream decryption |
| `twitch` | `twitch.tv/<channel>` | Live HLS | Lazy `Client-ID` / `X-Device-ID` bootstrap, `audio_only` stream priority |
| `bilibili` | `bilibili.com/video/{BV,av}`, `b23.tv` | DASH audio / MP4 | `buvid3`/`buvid4` cookie bootstrap (`spi`), single-part / `?p=N` |
| `tiktok` | `tiktok.com/@user/video/...`, `vm.tiktok.com` | Direct media | Subject to regional access |
| `instagram` | `instagram.com/{p,reel,reels,tv}/...` | Direct video | Public logged-out embed / GraphQL posts |
| `reddit` | `reddit.com/r/.../comments/...`, `redd.it/...` | Direct audio / DASH / HLS | Public audio posts and `v.redd.it` audio tracks |
| `twitter` | `x.com/<user>/status/...`, `twitter.com/...` | Direct MP4 / HLS | Public video tweets |
| `vimeo` | `vimeo.com/<id>` | Progressive MP4 / HLS audio | Public video pages |
| `telegram` | `t.me/<channel>/<message>` | Direct CDN media | Public channel video/voice posts |
| `http` / `local` | Generic `http(s)://` URLs and local file paths | Direct stream | `http = true`, `local = false` by default in `[kairo.sources]` |

Metadata-only sources (`spotify`, `applemusic`, `tidal`, `pandora`, `amazonmusic`, plus `deezer` without credentials or on `mirrorFallback = true`) resolve playable streams through `[sources].mirrors`:

```toml
[sources]
mirrors = ['ytsearch:"%ISRC%"', "ytsearch:%QUERY%", "jssearch:%QUERY%"]
# Optional Deezer ISRC mirror (requires `masterDecryptionKey` + `arls`/`keysApi`):
# mirrors = ["dzisrc:%ISRC%", 'ytsearch:"%ISRC%"', "ytsearch:%QUERY%", "jssearch:%QUERY%"]
```

## Build from source

`rust-toolchain.toml` pins the Rust toolchain components. Make sure the `crates/songbird` submodule is initialized:

```sh
git submodule update --init --recursive
cargo build --release
```

The binary lands at `target/release/kairo`. Run the formatting, lint, and test checks with:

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

Kairo loads configuration from the first CLI argument, then `KAIRO_CONFIG`, then `config.local.toml`, then `config.toml` (falling back to built-in defaults if none exist). Keep tokens, decryption keys, and secrets in `config.local.toml` or environment variables rather than `config.toml`.

Once running, verify the node info endpoint using the password from `[kairo].password`:

```sh
curl -H 'Authorization: youshallnotpass' http://localhost:2333/v4/info
```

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
