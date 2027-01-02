# Native plugins for Kairo

Design draft · [dev 936ac70](https://github.com/bongodevs/Kairo/tree/936ac70) · [plugin-systam d65f2bd](https://github.com/bongodevs/Kairo/tree/d65f2bd)

**Register plugins once at startup. Keep playback on the existing path.** Built-ins stay in Kairo. With no entries and no plugin directory, proceed as today without creating files, starting workers or adding middleware. With scanning disabled and no enabled entries, skip discovery entirely. Keep today's routing, track bytes, filter handling, Opus passthrough and empty `/v4/info.plugins`.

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

## Six pull requests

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

## Decisions and verification

Each PR runs formatting, workspace Clippy with warnings denied, workspace tests and a dependency feature check for unwanted TLS providers. Use small offline fixtures. Record the measured hot-path impact and justify new dependencies or SDK unsafe boundaries before merging.

Approved decisions are restart-only updates, ABI 3.0 with a rebuild for 2.x plugins, and fixed-length plugin effects. Each PR builds on the preceding one.
