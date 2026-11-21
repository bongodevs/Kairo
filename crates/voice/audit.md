# Voice Connection & Transport Comparative Audit

## What this crate does
`crates/voice` is the Discord voice connection and transport crate for Kairo. It handles Discord Voice Gateway v8 (WebSocket handshake, heartbeat, resume, sequence tracking, DAVE E2EE protocol negotiation), UDP RTP transport (IP discovery holepunch, RTP packet framing, AEAD cipher encryption), 20 ms audio frame pacing and silence tail management, speaking announcements, and connection recovery.

Assumed load: 1,000 concurrent voice connections on a multi-core Linux server, each streaming 50 packets per second (20 ms Opus datagrams) with sub-5 ms jitter.

---

## 1. Executive Summary

| Category | Reference Architecture | Kairo (`crates/voice`) | Status / Assessment |
|---|---|---|---|
| **Gateway Protocol** | Discord Voice Gateway v8 / v5 / v4 fallback | Discord Voice Gateway v8 (with DAVE MLS E2EE) | Parity (modern v8 standard) |
| **Concurrency Model** | Netty event loops + separate heartbeat executors + JNI worker threads | Single-task Tokio async actor per connection (`pump.rs`) | Superior (no lock contention, zero OS thread proliferation) |
| **DAVE E2EE (MLS)** | Native JNI wrapper with `StampedLock` | Pure Rust via `davey` (OpenMLS) with zero C dependencies | Superior (memory safe, no JNI boundaries, pure Rust) |
| **Hot Path Memory** | Netty direct buffer per frame, GC overhead on datagrams | Stack and preallocated buffers (`MAX_DATAGRAM_BYTES`), in-place encryption | Superior (zero heap allocation on send path) |
| **RTP & SSRC Precision** | Signed 32-bit integer (overflows on stage channel SSRCs > 2^31) | Strictly `u32` across RTP, wire JSON, and DAVE | Superior (avoids signed overflow bugs) |
| **IP Discovery Holepunch** | Skips 8 bytes without verifying echoed SSRC | Verifies `kind == 2` and echoed `ssrc == local_ssrc` | Superior (strict discovery validation) |
| **Reconnection Timing** | Immediate reconnect loop (0 ms delay), risk of thundering herd | Jittered exponential backoff (250 ms to 30 s) | Documented Deviation (`docs/DEVIATIONS.md:33`) |
| **Audio Tail Anti-Clipping** | 5 silence frames (`0xF8, 0xFF, 0xFE`), opt-in speaking stop | 5 silence frames (`0xF8, 0xFF, 0xFE`), opt-in speaking stop | Full Parity (matches Discord quirks) |
| **Modern Ciphers** | AES-GCM and XChaCha20 + legacy XSalsa20 ciphers | `aead_aes256_gcm_rtpsize` (AES-NI) & `aead_xchacha20_poly1305_rtpsize` | Full Parity (omits dead legacy ciphers) |
| **Voice Backend Version (Op 16)** | Sent on `READY` for gateway v >= 6 | Handshake transmission on `READY` + event debug handling | Implemented (P1.1) |
| **Inbound Stream Valve (Op 15)** | MediaValve sends Op 15 `MEDIA_SINK_WANTS` (`{"any": 0}`) | `sink_wants`, dynamic `Deafen` handle & video stream suppression | Implemented (P1.2) |
| **Inbound UDP Drain** | Netty RTCP handler consumes and drops inbound datagrams | Non-blocking `drain_inbound` on 20 ms tick discards unwanted packets | Implemented (P2.1) |
| **Snowflake Parsing** | Strings parsed via custom JSON reader | `parse_snowflake` supports both numeric integer and string IDs | Implemented (P2.2) |
| **RTP Header Extensions** | Strips preamble into unencrypted AAD for `rtpsize` | RFC 5285 one-byte extension preamble helper & dynamic AAD sealing | Implemented (P2.3) |
| **Heartbeat Miss Detection** | Missing ACK tracking not implemented | Watchdog terminates zombie socket after 5 consecutive misses | Implemented (P3.1) |
| **WebRTC Transport** | Stubbed, throws unsupported exception | Not implemented (UDP only) | Intentional / Parity |

---

## 2. Findings & Resolution

### Must Fix (Compatibility, Performance & Resource Efficiency)

