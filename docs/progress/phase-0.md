# フェーズ0 報告：sherpa-onnx で Kanaria を読めるかの確認

作業日：2026-12-20 ／ ブランチ：`phase-0`

## 結論
- **sherpa-onnx（crate 2.0.4）の OfflineRecognizer（transducer）で、Kanaria v1.0 をそのまま読み込めた。ONNX のメタデータの追加は不要。**
- 公式 `recognize.py`（Python・ONNX Runtime 1.24.4）と、q8・fp32 の両方で 5/5 件、出力が完全に一致した。
- **提案：エンジンは `sherpa-transducer` を採用する**（`ort-rnnt` は不要）。models.toml の `engine` は現状のままでよい。

## 実装した内容
- Cargo workspace（`crates/koe-core`、`crates/koe-server`（バイナリ名 `koe`）、`crates/koe-client`（空））
- `koe-core`
  - `paths.rs`：ポータブル構成の基準ディレクトリ（`current_exe()` の親、`--home` で変更）
  - `models.rs`：models.toml（バイナリに埋め込み。`<home>/models.toml` があれば上書き）、VAD の取得元 URL
  - `download.rs`：`reqwest` で HF から直接取得。`*.part` に書いて rename、進捗コールバック、`CancellationToken` で中断
  - `engine/`：`AsrEngine` trait、`SherpaTransducerEngine`
  - `audio.rs`：`AudioSource` trait（構造のみ）、wav の読み込み、16kHz へのリサンプリング（sherpa-onnx の LinearResampler）
- `koe-server`：CLI（`koe transcribe <wav> [--model ID] [--threads N]`、`koe download <model-id>`、`--home`、`--log-level`）。`serve` はフェーズ1で実装。

## 検証の結果

### 環境
- CachyOS x86_64、32 スレッド、Rust 1.100.1
- テスト音声：`testdata/` が未用意のため、仮に公開サンプル（`csukuangfj/reazonspeech-k2-v2` の test_wavs 1〜5、16kHz モノラル、6.2〜14.0 秒）を使用。**ユーザーが用意する音声での再確認は未実施。**

### 1. 読み込み
- `model_type = "transducer"`、`decoding_method = "greedy_search"` の設定で、警告なしに読み込めた（読み込み時間：q8 で約 260ms）。
- バイナリは sherpa-onnx を静的リンク（`ldd` で依存は libstdc++/libm/libgcc_s/libc のみ）。サイズ約 50MB。

### 2. 公式 recognize.py との一致
```
for p in q8 fp32; for i in 1..5: recognize.py と koe transcribe の出力を比較 → 10/10 一致
```
| wav | 出力（q8・fp32 共通） | 正解（参考） |
|---|---|---|
| 1 | 気象庁は雪や路面の凍結による交通への影響暴風雪や高波に警戒するとともに雪崩や屋根からの落雪にも十分注意するよう呼びかけています。 | 気象庁は、雪や…影響、暴風雪や…するとともに、雪崩や… |
| 2 | 早くおじいさんにあの男の話を聞かせたかったのです。 | はやくおじいさんにあのおとこのはなしをきかせたかったのです。（正解がかな表記） |
| 3 | ヤンバルクイナとの出会いは十八歳の時だった。 | …は１８歳の時だった。 |
| 4 | h2aは打ち上げの成功率は高い一方、一回の打ち上げ費用がおよそ百億円と、高額であることが課題となっていました。 | Ｈ２Ａは、…１回の…およそ１００億円と、… |
| 5 | 持ち主とはぐれた傘が風で舞い看板もなぎ倒されてしまったようです。 | （同じ） |

### 3. 句読点・表記の傾向
- **句読点は出力される**（語彙に `、` `。` `？` `！` `．` `・` がある）。ただし読点は省かれることが多い（wav1 は読点ゼロ）。
- **長い音声では後半の句読点が消える**：5件を連結した 50.5 秒の音声では、最初の文以外の句読点がすべて消えた（文字自体は同じ）。VAD で短く区切るほうが句読点の点で有利。
- 数字は漢数字（「十八歳」「百億円」「一回」）。英字は小文字の半角（「h2a」）。
- かな・漢字は一般的な漢字かな混じりで出る（wav2 の正解はかな表記だが、出力は「早く」「男」「話」「聞かせ」）。
- → CER を測るときは、正解テキストの表記の揺れ（数字、全角英数、句読点）の影響が大きい。bench の flex（NFKC＋句読点除去）だけでは数字表記の差は吸収できない点に注意。

### 4. RTF（decode のみ。6回中、最初の1回を除く5回の中央値）
| 音声 | モデル | 1スレッド | 4スレッド | 8スレッド |
|---|---|---|---|---|
| wav1（13.43s） | q8 | 199ms（0.015） | **86ms（0.0064）** | 91ms（0.0068） |
| wav1（13.43s） | fp32 | 398ms（0.030） | 140ms（0.0104） | 128ms（0.0095） |
| wav3（6.23s） | q8 | 98ms（0.016） | **53ms（0.0085）** | 53ms（0.0085） |
| wav3（6.23s） | fp32 | 204ms（0.033） | 79ms（0.0127） | 72ms（0.0116） |
| 連結（50.5s） | q8 | — | 354ms（0.0070） | — |
| 連結（50.5s） | fp32 | — | 579ms（0.0115） | — |

- ピークメモリ（RSS、50.5 秒の音声）：q8 約 790MB、fp32 約 1.8GB。
- 4 スレッドでほぼ頭打ち。既定値は 4 スレッドがよさそう。
- q8 と fp32 で出力の差は今回の 5 件では無かった。

### 5. その他
- HF の `revision = "v1.0"` はタグとして実在（`refs/tags/v1.0`）。
- 取得したファイルの sha256 は `model.json` の値とすべて一致。
- silero VAD の取得元：`https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx`（643,854 バイト。取得を確認済み。VAD での区切りはフェーズ1で実装）。
- ダウンロードを Ctrl+C で中断すると、`*.part` は削除され、壊れたファイルは残らないことを確認。
- `cargo fmt` / `cargo clippy --workspace --all-targets -- -D warnings` / `cargo test --workspace` は通過。

## 判明した制約・未解決事項
1. **ユーザーの `testdata/` での確認が未実施**（短い文、長い文、専門用語を含む文）。用意してもらえれば同じ手順で再確認する。
2. 長い発話では句読点が消える。`max_utterance_sec = 30` のままでよいか、フェーズ1で VAD の区切り方と合わせて検討の余地あり。
3. ドキュメント配置：指示書が `docs/SPEC.md` を参照していたため、`SPEC.md` を `docs/SPEC.md` に移動した。
4. `koe transcribe` に、計測用の隠しオプション `--repeat N` と、推論スレッド数の `--threads N`（既定 4）を追加した（仕様にないオプション）。スレッド数はフェーズ1で config.toml に入れるか要相談。
5. reqwest 0.13 の既定の TLS（rustls + aws-lc-rs）を使用。Windows でのビルドで aws-lc-rs が追加のツール（cmake/NASM）を要求する可能性があり、フェーズ2の Windows ビルド時に確認が必要。

## ユーザーに判断してほしいこと
- エンジンは **`sherpa-transducer` で確定してよいか**。
- フェーズ1に進んでよいか（`testdata/` の再確認を先にするかどうかも含めて）。
