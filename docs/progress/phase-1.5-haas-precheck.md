# Pre-check: Can Haas-ja-v1.0 be used with sherpa-onnx?

Date: 2026-12-20 / A pre-check of phase 1.5. koe's code is unchanged; tested with a throwaway program outside the repo (sherpa-onnx crate 2.0.4, the same version koe uses).

## Conclusion
- **It does not load with koe's current `sherpa-transducer` setting (`model_type = "transducer"`, icefall format).**
  Error: `offline-transducer-model.cc:InitDecoder:303 'vocab_size' does not exist in the metadata`
- **With `model_type = "nemo_transducer"` (or unspecified/auto-detect), it loads and recognizes correctly.** The OfflineRecognizer is the same, so it fits inside `SherpaTransducerEngine` by just switching model_type.
- The ONNX used is the **sherpa-onnx official conversion** (built from the `.nemo` by the sherpa-onnx project with `scripts/nemo/haas-ja-v1.0/`):
  - `csukuangfj/sherpa-onnx-nemo-haas-ja-v1.0` (fp32, commit `2819c62`, encoder.onnx + encoder.weights 2.4GB)
  - `csukuangfj/sherpa-onnx-nemo-haas-ja-v1.0-int8` (int8, commit `590e659`, encoder.int8.onnx 652MB)
  - The original `third-intelligence/Haas-ja-v1.0` has only model card changes since 2026-10-22 (the weights are the same as at conversion time)
- The metadata sherpa-onnx reads: `is_tdt=1`, `decoder_state_dim=20480` (the KDA prediction network's state), `feat_dim=128`, `subsampling_factor=8`, `normalize_type=per_feature`, `vocab_size=3072` (+blank), `num_durations=5`. The crate 2.0.4 supports TDT and KDA decoders.

## Recognition results (greedy, 4 threads)
| wav | Haas int8 | Haas fp32 | (Reference) Kanaria q8 |
|---|---|---|---|
| 1 | …交通への影響、暴風雪や高波に警戒するとともに雪崩や… | …影響、…とともに、雪崩や… | no commas |
| 2 | 早くおじいさんにあの男の話を聞かせたかったのです。 | same | same |
| 3 | …出会いは18歳の時だった。 | same | 十八歳 |
| 4 | h2aは、…1回の…およそ100億円と、… | same | 一回 / 百億円, no comma after h2aは |
| 5 | 持ち主とはぐれた傘が風で舞い看板も… | same | same |
| test_ja_1 | 日本語ちゃんと**聞いといて**ますか?… | 日本語ちゃんと**聞いて**ますか?… | — |
| test_ja_2 | この**機会**が日本語を… | この**機械**が日本語を… | — |

- Haas uses **Arabic numerals** and outputs **more commas** than Kanaria. `?` is half-width.
- Differences between int8 and fp32 appeared in 2 of 7 files (fp32 is correct in test_ja_2).
- 50.5 s concatenated audio: punctuation does not disappear in the second half as it does with Kanaria, but in **fp32, sentence endings were dropped in two places** (「呼びかけてい」「なっていま」). Same as the official card's note (split at silence into ≤30 s), so cutting with VAD is a prerequisite.

## Speed and memory (1.wav, 13.43 s, median of 5 decode-only runs)
| Model | 1 thread | 4 threads | 8 threads | 16 threads |
|---|---|---|---|---|
| Haas int8 | 702ms (0.052) | 276ms (0.021) | 227ms (0.017) | 270ms (0.020) |
| Haas fp32 | 975ms (0.073) | 299ms (0.022) | 241ms (0.018) | 237ms (0.018) |
| (Reference) Kanaria q8 | 199ms (0.015) | 86ms (0.0064) | 91ms (0.0068) | — |

- At 4 threads, Haas is about **3× slower** than Kanaria q8 (still RTF 0.02, far faster than real time).
- Load time: about 1.0–1.2 s. Peak RSS (including the 50 s audio): int8 about 1.9GB, fp32 about 3.5GB.

## Impact on SPEC Phase 1.5 (proposal; not yet implemented)
- The SPEC's `tools/export_haas.py` (our own ONNX conversion) and `OrtTdtEngine` (our own TDT greedy search in ort) are **likely unnecessary**.
- Instead, add a value specifying model_type to the presets in models.toml (e.g., `engine = "sherpa-nemo-transducer"` or `model_type = "nemo_transducer"`), and make the file names (`decoder.int8.onnx`, etc.) specifiable in the presets as well.
- To be decided at the start of Phase 1.5. Not touched now.