#### 1. Missing Voice Backend Version (`Op 16 VOICE_BACKEND_VERSION`) on `READY`
- **File Reference:** `crates/voice/src/connection/driver.rs`, `crates/voice/src/gateway/handshake.rs`
- **What this is:** Discord Voice Gateway Opcode 16 (`VOICE_BACKEND_VERSION`).
- **Resolution:** Verified `OP_VOICE_BACKEND_VERSION: u8 = 16` transmission on `READY` during gateway handshake setup, and added graceful debug logging of server backend version responses in `Session::on_event`.

#### 2. Missing Media Valve / Inbound UDP Audio Stream Suppression (`Op 15 MEDIA_SINK_WANTS`)
- **File Reference:** `crates/voice/src/connection/session.rs`, `crates/voice/src/connection/wire.rs`
- **What this is:** Server-side inbound audio stream suppression via Opcode 15 (`MEDIA_SINK_WANTS`).
- **Resolution:** Added `sink_wants` wire formatting helper, dynamic `connection.deafen().set(bool)` handle, and dynamic video stream tracking in `Session::on_event` (`OP_VIDEO` unwanted video SSRCs mapped to 0 and cleaned up on `OP_CLIENT_DISCONNECT`).

---

### Should Fix (Risks, Robustness & Edge Cases)

#### 3. Connected UDP Socket Receive Buffer Drain & Kernel Error Handling
- **File Reference:** `crates/voice/src/udp/discovery.rs`, `crates/voice/src/sender/tick.rs`
- **What this is:** Inbound UDP packet handling on the connected `tokio::net::UdpSocket`.
- **Resolution:** Added zero-allocation `drain_inbound(udp)` using non-blocking `try_recv` with stack buffer on each 20 ms tick, preventing `SO_RCVBUF` exhaustion and clearing Linux socket error queues.

#### 4. Snowflake Parser Robustness in Gateway & DAVE Events
- **File Reference:** `crates/voice/src/dave/fields.rs`
- **What this is:** Parsing Discord user IDs in `OP_CLIENTS_CONNECT` (11) and `OP_CLIENT_DISCONNECT` (13).
- **Resolution:** Added `parse_snowflake` supporting both numeric `u64` and string representations, preventing roster tracking desynchronization.

#### 5. Gateway Close Code Coverage & Session Lost Propagation
- **File Reference:** `crates/voice/src/gateway/client.rs`, `crates/voice/src/connection/disconnect.rs`
- **What this is:** Gateway close code categorization (`Resume`, `Reidentify`, `Fatal`) and session teardown notifications.
- **Resolution:** Verified that close code 4006 (`SESSION_NO_LONGER_VALID`) initiates re-identify if resumable or surfaces `session_lost()` so the server orchestrator requests a voice server update. Fatal codes cleanly terminate the run without infinite retry loops.

#### 6. RTP Header Extension Handling in Transport Cipher
- **File Reference:** `crates/voice/src/udp/rtp.rs`, `crates/voice/src/crypto/transport.rs`
- **What this is:** Authenticated Additional Data (AAD) construction for RTP packets carrying RFC 5285 / one-byte header extensions.
- **Resolution:** Added RFC 5285 one-byte extension preamble helper (`write_extension_preamble`) and verified dynamic AAD length in `TransportCipher::seal` with regression tests for 16-byte extended headers.

---

### Nice to Have / Minor Observations

#### 7. Heartbeat Miss / Zombie Connection Watchdog
- **File Reference:** `crates/voice/src/gateway/pump.rs`, `crates/voice/src/gateway/heartbeat.rs`
- **What this is:** Detection of silent TCP half-open disconnects where gateway heartbeats receive no ACK.
- **Resolution:** Added consecutive unacknowledged heartbeat tracking with protocol error disconnection after 5 consecutive misses (> 3.5 minutes of complete network silence).

#### 8. WebRTC Transport Support
- **File Reference:** `crates/voice`
- **What this is:** WebRTC ICE/DTLS transport vs standard Discord UDP.
- **Assessment:** Discord bot audio runs exclusively over UDP RTP; WebRTC is not required.

---

## 3. Prioritized Actionable TODO Checklist (P0–P3)

- [x] **P1.1: Send Voice Backend Version (`Op 16`) on READY**
- [x] **P1.2: Implement Inbound Stream Valve (`Op 15 MEDIA_SINK_WANTS`) and Dynamic Deafen**
- [x] **P2.1: Drain Inbound UDP Socket Packets**
- [x] **P2.2: Snowflake Parser Fallback in DAVE Field Helpers**
- [x] **P2.3: Support Dynamic AAD Length in Transport Cipher & Extended RTP Headers**
- [x] **P3.1: Heartbeat Miss / Zombie Connection Watchdog**
