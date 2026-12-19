# Phase 1 report: server, WebUI, voice input from the browser

Date: 2026-12-20 / Branch: `phase-1` (branched from `phase-0`)

## What was implemented

### koe-core
| File | Contents |
|---|---|
| `config.rs` | config.toml loading (generated with defaults if missing), validation, write-back with toml_edit (only changed values; comments, line order, and trailing comments are preserved) |
| `postprocess.rs` | Replacement rules (literal / regex) applied top to bottom |
| `segmenter.rs` | Utterance segmentation with silero VAD. vad mode (pre_roll cut from our own buffer) / ptt mode (trims leading and trailing silence only). Forced split at max_utterance_sec |
| `queue.rs` | Recognition queue (one dedicated thread, FIFO). Engine swaps take effect after the utterance currently being processed |
| `cer.rs` | CER (strict: whitespace removed; flex: NFKC + punctuation, symbols, and whitespace removed) |
| `audio.rs` | Added: decode wav from a byte stream, streaming resampler, wav writing |

### koe-server (binary `koe`)
| File | Contents |
|---|---|
| `server.rs` | axum routing, startup, autoload |
| `api.rs` | `/health` `/status` `/transcribe` `WS /stream`, client and admin auth middleware |
| `admin.rs` | Admin API (login/logout, models, tokens, config, password, SSE, history) |
| `auth.rs` | Client tokens, admin password (argon2), sessions, localhost detection |
| `models.rs` | Model state, download-then-load, unload, cancel, state.json |
| `state.rs` | Shared state, utterance recognition (post-processing, history, debug saving) |
| `logging.rs` | stderr / `logs/koe.log` (daily rotation) / in-memory recent log for the WebUI |
| `bench.rs` `service.rs` | `koe bench`, `koe install-service` |
| `web.rs` | Serves `web/` embedded with rust-embed |

### WebUI (`web/`, plain HTML/JS/CSS)
- Voice input: start/stop, vad/ptt toggle, Push-to-talk (button, or the Space key when focus is outside input fields), level meter, status (stopped/idle/speaking/recognizing), insertion at the textarea cursor, copy all, per-utterance history (with processing time), auto-copy (per utterance)
- Models, Tokens, Settings (including replacement-rule editing and the password), Status (live log via SSE)
- AudioWorklet downsamples the browser's native rate (48kHz, etc.) to 16kHz s16le and sends it every 100ms

## Verification results

All verification used a test home outside the repo (`--home`). Audio is the same public samples as Phase 0.

| Phase 1 completion criterion | Result |
|---|---|
| Speaking in the browser (localhost) inserts text per utterance into the textarea (vad and ptt) | **OK (with a fake mic)**. In headless Firefox (via WebDriver BiDi), `getUserMedia` was replaced with wav playback (48kHz AudioContext) and run through AudioWorklet → WS → insertion. vad: 2 utterances inserted at the cursor position; ptt: 1 utterance between press and release. **Not yet verified with a real mic or in Chromium** |
| Download, load, and switch models from the WebUI | **OK**. Load and switch via the API, notifying connected WS clients with `model_changed`, unload → 503 / `model_not_loaded`, cancel during download (no `.part` left behind), SSE progress notifications. The WebUI model list and status display confirmed via screenshots |
| Use `/transcribe` and `/stream` externally with a token; 401 without one | **OK**. curl (Bearer) and a Python WebSocket client (`?token=`). 401 without a token or with an invalid one. Client tokens are rejected by the admin API |
| Config changes are reflected in `config.toml` with comments kept | **OK**. Unit test plus an actual PUT. Changed lines keep their trailing comments; the comment right after `[` in `replacements = [` is also kept |
| `koe bench testdata/` runs | **OK** (on the public samples; see below). `data/bench/<datetime>.csv` is also written |
| No files are created outside the executable's directory | **OK**. Copied the binary to an empty directory, pointed `HOME`/`XDG_*` at an empty directory, and ran serve, API calls, transcribe, and bench. Nothing was created in the fake HOME or under /tmp; only `config.toml`, `data/`, and `logs/` under the executable directory |

