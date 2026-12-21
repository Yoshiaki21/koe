# koe 仕様書

最終更新：2026-12-19（チャットで仕様を確定した時点の版）

---

## 1. 目的と範囲
- 日本語の音声入力を、ローカルで高速かつ高精度に行うためのサーバ `koe` を作る。
- 認識エンジンは **Kanaria v1.0**（Parakeet-Inc、RNN-T、約2.6億パラメータ、Apache-2.0）。推論は **sherpa-onnx** の CPU 推論で行う。
- 操作は **ブラウザの WebUI** から行う。音声入力、モデル管理、トークン管理、設定をすべて WebUI でできるようにする。
- **HTTP/WebSocket API** を公開し、FusenRust などの他アプリから音声入力を使えるようにする。
- 個人利用。通常は LAN 内まで。インターネットに公開するのは、デプロイの B 構成（ドメイン＋ Let's Encrypt の https、管理はパスワード必須のモード）だけ（docs/DEPLOY.md）。

### 対象外（保留）
- IME 経由での入力（どのアプリにも直接入力できる方式）
- 話している途中の文字を表示する逐次表示（Kanaria は発話をまとめて認識する方式のため）

---

## 2. 用語
| 用語 | 意味 |
|---|---|
| 発話（utterance） | VAD または Push-to-talk で区切られた、1回分の音声区間 |
| セッション | 1つのクライアントが録音を開始してから停止するまでの単位 |
| クライアントトークン | 外部アプリが API を使うための Bearer トークン |
| 管理者 | WebUI の管理機能（モデル、トークン、設定）を操作できる人 |
| CER | 文字誤り率（Character Error Rate） |
| RTF | 処理時間 ÷ 音声の長さ（Real-Time Factor） |

---

## 3. 対象環境
- 第一の対象：CachyOS（KDE Plasma、Wayland、PipeWire）、x86_64。
- 第二の対象：Windows 11 x64。同じコードからビルドして動くこと。
- ブラウザ：Chromium 系と Firefox の最新版。
- GPU は使わない（CPU 推論。Kanaria の CPU 版 RTF は約0.016）。

---

## 4. 全体構成

### 4.1 Cargo workspace
```
koe/
├─ Cargo.toml              # workspace
├─ crates/
│  ├─ koe-core/            # エンジン、パイプライン、モデル管理、後処理、音声入力元の抽象化
│  ├─ koe-server/          # バイナリ名 koe。axum サーバ、CLI、WebUI 埋め込み、認証
│  ├─ koe-audio/           # cpal でのデバイスの列挙と録音（フェーズ2。server と client で共用）
│  └─ koe-client/          # 他アプリ用の薄いクライアント（フェーズ2で本実装。フェーズ1では空でよい）
├─ web/                    # WebUI の静的ファイル（素の HTML/JS/CSS。ビルド工程なし）
├─ tools/                  # 補助スクリプト（フェーズ1.5で export_haas.py など）
├─ testdata/               # bench 用の音声（git の管理対象外）
└─ docs/
```

### 4.2 主要な trait（koe-core）
```rust
/// 認識エンジン。モデルごとに実装する（Kanaria/sherpa-onnx、将来は Haas/ort など）
pub trait AsrEngine: Send + Sync {
    fn id(&self) -> &str;                       // 例："kanaria-v1-q8"
    fn sample_rate(&self) -> u32;               // 16000
    /// 1発話分の 16kHz モノラル f32 音声を認識する（同期処理。呼び出し側が spawn_blocking する）
    fn transcribe(&self, samples: &[f32]) -> Result<Transcript, EngineError>;
}

pub struct Transcript {
    pub text: String,       // エンジンが出力した生のテキスト
    pub decode_ms: u64,
}

/// 音声の入力元。OS ごとの差はこの実装の中に閉じ込める
pub trait AudioSource: Send {
    fn start(&mut self, sink: AudioSink) -> Result<(), AudioError>;   // 16kHz モノラル f32 を sink へ流す
    fn stop(&mut self) -> Result<(), AudioError>;
}
```
- フェーズ1の `AudioSource` 実装は `WsSource`（ブラウザから WebSocket で受け取る）だけ。
- フェーズ2で `CpalMicSource` と `LoopbackSource` を追加する（12章）。
- サンプリングレートの変換は `koe-core` の共通関数で行う（入力元がどのレートでも 16kHz に変換する）。

