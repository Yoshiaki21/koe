# Phase 2 report: server-side recording and the client for FusenRust

Date: 2026-12-20 / Branch: `phase-2` (from `phase-1.5`)
Detailed spec: "Phase 2" in section 16 of `docs/SPEC.md` (written at the start of this phase from the user's decisions)

## User decisions (2026-12-20)
1. Support both recording on the server (mic / loopback) and recording in the client (koe-client opens the local mic and sends to `/stream`)
2. Scope ends at koe-client (integration into FusenRust is a separate task in that repository)
3. The WebUI can also use server-side recording (input source selector)
4. A server-side recording session is tied to a WebSocket connection (`WS /api/v1/capture`); closing the connection stops recording

## Preliminary check: cpal 0.18 on Linux
- `pulseaudio` feature: `.monitor` sources are listed as inputs and can be opened.
- `pipewire` feature: output devices can be opened as inputs (loopback). `sink_default` follows the current default output → **adopted**.
- So the `pipewire` crate fallback in the original spec is not needed.

## What was implemented
- **New crate `koe-audio`** (cpal only; shared by server and client so that koe-client does not depend on sherpa-onnx):
  device list (mic / loopback, default marked), start/stop of a recording on a dedicated thread, downmix to mono f32 at the device rate.
  Linux uses the `pipewire` feature; Windows uses WASAPI (output devices opened as input = loopback).
- **Server**
  - `WS /api/v1/capture`: `start {source, mode, levels}`, `begin` (ptt press), `flush`, `stop`. Same events as `/stream` plus `level`, `capture_stopped`, and errors `capture_busy` / `capture_failed`.
    One session at a time; the slot is released on any exit path (stop, disconnect, error, admin stop).
  - `GET /admin/capture/devices`, `POST /admin/capture/stop`, `capture` in `/status`.
  - `[capture] mic_device / loopback_device` in config.toml (empty = default).
  - `/stream` and `/capture` share one session loop (`api.rs` `run_session`).
- **koe-client**: `Client` (health, status, transcribe_wav, server_capture, local_mic, stream) and one `Session` type
  (next_event, begin, flush, send_audio, stop; drop disconnects). Typed `Event` enum with `Other` for unknown types.
  Example `examples/listen.rs`; usage notes in `crates/koe-client/README.md`.
- **WebUI**: input source selector (browser mic / server mic / server playback) in the voice input tab, device selection in settings, the current server recording and a stop button in the status tab.

## Spec additions decided during implementation
- `{"type":"begin"}` for ptt on `/capture`: server-side audio keeps flowing, so the press must be signalled; audio outside begin–flush is discarded.

## Verification
Audio was played into a temporary PipeWire null sink (`koe_test`) and a virtual mic built from its monitor (`koe_vmic`), so nothing was played on the user's speakers; both were removed afterwards.

| Item | Result |
|---|---|
| koe-audio device list / recording (PipeWire; mic and loopback) | OK |
| `/capture` loopback vad, mic vad, mic ptt (begin/flush) | OK, correct transcripts, level events ~10/s |
| Second session → `capture_busy` and connection closed | OK |
| Abrupt disconnect releases the slot; admin stop sends `capture_stopped` | OK |
| Bad source / binary frames on `/capture` → errors | OK |
| koe-client example: server-mic, server-loopback, local-mic × vad/ptt | OK |
| Auth: no token / wrong token → `unauthorized`; correct token → OK (localhost bypass disabled for the test) | OK |
| WebUI (headless Firefox): device selects, loopback vad, server mic ptt, status tab, admin stop | OK |
| Device selection saved to config.toml with comments kept | OK |
| `cargo check --target x86_64-pc-windows-msvc -p koe-audio` | OK |
| fmt / clippy -D warnings / tests (16 incl. a doctest) | OK |

## Known limitations and open issues
- **Windows**: koe-client and koe-server could not be checked from Linux because aws-lc-sys (TLS) needs MSVC's C compiler. Needs a build on the Windows machine (possibly cmake/NASM). koe-audio itself passes the Windows check.
- Linux build of koe-audio now needs `libpipewire-0.3` development files and clang (bindgen). Without PipeWire at runtime cpal falls back to ALSA and loopback is unavailable.
- PipeWire's default devices appear as `default_input` / `default_sink`; the WebUI shows them as "既定のデバイス".
- The comparison tab still records only from the browser mic.
- VAD tuning is still pending (to be done last, per the user).
