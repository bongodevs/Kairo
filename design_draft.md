# Native plugins for Kairo

Design draft · [dev 936ac70](https://github.com/bongodevs/Kairo/tree/936ac70) · [plugin-systam d65f2bd](https://github.com/bongodevs/Kairo/tree/d65f2bd)

**Register plugins once at startup. Keep playback on the existing path.** The target core has seven audio sources. Move the other providers to [kairo-sources-plugin](https://github.com/bongodevs/kairo-sources-plugin) in tested batches. The no-plugin parity checks in 1a and 1b describe the baseline before removals. After each cutover a server without plugins retains the remaining built-ins, track decoding, routes, filters, voice and Opus passthrough. It cannot play tracks owned by an absent provider. Keep discovery idle when there are no entries and no directory. No implicit download or installation.

## What to keep small

- Restore one independent `crates/kairo-plugin-api` with the old host and SDK features. Only the server and plugin authors depend on it. Keep the loader's safe interface and typed Rust SDK over `abi_stable` and `async-ffi`.
- In `src/plugins`, load configured libraries, validate their registrations and retain their owners until shutdown. Give existing subsystems small adapters. Resolve names once. No second source registry, generic service framework or per-call manager lookup.
- Reuse `SourceRegistry`, `TrackCodecs`, `LyricsRegistry`, the outbound media policy, Axum, player operations and `KairoFilterChain`. Keep HTTP playback, mirrors, decoding, pacing and voice in Kairo. Leave Songbird and its SDK-free filter trait alone.
- Omit live library swaps, a file watcher, a reload endpoint, placeholder audio and a duplicate mirror engine. No audio tap or `/v4/streams`. Neither rejected PR supplies implementation code.
- Add each adapter with its PR. Limit files to 500 lines including tests. Split by responsibility when needed. Keep `unsafe` out of `src/` and the engine crates. Record SDK-only exceptions and dependency reasons in PROJECT with the relevant PR.

## Verified constraints

The [old ABI](https://github.com/bongodevs/Kairo/blob/d65f2bd/crates/kairo-plugin-api/src/abi.rs) is version 2. The plugin object exports load, open and shutdown. Its manifest registers sources only. The [old runtime](https://github.com/bongodevs/Kairo/tree/d65f2bd/src/plugins) implements checksum verification, staging, startup quarantine, a breaker and hot replacement. Its adapters target the older player layout. The [old config](https://github.com/bongodevs/Kairo/blob/d65f2bd/src/config/plugins.rs) resolves local files by name and allows a missing release checksum by opt-in.

The old workspace enables Rustls `ring` and installs its provider in main. Hashing uses `sha2`. Keep dev's `rustls-rustcrypto` provider, `rustls-no-provider` client and `sha2`. Verify active features for the server and SDK builds. A lockfile entry alone does not prove a provider is linked.

### Why require a restart?

The [old host](https://github.com/bongodevs/Kairo/blob/d65f2bd/crates/kairo-plugin-api/src/host.rs) calls [lib_header_from_path in abi_stable 0.11.3](https://docs.rs/abi_stable/0.11.3/src/abi_stable/library/root_mod_trait.rs.html#287-313). It deliberately retains the library for the process lifetime. There is no supported safe unload through this API. The old slot swaps an instance, drains callers and tries to shut the old instance down. Its code stays mapped. A stuck instance can also remain allocated.

**Binary, configuration and registration changes require a restart.** Stage the new file for the next start. Restart reclaims old mappings and avoids generation tracking for callbacks and live filters. Keep the last verified artifact for manual rollback. Never force an unload.

## Operator configuration

### Smallest configuration

No configuration is needed for startup discovery. Relative directories and local paths resolve from the config file's directory. Put a trusted source plugin in `plugins/catalog.kai`. The smallest explicit entry loads the same file and takes precedence over discovery.

```toml
[[plugin]]
name = "catalog"
```

Build the example with `cargo build --locked -p catalog`. On Linux copy `target/debug/libcatalog.so` to `plugins/catalog.kai` and restart. Try `/v4/loadtracks?identifier=catalog:preview`. The example uses illustrative media URLs. Set `url` in `[plugin.config]` to play your own HTTP audio. Use `mirror = true` for host mirroring and `directFallback = true` to opt into direct retry.

### Full configuration

The optional `[plugins]` section below shows the defaults. The first entry works in Phase 1a. The second illustrates later phases. Phase 1a rejects `replaces` and supports only sources and HTTP. Source replacement starts in 1b and lyrics replacement in 2.

```toml
[plugins]
directory = "plugins"
autoScan = true
httpTimeoutMs = 5000

[[plugin]]
name = "catalog"
enabled = true
repo = "example/catalog"
tag = "v1.2.0"
capabilities = ["sources", "http"]

[plugin.config]
region = "IN"

[[plugin]]
name = "extras"
enabled = true
path = "local/extras.kai"
capabilities = ["lyrics", "probes", "pluginInfo", "events", "routes",
                "interceptors", "player", "session", "server", "filters"]
replaces = ["lyrics:lrclib"]
interceptPaths = ["GET /v4/loadtracks", "PATCH /v4/sessions/{session_id}/players/{guild_id}"]
```

- Only a unique lowercase `name` is required. `enabled` defaults to true. With no origin, load `<directory>/<name>.kai`. Override it with either `repo` plus pinned `tag` or a local `path` relative to the config file. Reject mixed or incomplete origins. `capabilities`, `replaces`, `interceptPaths` and `[plugin.config]` are optional. Omitted replacements, paths and plugin settings are empty. Reserve disabled names and paths before scanning. Never fetch or execute disabled entries. Pass only that entry's config to the plugin and redact it from diagnostics.
- Treat an explicit capability list as exhaustive. In the example, extras has no host HTTP access. If omitted, grant only declared sources, lyrics and probes, plus HTTP when at least one of those is active. Other capabilities, including HTTP by itself, require explicit grants. Reject unknown grants and missing required capabilities before initialization. Check permissions again on each host call.
- At startup, `autoScan` defaults to true. Scan regular top-level `.kai` files in sorted order after explicit entries. Skip symlinks, managed downloads, staging files and explicit names or canonical paths. Warn **unpinned** with file and digest before loading. Grant only sources and HTTP, no replacements or interceptors. Ignore optional extras and skip incompatible candidates with a diagnostic.
- Plugins run trusted native code in the server process. Loading can itself execute code. Grants control Kairo APIs and registration only. Native code can access the OS directly. Install only trusted builds.

## ABI contract

Start a new **3.0** contract for the changed initialization and capability model. Reject old ABI 2 binaries cleanly and require a rebuild. Encoded tracks have a separate compatibility contract.

1. Freeze the root prefix with ABI major, minimum host minor, manifest, initialization, async request and shutdown. Keep a matching host request interface. Keep typed SDK methods over bounded JSON messages for control operations. Derive caller identity from the host handle. No Rust trait objects, Tokio handles or server structs cross the native boundary directly.
2. Require matching major and a host minor at least as high as the plugin's minimum. A newer host accepts older compatible plugins. Negotiate optional operations from the manifest. Return unsupported for absent optional operations. Reject missing required operations before init.
3. Minor releases may add optional operations, defaulted fields and optional trailing prefix fields with checked access. Preserve existing field order, meanings, ownership and error semantics. Breaking changes require a new major. Keep the root module's package compatibility version stable within an ABI major, independent of SDK release numbers. Retain the loader's layout and version checks.
4. Add the raw filter table as an optional prefix extension in PR 5. A source plugin built against 3.0 never needs that field. Never pass PCM through the async interface.

## Plugin infrastructure in six pull requests

### 1a. SDK, config, loading and additive sources

**Reviewed on Linux x86_64.** With no plugins, local WAV loading, encoded bytes and decoding matched dev. The info response matched after excluding build and Git metadata. See [the catalog walkthrough](examples/catalog/README.md) for Discord playback.

**Compatibility fixture.** Keep `examples/catalog/abi-3.0` frozen at the SDK and catalog sources from `9a562c8`. CI checks the inputs against SHA256SUMS. The workspace test builds them with their own lockfile and target directory, loads the result on the current host, round-trips a track, opens a loopback WAV and checks shutdown and the unchanged binary digest. A future SDK needs its own fixture. The current host still speaks 3.0. Cross-minor binary testing waits for 3.1.

**Review findings.** The first test depended on local artifacts and release downloads lacked a server fixture. Loopback tests now cover a verified release, a cache hit, bad checksum, oversized stream and missing asset or checksum. The review also fixed JSON limits during serialization, payload validation, header checks, initialization error disclosure, breaker accounting and startup marker cleanup. Opaque data in 3.0 is a UTF-8 string of at most 4096 bytes. Quarantine tests simulate an interrupted startup. Live release hosting, Discord audio and other platforms remain manual checks.


Implement the ABI 3.0 SDK and host described above. Reject the `replaces` key during config parsing, even when empty. Plugins can register only new source names.

Build the existing registries first in server startup. Parse config and validate duplicate claims before publishing anything. Stage, check and initialize enabled plugins off the async worker threads. Publish only complete registrations. Fail invalid explicit configuration with a named error. Skip quarantined or failed binaries, retaining the built-ins and reporting the failure. List active name and version pairs in `/v4/info`.

**Installation.** Require a release SHA-256 checksum, verify the staged bytes and pin repo, tag, target and digest in `plugins.lock`. Reject mismatches, including cached copies. Limit downloads to 32 MiB. Validate platform and architecture, use private temporary files and atomic publication under `.run`, and recheck existing staged content before loading. Local files are operator-trusted. A checksum from the same publisher detects corruption but cannot authenticate a compromised release.

**Health.** Arm a marker keyed by name and digest before loading. Clear it on orderly failure, clean shutdown or after 60 seconds of stability. Quarantine that digest on the next start if the marker survives. This is evidence of an interrupted start, not proof of fault. A new digest can start. Native crashes can still terminate Kairo.

Keep the old limits of 16 concurrent calls per plugin, 15 seconds per operation, 4 MiB per response and 4 KiB of opaque track data. Reject excess work as busy. After five consecutive faults, timeouts or unavailable responses, open the breaker for ten seconds, then allow one probe. Successful calls reset it. Empty results, user errors and busy responses do not count. Host HTTP uses the existing outbound policy and the shorter of its own positive timeout and the remaining call deadline. Bound response bytes while reading. These deadlines require cooperative code.

**Dispatch.** [SourceRegistry](https://github.com/bongodevs/Kairo/blob/936ac70/crates/sources/src/lib.rs) takes the first matching source, silently replaces duplicate names and opens tracks by name. Change static name returns to borrowed names and own dynamic index keys. Validate plugin claims before registration. Preserve built-in priority, then additions in config order, then HTTP and local fallbacks. Reject duplicate plugin names, overlapping plugin prefixes or hosts, and collisions with reserved built-in names. Keep existing built-in matchers authoritative for their identifiers.

**Playback.** The plugin reads its configuration when declaring each source in the manifest. ABI 3.0 defaults to direct playback. In mirror mode the host uses `open_mirror`, which reads `isPreview` and `previewUrl` from track metadata for any source. A preview opens directly. A malformed preview fails without escalating to full playback. Full tracks use the configured mirrors. Only a source declaring `directFallback` in mirror mode may call the plugin's direct open after mirror failure. Direct and fallback requests share URL and header validation and the same outbound policy. A future minor may negotiate a per-track operation while preserving 3.0 dispatch for existing plugins. Reserve the versioned `KPLG` envelope for plugin-owned names, preserving opaque data and `pluginInfo`. Never infer ownership from untrusted track bytes.

On shutdown stop accepting work, cancel managed tasks, drain calls and join workers before invoking shutdown off the mixer. Never destroy a still-executing instance. A non-returning native call can require process termination.

**Tests.** Compare plugin-free responses and encoded bytes with dev. Check missing directory, name-only loading, disabled and scanned entries, HTTP grants and timeout, claim conflicts, corrupt cached and staged artifacts, quarantine and breaker recovery. Reject `replaces` and name collisions. Round-trip and open an additive source track. Exercise direct, preview, successful mirror and opt-in direct fallback, including rejected URLs. Build a tiny 3.0 source plugin once, record its digest and retain its versioned build inputs for later compatibility tests. Reject a wrong major and a future required minor.

### 1b. Source replacement and old tracks

**Verified locally on Linux x86_64.** The `sources` plugin replaces `source:jiosaavn` with the original prefixes. Public metadata checks covered a song, ordinary search and two playlists. The paired test uses generated audio for direct, mirror, preview, fallback, restart and rollback playback. Run it with `KAIRO_SOURCES_PLUGIN` set to the built library path and `cargo test -p kairo --lib jiosaavn_replay -- --ignored`. The test uses the existing workspace base64 and DES dependencies to build a local media response. No production dependencies changed.

**ABI 3.0 scope.** Only active built-ins using the extended track codec can be replaced. HTTP and local use probe payloads and are rejected. Replacements keep the original matcher and slot for ordinary search, load and mirror lookup. They have no categorized search yet. A matching `/v4/loadsearch` request returns 204. ABI 3.1 should negotiate optional probe payloads and categorized search before supporting those cases.

Accept only explicit `source:name` entries in `replaces` until PR 2. Require an active target, matching manifest entry and corresponding grant. Reject duplicate replacements and every route or filter replacement. A missing replacement at startup leaves the built-in active. A runtime fault follows the breaker policy without silently switching providers. Keep the original slot and matcher for a replaced source, including dispatch of structured queries to the replacement. Route load, search, mirror lookup and open consistently.

**Old tracks.** Keep the built-in codec for a replaced name, including dev's fallback codec where applicable. Pass the decoded identifier, original source name, metadata and source payload to the replacement's open method even if no plugin data exists. Do not require a fresh search, URL or private cache entry. Require it to open that legacy shape. Encode new replacement tracks with the same codec so rollback works. Reject incompatible payloads at load.

**Tests.** Decode a saved pre-plugin track and open it through the replacement with a cold cache and no plugin data. Reopen a new track after rollback. Exercise search and mirror routing, failed startup and incompatible payloads. Reject duplicate, unauthorized and non-source replacements.

### 2. Lyrics, probes and pluginInfo

Expose the existing lyrics provider trait for adapters with borrowed names. Keep track-source priority, configured ordering, skip rules and fallback on empty results. Allow `lyrics:name` in `replaces` under the same checks as sources. Replace lyrics independently of audio, in the same provider slot.

Keep built-in probing first. When probes are installed, capture up to 64 KiB before the built-in parser consumes the input. Only on unsupported format, offer that prefix, MIME hint and extension in registration order. Reopen through the original host input factory for playback. Accept a supported media descriptor or a decline. Validate returned URLs through Kairo. No new decoder ABI or arbitrary local-file access through the host.

Apply track and playlist modifiers in registration order to response metadata only. Merge new keys, keep existing values on collision and skip failed modifiers. Preserve source payload, encoded bytes and user data. Run callbacks outside serialization and player locks.

**Tests.** Verify independent lyrics replacement and fallback, probe decline with an intact input, oversized probe results and metadata collisions on load and decode. Load the unchanged 3.0 binary on a 3.1 host, exercise load, open and shutdown, and verify its digest. Build it separately against the frozen SDK if CI cannot reuse artifacts. Never rebuild it against the host SDK.

### 3. Events, REST routes and interceptors

Publish immutable lifecycle events from existing session and player transitions. Preserve order per plugin with a bounded queue of 64 events. Drop newest on overflow, count drops and never stall playback. Cancel and join the consumer at shutdown.

Mount authenticated plugin routes under `/v4/plugins/{name}/` using the existing router, body limit and error handling. Reject conflicts before mounting. Interceptors require both the grant and an exact method plus matched built-in REST template in `interceptPaths`. Empty means no access. Validate against the built-in route set. No prefix matching, wildcards, raw URL matching, plugin routes, WebSocket upgrades, metrics, unknown paths or failed authentication.

After authentication, pass only selected request fields with secrets and voice credentials removed. Allow continue or a validated rejection. Observe sanitized response status in reverse order. Interceptors cannot bypass auth, reroute requests or replace handlers.

**Interceptors fail open. Never use them for security or access control.** If a callback fails, times out or is unavailable, continue normal handling and count the fault. Kairo enforces authentication and authorization independently.

**Tests.** Exercise event order, queue saturation and shutdown. Verify a timed-out interceptor lets an authorized request proceed and an unauthorized request still fails. Verify auth precedes interception, method and template must both match, secrets stay hidden, exclusions hold, and plugin paths cannot shadow built-ins.

### 4. Player, session and server host APIs

Bind each host handle to the issuing plugin and its grants. Use owned snapshots and opaque, expiring identifiers. Resolve live state on each call, release locks before awaiting and use the same validation and operations as REST. Never dispatch back through HTTP middleware.

| Grant | Host operations |
| --- | --- |
| `player` | Read, play, pause, seek, set volume or filters, stop and destroy an existing player |
| `session` | Inspect resume state, list player IDs and send a bounded namespaced event |
| `server` | Read version, stats and active provider names, resolve tracks through the registry |

Check session ownership of players and reject stale handles after destruction or recreation. No raw voice credentials, passwords or configuration. Bound collection sizes, reject recursive source resolution and return busy on saturated command queues.

**Tests.** Deny cross-capability calls, stale handles, cross-session player access and recursive loads. Compare allowed mutations and validation errors with REST. Shut down with an in-flight request.

### 5. Filters

Keep the four built-in `pluginFilters` keys and existing unknown-key behaviour. Reserve all built-in filter names. Resolve registered keys during player updates and driver attachment. Validate and build the full chain off the mixer before replacing the prior state. Apply active plugin effects in registration order after built-in pre-timescale effects. Include them in the idle check. A chain with no active effects retains passthrough.

**Frame contract.** The SDK owns the only unsafe wrapper around an opaque instance, process and destroy callbacks. A safe adapter supplies disjoint borrowed input and output buffers of interleaved 48 kHz stereo `f32`. Split larger blocks into at most 960 frames per call. Pass lengths in stereo frames and require exactly the input frame count back. Use preallocated scratch, commit only valid finite output, and pass the original block onward unchanged on short, long, invalid or failed output. Disable the offending instance. No truncation, padding or change to playback time.

Plugin-side shims catch unwinding panics with `catch_unwind` before crossing the ABI, including create and destroy. Require unwind builds for recovery. Aborts and native faults remain process failures. No JSON, async work, shared locks, heap allocation or logging in frame processing. A hung callback cannot be interrupted.

**Mixer budget.** Up to 16 guilds share one mixer thread and one 20 ms deadline. Benchmark the full tick with one through 16 active guilds, including multiple effects per guild. Measure tail latency and missed deadlines with plugins off and on. Reserve time for built-in effects, decoding, mixing, encoding, transport and scheduling headroom. Divide the remaining plugin time across the guilds and their filter instances. Count every call, including split blocks. Choose the budget, window length and overrun threshold only after these measurements.

**Slow calls.** Time each call with a monotonic clock and accumulate elapsed time per instance per tick. Track over-budget ticks in a fixed-size rolling window per instance. A fast tick does not erase earlier overruns. When a call takes its instance over budget, its time is already spent. Discard only that call's scratch output, pass its input unchanged to the next effect and bypass that instance for the rest of the tick. At the rolling threshold disable only that instance until reconfigured. Keep earlier effects and other guilds running. Report counters off-thread.

**Destruction.** Reserve one slot in a bounded retirement queue per instance before installation. Reject creation when capacity is exhausted. On replacement, disable, driver teardown or shutdown, the mixer transfers ownership through its reserved slot without waiting or allocating. Only the control worker calls destroy and releases plugin ownership. Move the complete owned state, including scratch and the plugin handle, through a nonblocking preallocated queue. Keep the receiver alive until all mixers stop, then drain and join before plugin shutdown. Never fall back to dropping on the mixer.

**Tests.** Use a fixture for passthrough, variable blocks, short and long output, non-finite samples, panic and intermittent overruns. Verify window expiry, discarded output, instance isolation and aggregate timing across 16 guilds. Check zero steady-state allocations, destruction thread identity under saturation and teardown, and the unchanged 3.0 binary on the final host. Measure mixer time and memory against dev with effects off and on.

## Source migration · Batch 1 only

### Inventory and removal order

Verified against [dev 936ac70, register_sources](https://github.com/bongodevs/Kairo/blob/936ac70/crates/sources/src/lib.rs#L127-L187). The registry has **30 audio source names, seven staying and 23 moving**. **None of the requested core sources is missing.** These are available implementations, not a promise that every server activates all 30. The [source flags](https://github.com/bongodevs/Kairo/blob/936ac70/crates/sources/src/config.rs) default on except for local. Provider settings and credentials can further restrict availability. Keep local opt-in. The internal `kairo` codec, lyrics providers, probes and HLS transport do not count as audio sources.

Each numbered row group is a proposed batch of at most two providers. The last column gives the extra checks for that source. Every row also needs the common release checks below. A blocked provider stays built in even if its batch partner passes.

| Source name | Decision | Behaviour to preserve |
|---|---|---|
| `bandcamp` | Stay | Track and album pages, search and direct MP3 |
| `soundcloud` | Stay | Search, short links, direct and VOD HLS |
| `twitch` | Stay | Live channel HLS and stream headers |
| `vimeo` | Stay | Progressive and HLS selection |
| `nico` | Stay | Niconico URLs, DOMAND and DMC playback |
| `http` | Stay | URL fallback, probes, headers, range and seek |
| `local` | Stay | Explicit enablement, filesystem policy and probes |
| `jiosaavn` | Move 1 | First pilot. Preserve all four prefixes, previews, direct mode, mirrors and opt-in direct fallback |
| `getyarn` | Move 2 | Clip URL matching and reopening page media |
| `telegram` | Move 2 | Public post aliases and media refresh |
| `flowerytts` | Move 3 | Exact `ftts://` grammar, text limits and overrides |
| `instagram` | Move 3 | Page and GraphQL resolution, playback headers |
| `audius` | Move 4 | Search, discovery and unconsumed redirect locations |
| `tiktok` | Move 4 | Short-link redirects and playback headers |
| `bilibili` | Move 5 | Short links, cookies and required media headers |
| `qobuz` | Move 5 | Authentication, search, ISRC, recommendations and fresh media URLs |
| `gaana` | Move 6 | Port the older plugin separately. Test missing transient metadata, direct and HLS playback |
| `mixcloud` | Move 6 | Search, media resolution, HTTP and VOD HLS |
| `reddit` | Move 7 | Redirects, direct and alternate audio selection, HLS fallback |
| `twitter` | Move 7 | URL aliases, HTTP and VOD HLS |
| `audiomack` | Move 8 | Signed requests, search, direct and HLS streams |
| `tidal` | Move 9 | Catalog, mixes, recommendations and mirror playback |
| `pandora` | Move 9 | Search, recommendations and mirror playback |
| `amazonmusic` | Move 10 | Regional hosts, search and mirrors |
| `applemusic` | Move 10 | Regions, preview, mirrors and categorized search |
| `yandexmusic` | Move 11 | Token, direct playback, recommendations, categorized search and lyrics |
| `vkmusic` | Move 11 | Access token, direct playback, recommendations, categorized search and lyrics |
| `spotify` | Move 12 | Shared links, previews, ISRC enrichment, mirrors, categorized search and lyrics |
| `deezer` | Move 13 | Credential-dependent modes, custom input, direct-to-mirror fallback, categorized search and lyrics |
| `youtube` | Move 14 | Move last. Keep the default mirror backend available until resolver, search, lyrics, live and seek tests pass |

**Batch 1.** JioSaavn requires [kairo-sources-plugin 0.1.0-beta](https://github.com/bongodevs/kairo-sources-plugin/releases/tag/0.1.0-beta). Gaana stays in core and is excluded from this plugin. The release has Linux x86_64, Linux ARM64 and Windows x86_64 assets. No macOS build is available. The operator confirmed Discord playback before removal. JioSaavn now uses the explicit `sources` plugin with the extended codec. The host retains the public routing rules and does not load provider credentials on its behalf. Old `source:jiosaavn` replacement declarations warn and continue. Missing-plugin errors leave decoded tracks intact. The default mirror order still includes `jssearch:` for a direct plugin. See the [migration example](README.md#jiosaavn-migration). Later batches require separate approval. Keep the name `sources` and enable providers individually. Do not enable every provider when an operator installs the library. Test the shared library size against the 32 MiB loader limit and the per-plugin call limit and breaker under mixed load. Resolve cross-provider failures before expanding the bundle.

### Dependencies and ABI gates

- **Routing.** [Dev dispatch](https://github.com/bongodevs/Kairo/blob/936ac70/crates/sources/src/lib.rs) uses the first matching source. Phase 1b borrows a live built-in matcher. After removal, ABI 3.0 prefix and host claims alone cannot reproduce exact path rules, aliases, scheme-free links, raw IDs or conditional matching. Keep a small static map of former names, priority, public identifier forms and codec choice. Reuse the registry. Put the actual provider parsing in the plugin. Add an optional bounded matcher or equivalent precise claims before switching ambiguous routes. A declined URL must retain dev's normal fallback behaviour. A recognized missing-provider URL must never be opened as generic HTTP. Do not reserve an entire domain or every 11-character string just to show a warning.
- **Mirrors.** [Dev's defaults](https://github.com/bongodevs/Kairo/blob/936ac70/config.toml) try `ytsearch:"%ISRC%"`, `ytsearch:%QUERY%`, then `jssearch:%QUERY%`. Spotify, Apple Music, Tidal, Pandora and Amazon Music need playable backends for full tracks. Deezer can use mirrors without direct credentials. Preserve per-source templates, candidate ranking, self-exclusion, loop prevention and preview handling in the host. A mirror-mode JioSaavn plugin cannot itself serve as a direct backend, even with direct fallback. Verify at least one eligible backend for each enabled mirror-dependent source after every change. Warn when none exists. Never silently substitute a new search provider. Test missing YouTube, direct JioSaavn and an explicitly configured alternative before moving YouTube.
- **Search.** Preserve ordinary identifier search through `/v4/loadtracks`. [Categorized search](https://github.com/bongodevs/Kairo/blob/936ac70/crates/sources/src/search.rs) is separate. Apple Music, Spotify, Deezer, Yandex Music, VK Music and YouTube implement it. YouTube supplies text suggestions for `ytsearch:`. ABI 3.0 has no categorized operation. Require a negotiated operation carrying requested types, track results, album, artist and playlist summaries, text and metadata. Test filtering, empty 204 and errors. Keep these six built-ins until their supported categories pass.
- **Lyrics.** [The lyrics registry](https://github.com/bongodevs/Kairo/blob/936ac70/crates/sources/src/lyrics/mod.rs) holds shared Spotify, Deezer, Yandex Music and VK Music clients. These may be built for lyrics even when audio is off. Spotify lyrics also need the account cookie. YouTube Music lyrics use a separate client. Move these five integrations with their providers after Phase 2 grants and registration work, preserving independent toggles, lyrics-only startup, configured order, track-source priority, skip behaviour and fallback. Test the actual skip semantics on dev. It skips the priority attempt but the provider can still run in the ordered fallback. Keep standalone LRCLIB in place unless separately approved. It is a lyrics provider only.
- **Host HTTP.** The current plugin receives one general media client and text request/response bodies. Retain provider-specific proxy selection, approved internal origins, redirect controls, repeated headers where needed, bounded binary responses and credential isolation. Add only the missing operations required by each batch. Test the configured HTTP deadline inside the operation deadline. Never pass the entire server config to the library. Keep provider credentials and refresh state with their owner.
- **Media.** [ABI 3.0](crates/kairo-plugin-api/src/model.rs) returns a URL and headers for direct play, or declares source-wide mirror mode. It cannot select direct HTTP, VOD HLS, live HLS or a custom input per open. A preview URL heuristic does not solve this. Negotiate typed playback descriptions and host-owned streaming, seek, cancellation and header handling before HLS batches. Spotify needs optional pre-mirror ISRC enrichment. Deezer needs its key lease lifecycle, seekable transformed stream and direct-first fallback. Keep provider-specific work outside core. Do not route media bytes through JSON or the mixer.
- **YouTube.** [The current manager](https://github.com/bongodevs/Kairo/blob/936ac70/crates/sources/src/youtube/manager.rs) calls an external resolver at `/v1/resolve` and `/v1/stream`. Retain the existing resolver, configured origin, same-origin token handling, relative URLs, headers, playlist limit and selected index. Its default loopback origin and 30-second resolver timeout need explicit host policy alongside the current 5-second HTTP and 15-second operation defaults. Preserve `ytsearch:`, `ytmsearch:`, raw video and playlist ID flags, short links and search toggles. Test direct, live HLS and SABR. SABR VOD requires reopening at `startMs` on seek, while live input must not seek. Include reconnect, expiry, suggestions, lyrics and use as another provider's mirror.

Use ABI 3.1 for optional negotiated extensions where the frozen prefix permits. Schedule further compatible minors as needed. Keep 3.0 plugins loadable. A provider requiring an unsupported operation must fail registration with a named diagnostic before it displaces a working source. Test the frozen 3.0 catalog binary at each gate.

### Track continuity and configuration

1. **Before removal**, capture encoded examples from unmodified dev and the last built-in release, including previews, playlist entries, streams and nonzero positions. Save sanitized inputs and expected fields. Opt in with `replaces = ["source:name"]` and keep the target enabled. Verify the original matcher, slot and bytes. No two owners can claim the same source.
2. **At removal**, change the host's ownership record from active built-in to former built-in. Keep its canonical source name and old codec independent of whether a plugin loads. [Dev](https://github.com/bongodevs/Kairo/blob/936ac70/crates/core/src/track/codec.rs) registers special codecs for `kairo`, `http` and `local`. The 23 moving providers use the extended fallback. It stores album and artist fields, preview URL and preview flag alongside the normal track record. Arbitrary plugin metadata and cached stream URLs are not guaranteed. Preserve empty and unknown opaque payloads on decode and re-encode. Fail unsupported playback explicitly without guessing the payload format.
3. **After removal**, let an explicitly configured, compatible `sources` plugin register the former name without `replaces`. Accept its existing replacement entry as a migration alias with a one-time notice. This is a proposed exception to Phase 1b's active-target rule only for recorded former names. Never grant former names through scanning or let unrelated plugins claim them. Keep the built-in payload rules for old and newly encoded tracks. Never assign the additive `KPLG` codec to these names. Reject incompatible metadata or private data before returning a track.
4. **Replay and rollback.** Dispatch by decoded source name. Reopen by stable identifier and any persisted provider fields using a cold process. Resolve fresh media or credentials as needed, without a new user search or a warm cache. Preserve previews, stream flags, selected item and playback position where the corresponding format stores them. Test old and new tracks on the plugin-only build and new tracks on the preceding built-in release. Removing the plugin after cutover leaves decoding available. Restoring playback then requires reinstalling it or rolling back the server.
5. **Operator transition.** Keep legacy enable flags, provider options, overrides and proxy settings effective during overlap. Supply a per-batch migration example mapping `[sources.<name>]` to `[plugin.config.<name>]` and explain any key differences. Keep client and proxy policy in the host. Require explicit approval of each provider's configuration before passing credentials. Detect conflicting settings, preserve explicit disables and never print secrets. Update sample config, release notes, source listings and bounded metrics labels with each removal.

### Missing plugin and release checks

- Announce each removal one release ahead with the affected names, compatible plugin build, configuration, restart and rollback instructions. Warn once at startup for configured missing providers, stale settings, failed or quarantined builds and unsatisfied mirror or lyrics dependencies. Group names and report the reason. A deliberate seven-source installation should start quietly. Advertise only active sources and loaded plugins in `/v4/info`.
- Keep `/v4/decodetrack` and batch decoding available offline. On a recognized unavailable identifier, return the normal Lavalink load error with the source and remedy. On playback of a saved track, use the existing player exception channel. Example message — `YouTube requires the sources plugin. Install a compatible build, enable youtube and restart Kairo.` Distinguish missing, disabled, bad configuration and temporarily unhealthy sources. Rate-limit repeat logs. Keep unrelated sources usable.
- **One removal decision per provider.** First publish a tested plugin build and run it against the still-present built-in. In a separate candidate build remove that provider and run the same checks before merging the removal. Require URL and negative routing cases, ordinary search, playlists and selection, applicable recommendations, categorized search and lyrics, direct and mirrored playback, preview, decoded audio frames, seek or live reconnect, restart, old-track replay and rollback. Use deterministic fixtures in CI and an authorized real playback check through Discord. A successful metadata response alone never qualifies.
- Test missing, disabled, wrong-ABI and failed plugins, multi-provider failures, proxy isolation and a core-only launch after every batch. Compare the seven retained sources and their encoded bytes with dev. Run formatting, strict Clippy, workspace and plugin tests, TLS checks and dependency review. Remove only unused provider-specific config, modules and dependencies after all gates pass. Keep shared transports, probes, registry and codec support. An unsuccessful gate leaves that built-in in the release.

## Decisions and verification

Each PR runs formatting, workspace Clippy with warnings denied, workspace tests and a dependency feature check for unwanted TLS providers. Use small offline fixtures. Record the measured hot-path impact and justify new dependencies or SDK unsafe boundaries before merging.

Approved decisions are restart-only updates, ABI 3.0 with a rebuild for 2.x plugins, and fixed-length plugin effects. Each PR builds on the preceding one.