### 4.3 処理の流れ
```
AudioSource → [リサンプリング] → VAD（silero） → 発話バッファ → 認識キュー → AsrEngine
                                                                     ↓
                                     後処理（置換ルール） → イベントの送信（WebSocket / REST の応答）
```
- 認識キューは1本だけで、FIFO で1発話ずつ処理する（エンジンを複数のスレッドから同時に呼ばない）。
- 複数のセッションが同時にあってもよい。各セッションの発話は、同じキューに順番に入る。

---

## 5. ディレクトリ構成（ポータブル）
実行ファイルの場所を基準にする。`std::env::current_exe()` の親ディレクトリを使い、`--home <dir>` オプションで変更できるようにする。

```
koe/                      ← 任意の場所（Windows では書き込み可能な場所。例：D:\tools\koe）
├─ koe(.exe)
├─ config.toml            ← 初回起動時に既定値で生成する
├─ models/
│  ├─ Parakeet-Inc/kanaria/<revision>/onnx/v1_0/...
│  └─ vad/silero_vad.onnx
├─ data/
│  ├─ tokens.json         ← クライアントトークン（ハッシュ化して保存）
│  ├─ admin.json          ← 管理用パスワードのハッシュ
│  ├─ state.json          ← 最後にロードしたモデルなど
│  ├─ history.jsonl       ← 有効にしたときだけ作る
│  └─ recordings/         ← デバッグ用の録音。有効にしたときだけ作る
└─ logs/koe.log           ← 日ごとにローテーション
```

---

## 6. 設定

### 6.1 config.toml（既定値）
WebUI で変更した内容は `toml_edit` で書き戻し、手で書いたコメントを消さない。
```toml
[server]
bind = "127.0.0.1"       # LAN からも使うなら "0.0.0.0"
port = 18790

[model]
active = "kanaria-v1-q8" # 起動時にロードするモデル（state.json の値を優先）
autoload = true

[vad]
threshold = 0.5
min_silence_ms = 500     # この長さの無音で発話の終わりとみなす
min_speech_ms = 250      # これより短い発話は捨てる
max_utterance_sec = 30   # これを超えたら強制的に区切る（Kanaria の入力上限は約60秒）
pre_roll_ms = 400        # 発話の始まりの前に含める音声（min_silence_ms より短くする）

[postprocess]
replacements = [         # 上から順に適用する。regex = true なら正規表現として扱う
  # { from = "くろーど", to = "Claude", regex = false },
]

[browser_audio]          # WebUI からマイクを取得するときの既定値（WebUI で切り替え可能）
echo_cancellation = false
noise_suppression = true
auto_gain_control = true

[debug]
save_history = false
save_recordings = false
log_transcripts = false

[auth]
allow_localhost_without_login = true
```

### 6.2 models.toml（モデルのプリセット。バイナリに既定値を埋め込み、実行ファイルと同じ場所にあればそちらで上書き）
```toml
[[model]]
id = "kanaria-v1-q8"
name = "Kanaria v1.0（INT8）"
engine = "sherpa-transducer"   # フェーズ0で確定
repo = "Parakeet-Inc/kanaria"
revision = "v1.0"
files = ["onnx/v1_0/encoder.q8.onnx", "onnx/v1_0/decoder.onnx", "onnx/v1_0/joiner.onnx",
         "onnx/v1_0/tokens.txt", "onnx/v1_0/model.json"]
encoder = "onnx/v1_0/encoder.q8.onnx"

[[model]]
id = "kanaria-v1-fp32"
name = "Kanaria v1.0（FP32）"
engine = "sherpa-transducer"
repo = "Parakeet-Inc/kanaria"
revision = "v1.0"
files = ["onnx/v1_0/encoder.onnx", "onnx/v1_0/decoder.onnx", "onnx/v1_0/joiner.onnx",
         "onnx/v1_0/tokens.txt", "onnx/v1_0/model.json"]
encoder = "onnx/v1_0/encoder.onnx"
```
- revision `v1.0` は、モデルカードにある `hf download Parakeet-Inc/kanaria --revision v1.0` に合わせている。実在するかは実装時に確認すること。

---

## 7. モデル管理
- **指定したモデルをロードする。手元にファイルがなければ、ダウンロードしてからロードする**（Irodori-TTS と同じ方式）。
- ダウンロードは `reqwest` で `https://huggingface.co/{repo}/resolve/{revision}/{path}` から直接取得する。Hugging Face のキャッシュディレクトリは使わない。
  - 保存先は `models/{repo}/{revision}/{path}`。
  - `*.part` に書き込み、完了したら rename する（壊れたファイルを残さない）。
  - 進捗（受信バイト数／全体のバイト数）を WebUI に送る（SSE）。
  - ダウンロードを中断できるようにする。
