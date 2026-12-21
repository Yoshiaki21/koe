# ReazonSpeech k2 v2 ja-en の追加

hayamimi（oboroge0/hayamimi）は Python のアプリで、モデルではない。日本語の認識には ReazonSpeech k2 Zipformer ja-en（2025-01-17）を sherpa-onnx で使っている。koe にはこの認識モデルだけを入れた（句読点の BERT・ITN・2回目のデコードなど、アプリ側の処理は入れていない）。

## 実装した内容
- プリセットに `decoding_method` を追加した（既定 `"greedy_search"`。`engine/sherpa.rs` がこの値を使う）
- `models.toml` に `reazonspeech-k2-ja-en-int8` / `-fp32` を追加した
  - 取得元 `csukuangfj/reazonspeech-k2-v2-ja-en`、コミット `12b44671ff48b9aed622551d64e02fea9a2cf870`、Apache-2.0
  - `model_type` は既定の `"transducer"`、`feature_dim` は 80、`decoding_method = "modified_beam_search"`
  - encoder int8 の sha256 は hayamimi の仕様書（`docs/spec/ja_pipeline.ja.md`）と一致した（`ead1579e…`）

## 検証の結果
`koe bench testdata/`（10 ファイル、CPU 4 スレッド）

| モデル | CER strict | CER flex | RTF 平均 |
|---|---:|---:|---:|
| kanaria-v1-q8 | 11.31% | 9.88% | 0.0086 |
| kanaria-v1-fp32 | 11.90% | 10.49% | 0.0140 |
| haas-ja-v1-int8 | 12.50% | 10.49% | 0.0253 |
| reazonspeech-k2-ja-en-int8 | 13.10% | 9.88% | 0.0087 |
| reazonspeech-k2-ja-en-fp32 | 13.69% | 10.49% | 0.0104 |
| （参考）ReazonSpeech int8・greedy_search | 16.07% | 12.96% | 0.0064 |
| （参考）ReazonSpeech int8・pad_ms = 300 | 11.90% | 8.64% | 0.0085 |

- 句読点を除いた flex では Kanaria INT8 と同じ。strict の差はほぼ句読点（ReazonSpeech は句読点を出さない）
- beam は greedy より CER が約 3 ポイント低い（hayamimi の計測と同じ向き）。遅くなるが RTF 0.009 程度
- pad_ms = 300 の差は 003 の「きょう→今日」の表記だけで、006 は逆に悪くなった。語頭が欠けた例はないので、プリセットには入れていない
- 誤りの例：「段落に移動→階段にどう」「明日→今日」「車中泊→中学」「返信→返事」

## 制約・未解決
- 句読点が出ない。hayamimi は BERT の句読点モデル（ONNX Runtime ＋ MeCab が必要）で補っているが、入れていない
- ホットワードは使えない（tokens.txt がバイトレベル BPE で、bpe.model がない）。koe は使っていないので影響なし
- testdata は短い発話 10 件だけ。長い音声や音声入力（VAD の区切り）での語頭の欠けは、比較モードで確かめる必要がある
