# Phase 1.5 report: Haas-ja support and comparison mode

Date: 2026-12-20 / Branch: `phase-1.5` (branched from `phase-1`)
Detailed spec: "Phase 1.5" in section 16 of `docs/SPEC.md` (written at the start of this phase, based on the user's decisions)

## User decisions (2026-12-20)
1. Haas uses the official sherpa-onnx conversion (no own conversion or OrtTdtEngine)
2. Presets: both int8 and fp32
3. Comparison mode: multiple models can be loaded; one is the main model
4. Also checked whether Haas-ja-v1.5 works → it does, added as a preset

## What was implemented
- **Presets** (`crates/koe-core/models.toml`): added `haas-ja-v1-int8`, `haas-ja-v1-fp32`, `haas-ja-v1.5-int8` (revision pinned to a commit SHA).
  New optional fields: `model_type`, `feature_dim`, `decoder`, `joiner`, `tokens`, `pad_ms`.
- **Multiple model loading** (`queue.rs`, `koe-server/src/models.rs`):
  - "Load as main" (replaces the current main; the old main is unloaded) / "Load additionally" / "Make main" / "Unload" per model / "Unload all"
  - state.json now stores the additionally loaded models too; all of them are restored on startup
  - `/status` and `GET /admin/models` include the loaded list and the main flag
- **Comparison mode**:
  - Adding `"compare": true` to the WS `start` returns a `compare` event per utterance (results from all loaded models; main model first)
  - Keeps the audio of the last 20 compared utterances; `POST /admin/compare/{utt_id}/save` saves wav + txt to `<home>/testdata/`
  - New WebUI "Comparison" tab: reference text, recording (vad/ptt), per-model results, processing time, RTF, CER (strict/flex, computed in the browser with the same normalization as the server), save to testdata
  - Models tab buttons and "Main" badge
- The recorder is shared between the voice-input tab and the comparison tab (only one can record at a time)

## Verification results

| Item | Result |
|---|---|
| Load Haas v1.0 int8 / fp32 and v1.5 int8 | OK (via the API and the WebUI) |
| Download only the missing files | OK (only v1.5's LICENSE was fetched) |
| Multiple loads, switching the main, unloading one, all of them restored on restart | OK |
| `/transcribe` uses the main model | OK |
| WS comparison mode | OK (Python client and the browser) |
| Saving to testdata (rejected when the reference is empty; 404 for a non-kept utterance) | OK. The saved data could be measured as-is with `koe bench <home>/testdata` |
| WebUI comparison tab (headless Firefox, fake mic, 48kHz) | OK: two utterances showed two models' results side by side with CER, and saving worked |
| No regression in the voice-input tab | OK |
| fmt / clippy -D warnings / tests (11 tests; added multi-model tests for the queue) | OK |

### bench (public samples, 5 files, whole files, 4 threads)
| Model | CER strict | CER flex | Mean RTF |
|---|---:|---:|---:|
| kanaria-v1-q8 | 10.53% | 8.59% | 0.0070 |
| kanaria-v1-fp32 | 10.53% | 8.59% | 0.0113 |
| haas-ja-v1-int8 | 9.57% | 5.56% | 0.0219 |
| haas-ja-v1-fp32 | 9.57% | 5.56% | 0.0247 |
| haas-ja-v1.5-int8 | 10.05% | 5.56% | 0.0136 |

- Most of the error comes from notation differences in the reference text (hiragana-only, full-width digits). Haas uses Arabic numerals, so its flex CER is lower.
- Memory: about 2.1GB with Haas v1.5 int8 + v1.0 int8 loaded together (server RSS).

## Problem found and fixed
- **Haas-ja v1.0 (both int8 and fp32) drops the first word when there's little silence before the utterance** (e.g., 「ヤンバルクイナ」→「クイナ」、「早く」dropped). This happened only on VAD-cut utterances (pre_roll 200ms); whole files were fine.
  Adding 300ms of silence at both ends made it correct, so the preset option `pad_ms` was added (Haas presets use 300, Kanaria uses 0 / unchanged).
  v1.5 did not show this, but it was set to 300 to match.

- **Model downloads failed with "通信エラー: error decoding response body"** (found in the user's testing; Haas v1.0 FP32 failed every time).
  Cause: all GET requests were sent up front to learn the sizes, then the bodies were read one by one. While the large encoder was downloading, the CDN closed the other idle connections (not a rate limit).
  Fix: sizes come from HEAD; each GET is sent right before its body is read; a dropped transfer resumes with Range (up to 3 retries); a stall of 60 s is an error.
  Checked: Haas v1.0 FP32 (2.5 GB) into an empty home → success, sha256 matches. Added a test with a local server that drops the connection mid-body.

## Known limitations and open issues
- `haas-ja-v1.5-int8` is a **third-party unofficial conversion** (sakurasui, Apache-2.0; NOTICE describes the changes). Only the "verbatim" mode is included.
- The 2026-12-14 official `third-intelligence/Haas-ja-v1.5-ONNX` is a different layout from sherpa-onnx (split encoder weights, a separate decoder_step, etc.) and cannot be read by the current engine, so it is not used.
- Comparison results and CER are computed on the text after replacement rules are applied (the pre-replacement text shows on hover).
- Comparison mode feeds all loaded models through the same queue, so while comparing, voice input from other sessions waits behind it.
- VAD segmentation tuning is held off per user instruction (to be done last). `pad_ms` is a separate, model-specific fix.