- VAD のモデル（silero_vad.onnx）も、同じ仕組みで初回に取得する（取得元は sherpa-onnx 公式の配布先。URL は実装時に確認）。
- ロード、アンロード、切り替えは WebUI（管理者）からだけ行う。**外部クライアントからモデルは指定できない**（例外：ファイルの文字起こしでは、ロード済みのモデルから選べる。ロードはしない）。
- 切り替えたときは、処理中の発話を終えてから差し替え、接続中のクライアントに `model_changed` を通知する。
- 起動したときは `state.json` にある最後のモデルを自動でロードする（`autoload = true` の場合）。
- モデルがロードされていない間、API は 503 を返し、WebSocket には `model_not_loaded` を送る。

---

## 8. 音声パイプライン
- サーバ内部の音声形式：16kHz・モノラル・f32。
- 外部から受け取る形式：16kHz・モノラル・s16le（推奨）または f32le。`start` メッセージで指定する。16kHz 以外を受け取った場合はサーバで変換する。
- 2つの操作モード：
  - **vad**：録音している間、VAD で自動的に発話を区切り、発話ごとに結果を返す。
  - **ptt**（Push-to-talk）：クライアントが `flush` を送るまでの音声を1発話として扱う。VAD は無音を削るためだけに使う。
- 発話が `max_utterance_sec` を超えたら、その時点で区切って認識し、続きは次の発話として扱う。

---

## 9. 認識エンジン
- フェーズ1の実装：`SherpaTransducerEngine`（sherpa-onnx の Rust crate で OfflineRecognizer を transducer 設定で使う）。
- フェーズ0で sherpa-onnx が Kanaria を読めると確認したため、`OrtRnntEngine` は作らない（2026-12-20 決定）。
- Haas-ja も sherpa-onnx 形式の変換版を `SherpaTransducerEngine`（`model_type = "nemo_transducer"`）で読む。`OrtTdtEngine` は作らない（16章 フェーズ1.5）。

---

## 10. 後処理
- 置換ルール（`[postprocess].replacements`）を上から順に適用する。WebUI で編集できる。
- 句読点の自動付与はフェーズ1では行わない。フェーズ0で Kanaria の出力に句読点が含まれるかを調べ、報告すること。
- イベントには、後処理する前の `raw_text` と後処理した後の `text` の両方を含める。

---

## 11. API

他のアプリ向けの API の説明は `docs/API.md` にまとめている（この章を変えたら、そちらも直す）。

### 11.1 共通
- ベースパス：`/api/v1`
- 認証（13章）：
  - クライアント API：FusenRust と同じ形式のトークン認証（例：`Authorization: Bearer <token>`。正確な形式は FusenRust の実装に合わせる）。
  - ブラウザは WebSocket にヘッダーを付けられないため、`?token=` のクエリパラメータも受け付ける。WebUI は同じオリジンのセッション Cookie で認証する。
  - localhost からのアクセスで `allow_localhost_without_login = true` の場合は、認証を省略する。
- エラーは `{"error": {"code": "model_not_loaded", "message": "…"}}` の形で返す。

### 11.2 クライアント API
| メソッド | パス | 認証 | 内容 |
|---|---|---|---|
| GET | `/health` | 不要 | `{"status":"ok"}` |
| GET | `/status` | トークン | バージョン、ロード中のモデル、キューの長さ |
| POST | `/transcribe?name=` | トークン | 音声ファイル（wav・mp3 など。`name` は元のファイル名で、形式の手がかり）を送ると、1発話として認識して `final` と同じ形の JSON を返す。32MB まで |
| POST | `/transcribe/file?name=&model=` | トークン | 長い音声ファイルを発話ごとに区切って認識し、結果を NDJSON で順に返す（16章「ファイルの文字起こし」） |
| WS | `/stream` | トークン | 音声を送ると、認識イベントが返る（11.3） |

