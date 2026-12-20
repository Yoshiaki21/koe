# Report: VAD segmentation tuning (defaults only)

Date: 2026-12-20 / Branch: `vad-tuning`

## User decisions
- Symptom: the start or end of an utterance gets cut off
- Input: browser mic
- Approach: change only the default values (no change to how segmentation works)

## How it was measured
- Data: the user's 10 recordings in `testdata/`.
  - Speech is about -36 dBFS and the background about -87 dBFS: browser noise suppression is on.
- Each file got 1 s of silence before it and 1.5 s after, plus a weak noise floor at the background level. It was then fed to the `Segmenter` in 100 ms chunks, the way the browser sends audio.
- Measured for each setting:
  - Whether the cut points lie outside the speech range (energy-based). A negative margin means speech was cut.
  - CER (flex) of the segmented audio compared with recognizing the whole file.
  - The time from the end of speech to the cut.
- Conditions:
  - Volume ×1 / ×0.3 / ×0.1.
  - Continuous speech: all files joined with 0.6 s or 1 s gaps.
  - Models: Kanaria q8 and Haas v1.0 int8.
- The tool is a throwaway program outside the repository.

## Findings
- **Most of the cuts were at the start of an utterance.**
  - With `pre_roll_ms = 200`, 2 of 10 utterances lost their start at normal volume, and 3 of 10 at ×0.3. Example: the 「こ」 of 「この件」.
  - `pre_roll_ms = 400` or `500` removed all cuts at normal volume.
  - Kanaria CER at normal volume: 11.1 % → 8.0 %, better than recognizing the whole file (9.9 %).
  - The time to the cut does not change, because only the start is extended.
- In continuous speech, `pre_roll` up to 500 did not reach into the previous utterance and produced no duplicated words.
  - Kanaria CER: gap 0.6 s 10.5 % → 8.6 %; gap 1 s 10.5 % → 8.6 %.
- **Lowering `threshold` had mixed effects.** It helps a little at low volume but:
  - It makes the time to the cut longer (median 620 ms at 0.5 → 820 ms at 0.2).
  - Too low (≤ 0.2) makes the VAD treat faint noise as speech, so the utterance never ends.
- The end of an utterance was cut only at very low volume (×0.1), and no default fixes that safely.

## Change
- `[vad] pre_roll_ms`: 200 → **400**.
  - It is kept below `min_silence_ms` (500) so the previous utterance's tail cannot leak in.
- `threshold`, `min_silence_ms` and `min_speech_ms` are unchanged.

## Note for existing installs
- `config.toml` already holds `pre_roll_ms = 200`, so existing installs need a manual change.
- Change it in the WebUI: Settings → 「発話の前に含める音声（ms）」 → 400. It applies from the next session.