Other checks:
- Auth: localhost bypass, rejecting admin requests whose Origin is another site (403), login (1-second wait on failure), HttpOnly + SameSite=Strict cookie, logout, short-password rejection, the current password required to change the password, no plaintext in tokens.json / admin.json / logs
- Debug: `save_history` → `data/history.jsonl`, `save_recordings` → `data/recordings/*.wav`, `log_transcripts` → results appear in the log only when enabled
- Post-processing: regex errors are rejected with 400; applied immediately after saving (`raw_text` / `text` both returned)
- 48kHz f32le input converted on the server
- `cargo fmt` / `cargo clippy --workspace --all-targets -- -D warnings` / `cargo test --workspace` (10 tests) pass

bench (public samples, 5 files, 4 threads)
| Model | CER strict | CER flex | Mean RTF | Median RTF |
|---|---:|---:|---:|---:|
| kanaria-v1-q8 | 10.53% | 8.59% | 0.0069 | 0.0067 |
| kanaria-v1-fp32 | 10.53% | 8.59% | 0.0115 | 0.0112 |
- Most of the error comes from notation differences (2.wav's reference is all hiragana; 4.wav's reference uses Arabic numerals/full-width). Not misrecognitions.

## Bugs found and fixed
- **sherpa-onnx's VAD returns wrong segments when given a large chunk at once** (e.g., feeding 6.6 s at once yields only the last 0.3 s). ptt-mode silence trimming was broken because of this. Fixed so both vad and ptt modes feed it in 512-sample (window-size) pieces.
- The first recognition after a model load is slow (~200ms), so a warm-up pass on 1 second of silence runs right after loading.

## Decisions not spelled out in the spec (please confirm)
1. **Token format**: same as FusenRust (`Authorization: Bearer`, prefix + hex of 32 random bytes, SHA-256 hex stored, UUIDv7 ID), but the prefix is **`koe_`** instead of `fsn_`.
2. **Added `GET /api/v1/admin/session`** (callable without auth): the WebUI uses it to decide whether to show the login screen.
3. **Added `num_threads = 4` to `[model]` in config.toml** (applies from the next load).
4. Unloading does not clear the last model in state.json (on restart the last-loaded model is loaded again).
5. `DELETE /admin/tokens/{id}` removes the entry from tokens.json.
6. `/transcribe` accepts up to 58 seconds (returns 400 `audio_too_long` beyond that).
7. In ptt mode, if no speech is found, no event is sent (the WebUI returns to idle after 3 seconds).
8. CSRF protection: the localhost bypass requires the connection source, Host, and Origin to all be loopback (also blocks DNS rebinding). Session auth requires Origin to match Host when present, plus SameSite=Strict.
9. Auto-copy copies each newly recognized utterance (copying everything is a separate button).

## Known limitations and open issues
- **Opening the WebUI over http from another PC on the LAN means the browser won't allow mic or clipboard access** (a browser rule: these need a secure context). The API (FusenRust, etc.) works over the LAN. Using the mic from the LAN needs https (not covered by the current spec).
- Not verified with a real mic or a real browser (Chromium/Firefox) by hand. **Please check this.**
- The "admin API from the LAN is rejected when no password is set" check works by the connection-source IP; the live check was not done (verified only with Host spoofing against a server bound to localhost).
- Log rotation switches at the UTC date (tracing-appender's behavior). Times inside the log are local time.
- The Windows build is not verified (planned for Phase 2).
- The `testdata/` re-check from Phase 0 is still open (bench was run on the public samples).

## How to try it
```bash
cargo build --release
./target/release/koe --home <any directory> serve     # http://127.0.0.1:18790/
```
On the Models tab, "取得してロード" (download and load) kanaria-v1-q8 (about 280MB), then click "開始" (Start) on the Voice input tab.