### 11.3 WebSocket `/api/v1/stream`
クライアントからサーバへ：
```jsonc
{"type":"start","sample_rate":16000,"format":"s16le","mode":"vad"}   // mode: "vad" | "ptt"
// その後、バイナリフレームで PCM を送る（100ms 程度ごとを推奨）
{"type":"flush"}   // ptt モード：ここまでを1発話として認識する
{"type":"stop"}    // セッションを終了する（残っている音声は認識してから閉じる）
```
サーバからクライアントへ：
```jsonc
{"type":"ready","model":"kanaria-v1-q8"}
{"type":"speech_start","utt_id":12}
{"type":"speech_end","utt_id":12,"audio_ms":2350}
{"type":"final","utt_id":12,"text":"…","raw_text":"…","model":"kanaria-v1-q8","audio_ms":2350,"decode_ms":41}
{"type":"model_changed","model":"…"}
{"type":"model_not_loaded"}
{"type":"error","code":"…","message":"…"}
```

### 11.4 管理 API（WebUI 用。管理者のセッションが必要）
| メソッド | パス | 内容 |
|---|---|---|
| POST | `/admin/login`、`/admin/logout` | 管理用パスワードでログインする |
| GET | `/admin/models` | プリセットの一覧と状態（未取得、取得中、取得済み、ロード中） |
| POST | `/admin/models/{id}/load`、`/admin/models/unload` | ロードとアンロード（未取得ならダウンロードしてからロード） |
| POST | `/admin/models/{id}/download/cancel` | ダウンロードの中断 |
| GET | `/admin/tokens` | 名前、作成日時、最終使用日時の一覧（トークン本体は返さない） |
| POST | `/admin/tokens` | `{"name":"…"}` で発行する。**応答にだけトークンの平文を含める**（1回だけ表示） |
| DELETE | `/admin/tokens/{id}` | 無効化する |
| GET/PUT | `/admin/config` | 設定の取得と更新（toml_edit で書き戻す） |
| PUT | `/admin/password` | 管理用パスワードの設定・変更 |
| GET | `/admin/events` | SSE。ダウンロードの進捗、モデルの状態変化、ログの抜粋 |
| GET | `/admin/history` | 直近の認識履歴（メモリ上に最大200件） |

---

## 12. 音声の入力元（フェーズ2の内容。フェーズ1では構造だけ用意する）
- `CpalMicSource`：cpal で PC のマイクを開く。
- `LoopbackSource`：再生中の音声を録音する。
  - Windows：WASAPI の出力デバイスを入力として開く（cpal はループバックモードに自動で切り替える）。DRM で保護された音声は録音できない。
  - Linux：cpal 0.18 の `pipewire` 機能で、出力デバイスを入力として開く（確認済み）。
- デバイスは WebUI の設定タブで選ぶ（クライアントからは指定できない）。
- サーバのマイクを使うセッションは、同時に1つまで。使用中にもう1つ要求が来たら 409 を返す。
- API は WebSocket の接続と録音を結びつける形（`WS /api/v1/capture`）に決定した（16章 フェーズ2）。

---

## 13. 認証
- **クライアントトークン**：WebUI のトークンタブで、名前を付けて発行する。
  - 平文は発行したときに1回だけ表示する。
  - 保存するのは SHA-256 のハッシュと、作成日時・最終使用日時（`data/tokens.json`）。
  - 比較は定数時間で行う。
  - 形式（接頭辞、長さ、ヘッダー名）は FusenRust に合わせる。
- **管理者**：パスワードは argon2 でハッシュ化して `data/admin.json` に保存する。ログインすると HttpOnly のセッション Cookie を発行する（セッションはメモリ上に保持し、再起動すると消える）。
- **localhost**：`allow_localhost_without_login = true` の場合、localhost からのアクセスは管理者としてもクライアントとしても認証なしで通す。初回の設定はここから行う。
- LAN から使う場合：管理用パスワードが未設定なら、LAN からの管理 API は拒否する。
- クライアントトークンで管理 API を呼ぶことはできない。

---

## 14. WebUI
- 素の HTML/JS/CSS を `web/` に置き、`rust-embed` でバイナリに埋め込む。表示は日本語だけ。
- タブ構成：

| タブ | 内容 |
|---|---|
| ファイル | 音声ファイルの選択（ドロップ）、モデルの選択（ロード済みのもの）、進捗、発話ごとの結果（時刻付き）、全文コピー、.txt・.srt で保存、中止 |
| 音声入力 | 開始・停止ボタン、Push-to-talk ボタン（押している間だけ録音。スペースキーでも操作可）、モード切り替え（vad/ptt）、音量メーター、状態表示（待機、発話中、認識中）、**テキストエリア（結果をカーソル位置に挿入）**、全文コピーボタン、発話ごとの履歴（処理時間付き）、自動コピーのオン・オフ |
| モデル | プリセットの一覧、状態、ダウンロードの進捗、ロード・アンロード・中断、ロード中のモデルの詳細 |
| トークン | 発行（名前を入力）、一覧、無効化、発行直後の1回だけの表示とコピー |
| 設定 | VAD のパラメータ、置換ルールの編集、ブラウザの音声処理（エコー除去、ノイズ抑制、自動音量調整）、bind とポート（再起動が必要と表示）、デバッグ用の設定、管理用パスワード。フェーズ2で入力デバイスの選択を追加 |
| 状態 | バージョン、キューの長さ、直近の処理時間と RTF、ログの抜粋 |

