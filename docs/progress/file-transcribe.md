# Report: file transcription (WebUI / API / koe-client) and more audio formats

Date: 2026-12-20 / Branch: `file-transcribe` (from `main` = phase 2)
Spec: "ファイルの文字起こし" at the end of section 16 in `docs/SPEC.md`, plus sections 7, 11.2, 14 and 15

## User decisions (2026-12-20)
1. Output: per-utterance results with timestamps, plus copy-all, .txt download and .srt download
2. Model: choose from the models already loaded (default is the main model). Loading is not possible from this path.
3. Scope: CLI, server API (client token auth) and koe-client

## What was implemented
- **Audio formats** (`koe-core/src/audio.rs`)
  - wav still goes through hound, the path verified in phase 0.
  - Other formats are read with symphonia 0.6, which is pure Rust: mp3, flac, ogg Vorbis, m4a/mp4 (AAC, ALAC), aiff, mkv/webm (Vorbis).
  - Everything is converted to 16 kHz mono.
  - `AudioStream` reads a file piece by piece, so long files never sit fully in memory.
  - Opus is not supported by symphonia. It gets a Japanese error that suggests converting the file.
- **Long files** (`koe-core/src/longform.rs`)
  - The file is split into utterances with silero VAD, using the `[vad]` settings from config.toml.
  - Each piece keeps its start and end time.
  - Includes srt helpers.
- **CLI** `koe transcribe <file>`
  - Any of the formats above.
  - Files over 55 s are split with VAD.
  - `--format text|srt|tsv` and `--postprocess`.
- **API**
  - `POST /api/v1/transcribe/file?name=&model=`
    - Body is the audio file, up to 2 GB.
    - Results stream back as NDJSON: `start` / `progress` / `segment` / `done` / `error`.
    - One job at a time (`file_busy`). Each utterance goes into the shared recognition queue, so voice input is not blocked for long.
    - The upload is stored in `<home>/data/tmp/` and deleted afterwards.
    - Disconnecting cancels the job.
    - Results are not added to history.
  - `POST /api/v1/transcribe` now also accepts mp3 and the other formats (`?name=` gives the format hint).
- **koe-client**
  - `transcribe_file(bytes, name, model) -> FileJob`, plus `FileJob::next_event() -> FileEvent`.
  - Example `examples/transcribe_file.rs`; README updated.
- **WebUI**: new 「ファイル」 tab:
  - Drop or choose a file, then pick a model from the loaded ones.
  - Shows upload and recognition progress, and timestamped results as they arrive.
  - Copy-all, .txt and .srt download, and cancel.

## Bug found and fixed
- **Symptom:** an ogg file sometimes failed with 「結果を取得できませんでした」 on Haas-ja v1.5.
- **Cause:** sherpa-onnx's `LinearResampler` sometimes returns garbage values (about 1e24) when it is given an empty input. Vorbis's first packet decodes to 0 samples, which produced that empty input. The garbage made the model output NaN, and the result JSON then failed to parse.
- **Fix:**
  - Empty input is never passed to the resampler.
  - A failed utterance is now skipped and counted (`skipped`) instead of aborting the whole file.

## Verification
- CLI (Kanaria q8 / Haas v1.5 int8):
  - Short 48 kHz stereo files in mp3/flac/ogg/m4a/aiff/mkv all gave the same text as the wav.
  - The 222 s file gave 24 utterances in every format.
  - srt/tsv output is correct.
  - RTF about 0.01.
- API, tested on port 18791:
  - NDJSON events arrive in order.
  - A model that is loaded but not the main one works.
  - Unloaded model → 409; opus → 400 before streaming; empty body → 400; a second job while one is running → 409 `file_busy`.
  - Disconnecting stops processing, and the next job is accepted right away.
  - The temp file is deleted.
  - While a 30-minute mp3 was being processed, `/transcribe` still answered in 0.1–0.26 s.
- Haas v1.5 on the ogg file: 0 failures in 20 repeats after the fix (it failed in about half the runs before).
- koe-client example: results stream in; the opus error is shown.
- WebUI, headless browser:
  - The model list shows only loaded models, with the main one first.
  - Progress and results appear during recognition.
  - 222 s of audio was processed in 2.4 s.
  - SRT text is correct.
  - Cancel works; an unsupported file shows the error.
- `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` all pass.

## Notes
- Uploads go through `XMLHttpRequest` so the upload progress can be shown. NDJSON is read incrementally from `responseText`.
- LAN access over http: copy-all may be blocked by the browser, but the downloads work.
