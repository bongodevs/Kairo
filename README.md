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

Configured in [`config.toml`](config.toml) (`✓` enabled by default, `🔑` requires keys/opt-in):

- ✓ **YouTube** (`ytsearch:`, `ytmsearch:`) — via external [`kairo-yt-resolver`](config.toml#L60-L65) (`SABR`, `HLS`, `CDN`)
- ✓ **JioSaavn** (`jssearch:`, `jsrec:`) & **Gaana** (`gnsearch:`) — direct streams (add keys in `config.toml` for full encryption)
- ✓ **Spotify** (`spsearch:`, `sprec:`) & **Apple Music** (`amsearch:`) — auto token + ISRC mirror playback ([Spotify `spDc`](https://open.spotify.com) optional)
- ✓ **Deezer** (`dzsearch:`, `dzisrc:`) — mirror playback by default, or direct Blowfish with `arls` / `keysApi`
- ✓ **Tidal** (`tdsearch:`), **Pandora** (`pdsearch:`), **Amazon Music** (`azsearch:`) — mirror playback (`[sources.tidal].token` needed for search)
- ✓ **SoundCloud** (`scsearch:`), **Bandcamp** (`bcsearch:`), **Audius** (`ausearch:`), **Mixcloud** (`mcsearch:`), **Twitch** — work out of the box
- ✓ **Bilibili**, **TikTok**, **Instagram**, **Reddit**, **Twitter/X**, **Vimeo**, **Telegram** — public link extractors (`http = true`)
- 🔑 **Audiomack** (`amksearch:`) — needs OAuth keys ([Audiomack Developer](https://www.audiomack.com/developers))
- 🔑 **Qobuz** (`qbsearch:`, `qbisrc:`), **Yandex Music** (`ymsearch:`), **VK Music** (`vksearch:`) — need your own user token
- 🔑 **Local** (`local = false`) — set `local = true` in `[kairo.sources]` for local audio files

Metadata-only sources resolve playback through `[sources].mirrors` (`%ISRC%`, `%QUERY%`; see [`config.toml`](config.toml#L49-L53)).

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