- ブラウザでの録音：`getUserMedia` → `AudioWorklet` で 16kHz の s16le に変換 → 約100ms ごとに WebSocket で送る。
- WebUI 自身は同じオリジンのセッション（または localhost の場合は認証の省略）で API を使う。

---

## 15. CLI
```
koe [serve] [--bind A] [--port P] [--webui-path /admin] [--admin-require-password]
                                  サーバを起動する（既定）。環境変数 KOE_BIND / KOE_PORT / KOE_WEBUI_PATH /
                                  KOE_ADMIN_REQUIRE_PASSWORD でも指定でき、config.toml より優先（書き戻さない）。
                                  管理用パスワードは環境変数 KOE_ADMIN_PASSWORD だけ（12 文字以上。あれば常に優先し、WebUI からは変えられない）。
                                  パスワード必須のモードでは、パスワードがなければ WebUI と管理 API は 404、localhost でも認証を省略しない。
                                  SIGINT と SIGTERM で終了
koe transcribe <file> [--model ID] [--format text|srt|tsv] [--postprocess]
                                  音声ファイルを認識して標準出力に出す（55秒を超えるものは VAD で区切る）
koe bench <dir> [--model ID ...]  CER と RTF を測定して表で出す
koe download <model-id>           モデルを取得するだけ
koe install-service               systemd のユーザーユニットを作る（Linux のみ。唯一の例外的な書き込み先）
共通オプション：--home <dir>（基準ディレクトリの変更）、--log-level
```
- `bench` の入力：`<dir>/*.wav` と、同じ名前の `*.txt`（正解テキスト）。
- `bench` の出力：ファイルごとの CER と、全体の CER（**strict**：空白を除いて比較、**flex**：NFKC で正規化し、句読点と記号を除いて比較）、RTF の平均と中央値。Markdown の表と CSV（`data/bench/日時.csv`）。

---

## 16. フェーズ定義

### フェーズ0：sherpa-onnx で Kanaria を読めるかの確認
- workspace の骨組み、モデルのダウンロード（7章）、`koe transcribe` を作る。
- **確認すること**：
  1. sherpa-onnx の OfflineRecognizer（transducer）で Kanaria の encoder・decoder・joiner を読み込めるか。必要なメタデータが足りない場合、ONNX のメタデータを書き足すことで読めるか。
  2. 公式の `recognize.py`（Python・ONNX Runtime）と同じ wav を認識させて、結果が一致するか。
  3. 出力に句読点が含まれるか。漢字とかなの出方。
  4. RTF（q8 と fp32）。
- **完了条件**：`docs/progress/phase-0.md` に上の結果と、採用するエンジン（`sherpa-transducer` か `ort-rnnt`）の提案を書き、ユーザーの判断を得る。
- テスト用の wav は、ユーザーが `testdata/` に用意する（短い文、長い文、専門用語を含む文。16kHz モノラル）。

### フェーズ1：サーバ、WebUI、ブラウザからの音声入力
- 4〜11章、13〜15章をすべて実装する（12章は trait と構造だけ）。
- **完了条件**：
  - ブラウザ（localhost）で話すと、発話ごとにテキストエリアに挿入される（vad と ptt の両方）。
  - WebUI からモデルのダウンロード、ロード、切り替えができる。
  - トークンを発行し、そのトークンで `/api/v1/transcribe` と `/api/v1/stream` を外部（curl と websocat など）から使える。トークンなしでは 401 になる。
  - 設定の変更が `config.toml` に反映され、コメントが残っている。
  - `koe bench testdata/` が動く。
  - 実行ファイルのディレクトリ以外に、ファイルが作られていない。

### フェーズ1.5：Haas-ja 対応と比較モード
（2026-12-20 にユーザーと決定。事前確認の結果は `docs/progress/phase-1.5-haas-precheck.md`）

#### モデルの追加
- 自前の変換（`tools/export_haas.py`）と `OrtTdtEngine` は**作らない**。sherpa-onnx 形式に変換済みの ONNX を取得し、既存の `sherpa-transducer` エンジンで `model_type = "nemo_transducer"` として読む。
- models.toml のプリセットに、省略可能な項目を追加する：
  - `model_type`（既定 `"transducer"`）、`feature_dim`（既定 80）
  - `decoder`、`joiner`、`tokens`（既定は encoder と同じディレクトリの `decoder.onnx`・`joiner.onnx`・`tokens.txt`）
- `revision` はコミットの SHA で固定する（変換版はタグがないため）。
- 追加するプリセット：

| id | 取得元 | 備考 |
|---|---|---|
| `haas-ja-v1-int8` | `csukuangfj/sherpa-onnx-nemo-haas-ja-v1.0-int8` | sherpa-onnx プロジェクトによる変換 |
| `haas-ja-v1-fp32` | `csukuangfj/sherpa-onnx-nemo-haas-ja-v1.0` | 同上。encoder の重みは `encoder.weights`（約2.4GB） |
| `haas-ja-v1.5-int8` | `sakurasui/Haas-ja-v1.5-sherpa-onnx-int8` | 第三者による非公式の変換。`feature_dim = 128` |

- 追加（2026-12-21）：ReazonSpeech k2 v2 ja-en（hayamimi が日本語に使っているもの）。プリセットに `decoding_method`（既定 `"greedy_search"`）を追加し、このモデルは `"modified_beam_search"` にする（計測は `docs/progress/reazonspeech.md`）

| id | 取得元 | 備考 |
|---|---|---|
| `reazonspeech-k2-ja-en-int8` | `csukuangfj/reazonspeech-k2-v2-ja-en` | sherpa-onnx プロジェクトによる配布。icefall の zipformer（`model_type` は既定のまま） |
| `reazonspeech-k2-ja-en-fp32` | 同上 | |

#### 複数のモデルのロード
- 複数のモデルを同時にロードできるようにする。そのうち1つを**メインモデル**とし、音声入力・`/transcribe`・`/stream` はメインモデルで認識する。
- 認識キューは1本のまま（モデルが複数でも、エンジンを同時に呼ばない）。
- 管理 API：
  - `POST /admin/models/{id}/load`：本文 `{"as":"primary"}`（既定）または `{"as":"additional"}`。
    - primary：ロード済みならメインに切り替えるだけ。未ロードならロードしてメインにし、それまでのメインモデルはアンロードする。
    - additional：メインを変えずに追加でロードする（メインがなければメインになる）。
  - `POST /admin/models/{id}/unload`：指定したモデルをアンロードする（メインをアンロードしたら、残りのうち最も古いものがメインになる）。
  - `POST /admin/models/unload`：すべてアンロードする。
  - `GET /admin/models` の各モデルに `primary`（真偽値）を追加する。
- メインモデルが変わったら `model_changed`、ロード済みのモデルがなくなったら `model_not_loaded` を送る。
- `state.json` にメインモデルと追加でロードしたモデルを保存し、起動時に両方を自動でロードする。
- `/status` に `loaded`（ロード済みのモデルの一覧）を追加する。

#### 比較モード
- WebSocket `/stream` の `start` に `"compare": true` を付けると、各発話をロード済みの全モデルで認識し、`final` の代わりに次のイベントを返す：
  ```jsonc
  {"type":"compare","utt_id":12,"audio_ms":2350,
   "results":[{"model":"kanaria-v1-q8","text":"…","raw_text":"…","decode_ms":41}, …]}   // メインモデルが先頭
  ```
  失敗したモデルは `{"model":"…","error":"…"}` とする。比較の結果は認識履歴に入れない。
- サーバは比較した発話の音声を、直近の 20 件までメモリに保持する。
- `POST /admin/compare/{utt_id}/save`（本文 `{"reference":"正解テキスト"}`）で、その音声と正解テキストを `<home>/testdata/<日時>-<utt_id>.wav` と `.txt` に保存する（`koe bench <home>/testdata` でそのまま測れる形）。
- WebUI に「比較」タブを追加する：
  - 読み上げる文（正解テキスト）の入力欄、録音（vad / ptt）、モデルごとの結果を横に並べた表（テキスト、処理時間、RTF、正解があれば CER の strict / flex）。
  - 「testdata に保存」ボタン（正解テキストが空なら保存できない）。
- モデルタブに、モデルごとの「メインにする」「追加でロード」「アンロード」と、メインの表示を追加する。

### フェーズ2：サーバ側での録音と FusenRust 連携
（2026-12-20 にユーザーと決定）

#### 方針
- 録音する場所は2通りとも使えるようにする：
  - **サーバ側で録音**：koe を動かしている PC のマイク、または再生中の音声（ループバック）。koe と同じ PC のアプリ（FusenRust など）と WebUI から使う。
  - **クライアント側で録音**：koe-client が自分の PC のマイクを開き、`/stream` に音声を送る。koe を別の PC で動かしている場合に使う。
- このフェーズの範囲は koe-client まで（FusenRust への組み込みは FusenRust のリポジトリで別に行う）。

#### 音声デバイス（新しい crate `koe-audio`）
- cpal 0.18 でデバイスを列挙して開き、モノラルの f32 にして渡すだけの小さな crate。koe-server と koe-client の両方が使う（koe-client が sherpa-onnx に依存しないように、koe-core とは分ける）。
- Linux：cpal の `pipewire` 機能を使う（フェーズ2の最初に確認済み。マイクも、出力デバイスを入力として開くループバックも動く。`sink_default` は既定の出力に追従する）。PipeWire が使えない環境では cpal の既定（ALSA）に切り替わり、ループバックは使えない。
- Windows：WASAPI。出力デバイスを入力として開くとループバックになる（cpal が自動で切り替える）。
- デバイスは cpal のデバイス ID（例：`pipewire:alsa_input.usb-…`）で指定する。空なら既定のデバイス。
- サンプリングレートとチャンネル数はデバイスの既定のまま開き、モノラルへの変換（チャンネルの平均）は koe-audio、16kHz への変換は従来どおりサーバで行う。

#### 設定（config.toml に追加）
```toml
[capture]                # サーバ側で録音するときのデバイス（WebUI の設定タブで選ぶ）
mic_device = ""          # 空なら既定のマイク
loopback_device = ""     # 空なら既定の出力（再生中の音声）
```
- 変更は次の録音の開始から反映する。

#### API
- `WS /api/v1/capture`（クライアントの認証。`/stream` と同じ）：サーバ側で録音するセッション。**WebSocket の接続と録音を結びつけ、接続が切れたら録音を止める**（クライアントが落ちてもマイクを開いたままにしないため）。
  ```jsonc
  {"type":"start","source":"mic","mode":"vad","levels":true}   // source: "mic" | "loopback"、levels は音量のイベントを受け取るか（既定 false）
  {"type":"begin"}   // ptt：押し始め。ここから flush までの音声を1発話にする（サーバ側の録音は止まらずに流れるため、押していない間の音声は捨てる）
  {"type":"flush"}   // ptt：離した
  {"type":"stop"}    // 残っている音声を認識してから閉じる
  ```
  サーバからのイベントは 11.3 と同じ。加えて：
  ```jsonc
  {"type":"ready","model":"…","source":"mic","device":"USB Audio アナログステレオ"}
  {"type":"level","rms":0.031}            // levels = true のとき約100msごと
  {"type":"error","code":"capture_busy","message":"…"}   // 別のセッションが録音中（HTTP の 409 に相当）。この後に接続を閉じる
  {"type":"error","code":"capture_failed","message":"…"} // デバイスを開けない、途中で切れた
  {"type":"capture_stopped","reason":"admin"}            // 管理者が止めた
  ```
  - サーバ側の録音は同時に1つまで。音声のバイナリは受け付けない。
  - 結果は認識履歴に入る（source は `capture-mic` / `capture-loopback`）。
- `GET /admin/capture/devices`：マイクとループバックに使えるデバイスの一覧（`{"mic":[{"id","name"}],"loopback":[…],"backend":"PipeWire"}`）。
- `POST /admin/capture/stop`：録音中のセッションを止める。
- `GET /status` に `capture`（録音中なら `{"source","device","since"}`、なければ null）を追加する。

#### koe-client（crate）
- 非同期（tokio）。HTTP は reqwest 0.13、WebSocket は tokio-tungstenite 0.30（FusenRust の fusen-client と同じ。rustls）。
- トークンは `Authorization: Bearer`。トークンなし（localhost の認証省略）でも使える。
- 機能：
  - `health()`、`status()`、`transcribe_wav(bytes)`
  - `server_capture(source, mode)`：`/capture` を使う
  - `stream(sample_rate, mode)`：`/stream` に自分で音声を送る（音声の出どころは呼び出し側）
  - `local_mic(device, mode)`：koe-audio でこの PC のマイクを開き、`/stream` に送る（`mic` 機能。既定で有効。Android などでは外せる）
  - いずれも同じセッションの型を返す：`next_event()` でイベントを受け取り、`flush()`・`stop()`（残りの結果を受け取ってから閉じる）・drop で切断。
- イベントは型付きの enum（`Ready`、`SpeechStart`、`SpeechEnd`、`Final`、`Level`、`ModelChanged`、`ModelNotLoaded`、`CaptureStopped`、`Error`）。知らない種類は `Other` にして無視できるようにする。
- 使い方の例：`crates/koe-client/examples/listen.rs`（`--url`、`--token`、`--source server-mic|server-loopback|local-mic`、`--mode vad|ptt`。結果を標準出力に出す）。

#### WebUI
- 音声入力タブに「入力元」を追加：ブラウザのマイク（従来）／サーバのマイク／再生中の音声。サーバ側の入力元は `/capture` を使い、音量メーターは `level` イベントで表示する。
- 設定タブに録音デバイスの選択（マイク・ループバック）を追加。
- 状態タブに録音中のセッションと「停止」ボタン。

#### 完了条件
- WebUI からサーバのマイク・再生中の音声で音声入力ができる（vad と ptt）。
- 2つ目の録音の要求は `capture_busy` で断られ、接続を切ると録音が止まる。
- koe-client の例で、サーバ側の録音・クライアント側の録音の両方で結果を受け取れる（トークンあり・なし）。
- Windows 向けにビルドが通る（実機での動作確認はユーザーが行う）。

### ファイルの文字起こし（フェーズ2の後に追加）
- 読める形式：wav（hound）と、symphonia（純 Rust）で mp3、flac、ogg（Vorbis）、m4a/mp4（AAC・ALAC）、aiff、mkv/webm（Vorbis など）。**Opus は読めない**（symphonia が対応していない。変換を案内するエラーを返す）。
- どれも 16kHz モノラルに変換してから認識する（チャンネルは平均、リサンプリングは sherpa-onnx の LinearResampler）。
- 長いファイルは少しずつ読み、silero VAD（config の `[vad]` と同じ設定）で発話ごとに区切って、区切れたところから認識する（メモリに全部を持たない）。
- `POST /api/v1/transcribe/file?name=<元のファイル名>&model=<ロード済みのモデル>`（本文は音声ファイル。2GB まで）
  - モデルを省略するとメインモデル。ロードされていないモデルは 409 `model_not_loaded`。
  - 同時に1つまで（処理中なら 409 `file_busy`）。音声入力と同じ認識キューに並ぶ（発話ごとなので、音声入力が長く待たされない）。
  - 受け取ったファイルはいったん `<home>/data/tmp/` に置き、終わったら消す（起動時にも残りを消す）。
  - 読めない形式は、結果を返し始める前に 400 `invalid_audio`。
  - 応答は NDJSON（`application/x-ndjson`）で、1行に1つ：
    - `{"type":"start","model","name","duration_ms"}`
    - `{"type":"progress","position_ms"}`（約10秒ごと）
    - `{"type":"segment","index","start_ms","end_ms","text","raw_text","decode_ms"}`（置換ルールを適用。空の結果は送らない）
    - `{"type":"done","duration_ms","segments","skipped","decode_ms","elapsed_ms"}`（`skipped` は認識に失敗して飛ばした発話の数）
    - `{"type":"error","code","message"}`
  - 接続が切れたら処理をやめる。結果は履歴に入れない。テキストは `debug.log_transcripts` のときだけログに出す。
- koe-client：`transcribe_file(bytes, name, model) -> FileJob`、`FileJob::next_event() -> FileEvent`。例 `examples/transcribe_file.rs`。

## 17. 未確定事項と要確認事項
| 項目 | いつ確認するか |
|---|---|
| Kanaria を sherpa-onnx で読めるか、メタデータの追加が必要か | フェーズ0 |
| Kanaria の出力に句読点が含まれるか | フェーズ0 |
| `revision = "v1.0"` が Hugging Face に実在するか | フェーズ0 |
| silero_vad.onnx の取得元 URL | フェーズ0 |
| FusenRust のトークン形式とヘッダー名 | フェーズ1の開始時 |
| cpal 0.18 で Linux の `.monitor` ソースを開けるか | 解決済み（`pipewire` 機能で開ける。`pulseaudio` 機能でも `.monitor` を開けた） |
| Haas-ja の ONNX 変換と、KDA の状態の扱い | 解決済み（sherpa-onnx 形式の変換版を使う） |
