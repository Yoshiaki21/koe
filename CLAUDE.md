# CLAUDE.md

> このファイルはプロジェクトの進行に合わせて Claude Code 自身が更新していく「生きたドキュメント」です。
> 新規プロジェクト開始時はほぼ空の状態で構いません。実装が進むにつれて、下記のルールに従って自動的に育てていってください。

---

## Claude Codeへの指示（自己更新ルール）

あなたはこのプロジェクトで作業するたびに、以下のルールに従って本ファイル（CLAUDE.md）を更新してください。

### 更新すべきタイミング
- 新しいファイル/モジュール/ディレクトリを作成したとき
- 既存のアーキテクチャや設計方針を変更したとき（例: ライブラリの乗り換え、レイヤー構成の変更）
- 「今後も同じ説明をユーザーにさせそうだ」と感じたとき
- ユーザーから明示的に「CLAUDE.mdに書いて」と言われたとき

### 更新時の振る舞い
- 該当する章（下記「## 構成」参照）に、簡潔な箇条書きで追記する。長文の説明文は書かない。
- 「Critical Paths（ファイル所在表）」は特に優先して最新化する。何かを追加/変更したら、まずここを疑う。
- 迷ったら、ユーザーに聞かずにいったん追記し、後で「CLAUDE.mdのここを追記しました」と一言報告する。
- 冗長な履歴は残さない。古い情報は書き換える（変更履歴セクション以外は追記ではなく上書き優先）。
- コード規約・設計判断の「理由」も一言添える（例: 「認証は express-session を採用（JWT不要な単一サーバー構成のため）」）。

### 書かないこと
- 実装の詳細なロジック説明（コード自体やdocstringに書くべきもの）
- 一時的なタスクの進捗（TODOリストや作業ログはここに書かない）
- 憶測・未確定の設計（決まったことだけを書く）

---

## 構成

### 1. プロジェクト概要
日本語音声認識モデル Kanaria / Haas-ja / ReazonSpeech を sherpa-onnx 経由で Rust から使う、ローカル動作の音声入力サーバ `koe`。WebUI と HTTP/WebSocket API を持つ。

- 目的: ローカルで高速・高精度な日本語音声入力。FusenRust など他アプリからも使う
- 想定ユーザー: 個人。通常は LAN 内まで。インターネット公開はデプロイ B（Caddy＋Let's Encrypt、/admin はパスワード必須のモード）だけ（ユーザー決定）
- 仕様は `docs/SPEC.md`、作業ルールは `指示書.md`（フェーズ制・ポータブル構成・コーディング規約など。**作業前に必ず読む**）
- 進捗報告は `docs/progress/phase-N.md`。フェーズの終わりにユーザーの確認を待つ

### 2. 技術スタック
- 言語/フレームワーク: Rust stable 1.100（edition 2024）、Cargo workspace（resolver 3）
- DB: なし（`data/` 配下の JSON ファイル）
- 音声ファイル: symphonia 0.6（純 Rust。mp3/flac/ogg Vorbis/m4a AAC・ALAC/aiff/mkv。必要な形式だけ有効化）。wav はフェーズ0で確かめた hound のまま
- 主要ライブラリ: sherpa-onnx 2.0.4（ASR と silero VAD。静的リンク。ビルド済みライブラリは `target/sherpa-onnx-prebuilt/` にキャッシュ）、axum 0.8（ws）、tokio 1.54、reqwest 0.13（rustls）、toml_edit 0.25、argon2 0.6、rust-embed 8、clap 4.6、hound 3.5、regex、tracing（+ tracing-appender）
- WebUI: 素の HTML/JS/CSS（ビルド工程なし）。release ビルドで rust-embed により埋め込み（debug ビルドはディスクから読む）
- 音声デバイス: cpal 0.18（Linux は `pipewire` 機能。出力デバイスを入力として開くとループバック。`sink_default` は既定の出力に追従）。`koe-audio` に閉じ込める
- koe-client: reqwest 0.13 ＋ tokio-tungstenite 0.30（rustls）。FusenRust の fusen-client と同じ構成にそろえた
- 認識エンジン: `sherpa-transducer` のみ（ユーザー決定）。Kanaria は `model_type = "transducer"`、Haas-ja は sherpa-onnx 形式の変換版を `"nemo_transducer"`・`feature_dim = 128` で読む（自前の変換や ort は使わない）。ReazonSpeech k2 v2 ja-en は `"transducer"` で、`decoding_method = "modified_beam_search"`（greedy より CER が約3ポイント低い）

### 3. ディレクトリ構造 / Critical Paths（最重要）

| やりたいこと | 場所 |
|---|---|
| CLI のサブコマンドを追加・変更する | `crates/koe-server/src/main.rs` |
| API のルートを追加する | `crates/koe-server/src/server.rs`（ルーティング）、`api.rs`（クライアント API・WS）、`admin.rs`（管理 API） |
| 認証（トークン・パスワード・セッション・localhost 判定） | `crates/koe-server/src/auth.rs`、ミドルウェアは `api.rs` の `client_guard` / `admin_guard` |
| モデルのロード・取得・状態・state.json | `crates/koe-server/src/models.rs` |
| WS のセッション（/stream と /capture 共通の `run_session`、サーバ側の録音） | `crates/koe-server/src/api.rs` |
| サーバ側の録音の枠（同時に1つ）・管理者の停止 | `crates/koe-server/src/state.rs`（`claim_capture` など）、`admin.rs`（devices / stop） |
| 音声デバイスの列挙と録音（cpal） | `crates/koe-audio/src/lib.rs`（確認用の例：`examples/devices.rs`） |
| 他アプリ用クライアント | `crates/koe-client/src/lib.rs`、使い方は `crates/koe-client/README.md`、例は `examples/listen.rs` |
| ファイルの文字起こし API（`/transcribe/file`、NDJSON、一時ファイル） | `crates/koe-server/src/files.rs` |
| 長い音声を発話ごとに区切る・srt の書式 | `crates/koe-core/src/longform.rs` |
| 認識結果の後処理・履歴・デバッグ保存 | `crates/koe-server/src/state.rs`（`recognize_utterance`） |
| ログ（ファイル・WebUI 用の直近ログ） | `crates/koe-server/src/logging.rs` |
| bench / install-service | `crates/koe-server/src/bench.rs` / `service.rs` |
| config.toml の項目・既定値・書き戻し | `crates/koe-core/src/config.rs`（`DEFAULT_CONFIG_TOML` と構造体の両方を直す） |
| 発話の区切り（VAD・ptt・VAD が落とした音を音量で拾う） | `crates/koe-core/src/segmenter.rs` |
| 認識キュー（1本の専用スレッド。複数モデル・メインモデル・比較） | `crates/koe-core/src/queue.rs` |
| 比較モード（WS の compare、testdata への保存） | `crates/koe-server/src/state.rs`（`compare_utterance` / `save_compare`）、WebUI は `app.js` の「比較」 |
| 置換ルール | `crates/koe-core/src/postprocess.rs` |
| CER の計算 | `crates/koe-core/src/cer.rs` |
| モデルのプリセットを変更する | `crates/koe-core/models.toml`（バイナリに埋め込み。`<home>/models.toml` で上書き可）。項目の定義は `models.rs` の `ModelPreset` |
| モデル・VAD のファイルの置き場所や URL | `crates/koe-core/src/models.rs` |
| ダウンロード処理 | `crates/koe-core/src/download.rs` |
| 認識エンジンを追加する | `crates/koe-core/src/engine/`（`AsrEngine` trait と `create_engine`） |
| 音声ファイルの読み込み（wav は hound、他は symphonia。`AudioStream` で少しずつ）・リサンプリング・`AudioSource` | `crates/koe-core/src/audio.rs` |
| 基準ディレクトリ（config/models/data/logs の場所） | `crates/koe-core/src/paths.rs` |
| WebUI | `web/index.html`、`web/app.js`、`web/style.css`、`web/worklet.js`（マイク→16kHz s16le） |
| bench 用音声 | `testdata/`（音声は git 管理外） |
| 他のアプリ向けの API 仕様書（API を変えたら必ず直す） | `docs/API.md` |
| デプロイ（コンテナイメージ、podman Quadlet、docker compose、Caddy） | `deploy/`、手順は `docs/DEPLOY.md` |
| フェーズごとの報告 | `docs/progress/phase-N.md` |

### 4. 設計方針・規約
- 実行時のファイルはすべて `Home`（実行ファイルの親 or `--home`）配下。他の場所に書かない（ポータブル構成のため）
- 認識は同期 API。呼び出し側が `spawn_blocking` する（tokio ランタイムを止めないため）。キューは1本で FIFO
- Kanaria の出力の `▁` は空白に置換して trim（公式 recognize.py と同じ扱い）
- 推論スレッド数の既定は 4（フェーズ0の計測で 4 以上はほぼ頭打ち）。`[model].num_threads`
- 複数のモデルを同時にロードでき、1つがメイン（音声入力・API はメイン、比較モードは全部）。「メインとしてロード」は旧メインをアンロードする（メモリのため）
- 変換版モデルの revision はコミット SHA で固定する（タグがないため）
- クライアントトークンは FusenRust と同じ方式（`Authorization: Bearer`、接頭辞＋32バイト乱数の hex、SHA-256 hex を保存）で、接頭辞は `koe_`
- localhost の認証省略は、接続元・Host・Origin がすべてループバックのときだけ（DNS リバインディングと他サイトからの操作を防ぐため）
- 管理 API はクライアントトークンでは通さない。WebUI は Cookie セッション（HttpOnly、SameSite=Strict）
- config.toml の書き戻しは変わった値だけ toml_edit で差し替える（手書きのコメントを残すため）
- 認識結果のテキストは `debug.log_transcripts` のときだけログに出す
- クライアントはモデルを指定できない。例外はファイルの文字起こしで、ロード済みのモデルから選べる（ロードはさせない。ユーザー決定）
- ファイルの文字起こしは同時に1つ、発話ごとに認識キューへ積む（音声入力を長く待たせないため）
- VAD が発話と判定しなかった音も、音量が -40 dBFS 以上なら発話として認識する（`segmenter.rs` の `SoundTracker`。ファイル・音声入力・ptt 共通。silero VAD が声によって判定をしきい値の近くにし、はっきりした声を落とすため。ユーザー決定）。音の区間が VAD の発話と重なれば捨て、VAD の発話の語尾はその音の終わり＋200ms まで伸ばす。VAD が発話中の間は判定を待つ（順序を保ち、二重に認識しないため）。この発話は `standalone` で、api.rs が別の utt_id を振る
- WebUI の音声入力の結果は発話ごとに改行する。API の `text` には改行を入れない（整形はクライアントで。ユーザー決定）
- サーバ側の録音は WebSocket の接続と結びつける（接続が切れたら止める。クライアントが落ちてもマイクを開いたままにしないため）。ptt は `begin`〜`flush` の間だけ使う（音声が流れ続けるため）
- koe-client は koe-core に依存しない（sherpa-onnx を FusenRust に持ち込まないため。デバイスは koe-audio で共用）
- 開いたままの接続（SSE・WS・ファイルの文字起こし）は `Inner::shutdown` で閉じる。axum の graceful shutdown は接続が全部閉じるまで待つため（新しく常時接続を足すときは必ずこれを見る）。残っても5秒か2回目の Ctrl+C で終了
- パスワード必須のモード（`KOE_ADMIN_REQUIRE_PASSWORD`）：管理用パスワードは環境変数 `KOE_ADMIN_PASSWORD` だけ（12 文字以上、admin.json は無視）。なければ WebUI・管理 API は 404。localhost でも省略しない（公開するため）。WebUI は `KOE_WEBUI_PATH`（/admin）に置き、アセットは相対パスで読む
- コンテナでは `KOE_BIND` / `KOE_PORT` で待ち受けを上書きする（config.toml は書き換えない）。ホストのネットワーク（host）で動かす（localhost の認証省略と、LXC の中から管理するため）
- サーバ側の録音をコンテナでするには、ホストの `pipewire-0` ソケットを `/run/koe/` に渡し、`UserNS=keep-id` で UID をそろえる。イメージには `pipewire-bin`（client.conf のため）が要る
- cpal のストリームは専用スレッドで持つ（OS によってはスレッドをまたげないため）

### 5. よく使うコマンド

```bash
cargo build --release
./target/release/koe --home <dir> serve                 # http://127.0.0.1:18790/
./target/release/koe --home <dir> download kanaria-v1-q8
./target/release/koe --home <dir> transcribe a.mp3 [--model kanaria-v1-fp32] [--threads 4] [--format text|srt|tsv]
./target/release/koe --home <dir> bench testdata/ --model kanaria-v1-q8 kanaria-v1-fp32
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
cargo run -p koe-audio --example devices -- [mic|loopback] [デバイス ID]     # デバイスの一覧と2秒の録音
cargo run -p koe-client --example transcribe_file -- a.mp3 --url http://127.0.0.1:18790 [--model …]
cargo run -p koe-client --example listen -- --url http://127.0.0.1:18790 --source server-mic|server-loopback|local-mic [--mode ptt]
cargo check --target x86_64-pc-windows-msvc -p koe-audio                       # Windows 向けの確認（koe-audio だけ通る）
```
- 開発中は `--home` でリポジトリ外を指定する（`target/release/` にモデルや data が溜まらないように）
- WebUI の変更を release バイナリで確かめるときは再ビルドが必要（埋め込みのため）

### 6. 既知の制約・注意点
- **sherpa-onnx の VAD は大きな塊を一度に渡すと区切りを誤る**。必ず 512 サンプルずつ `accept_waveform` する
- VAD の `pre_roll_ms` は 400（200 だと語頭が欠けた。`min_silence_ms` より短く保つ）。`threshold` を下げると遅れが増え、0.2 以下は雑音で発話が終わらなくなる（計測は docs/progress/vad-tuning.md）
- silero VAD の判定は 32ms の窓の位置でも変わる。前に足す無音を 32ms ずらすだけで、同じ声を拾ったり落としたりした（testdata/アン_誕生日.wav の「ハッピーバースデー」。threshold 0.3 ならどの位置でも拾えた）。VAD の前に無音を流しても直らない
- ReazonSpeech は句読点を出さない。ホットワードも使えない（tokens.txt がバイトレベル BPE で bpe.model がない）
- Kanaria は長い発話（数十秒）だと後半の句読点が消える。短く区切るほうがよい
- Haas-ja v1.0 は発話の直前の無音が短いと最初の語を落とす → プリセットの `pad_ms = 300` で前後に無音を足している
- `haas-ja-v1.5-int8` は第三者の非公式変換。公式の `Haas-ja-v1.5-ONNX` は sherpa-onnx 形式ではないので読めない
- v1.5 の FP32 は sherpa-onnx 形式のものがないので入れていない（自前の変換はしないとユーザー決定。公式の変換が出たらプリセットに追加する）
- モデル取得では GET を先にまとめて送らない（読むまでの間に CDN に接続を切られる）。サイズは HEAD で調べる
- Linux のビルドには `libpipewire-0.3` の開発用ファイルと clang が要る（cpal の pipewire 機能）
- PipeWire はストリームを閉じると「Device disconnected」のエラーを出す → koe-audio で止める途中のエラーは捨てている
- 録音のテストは PipeWire の null sink（`pactl load-module module-null-sink`）と、そのモニターから作った仮想マイク（`module-remap-source`）に `pw-play --target` で流す（ユーザーのスピーカーで鳴らさない）。終わったら unload する
- テストで自分のサーバを起動するときは、ユーザーが 18790 番で koe を動かしていることがあるので、別のポートの home を使う
- **sherpa-onnx の LinearResampler に空の入力を渡すと、ときどき壊れた値（1e24 など）を返す**。空なら渡さない（Vorbis の最初のパケットで発覚。Haas v1.5 が NaN を出して JSON の解析に失敗した）
- Opus は symphonia が読めない（ブラウザの録音の webm も Opus）
- symphonia は「skipped junk」などの警告を大量に出す → ログのフィルタで `symphonia=error` にしている
- 数字は漢数字、英字は小文字半角で出る（CER 計測時の表記揺れに注意）
- LAN から http で WebUI を開くと、ブラウザがマイクとクリップボードを許可しない（secure context が必要）
- ログのローテーションは UTC の日付で切り替わる（tracing-appender の仕様）
- reqwest の既定 TLS は aws-lc-rs。Linux から Windows 向けにはビルドできない（aws-lc-sys が MSVC の C コンパイラを要る）。Windows でのビルドには Visual Studio Build Tools（「C++ によるデスクトップ開発」）が要る。これで Windows 上でビルド・動作することをユーザーが確認済み

### 7. 変更履歴（任意）
- 2026-12-20: フェーズ0完了。エンジンは sherpa-transducer に決定。SPEC.md を docs/ に移動
- 2026-12-20: フェーズ1完了（ユーザー確認済み。VAD の区切りの調整は最後に行う）
- 2026-12-20: フェーズ1.5完了（Haas-ja v1.0/v1.5、複数モデルのロード、比較モード。ユーザー確認済み）
- 2026-12-20: フェーズ2完了（koe-audio、/capture、koe-client、WebUI の入力元）。main にマージ
- 2026-12-20: ファイルの文字起こし（mp3 などの読み込み、/transcribe/file、WebUI のファイルタブ）と Ctrl+C の修正。Windows・CachyOS でユーザー確認済み。main にマージ
- 2026-12-20: README.md に使い方をまとめた（機能・CLI・API を変えたら README も直す）
- 2026-12-21: ReazonSpeech k2 v2 ja-en（hayamimi の日本語モデル）とプリセットの `decoding_method` を追加

---

**運用メモ（ユーザー向け）**
- ある程度育ってきたら、章ごとに `docs/` 配下へ分割してこのファイルからリンクする構成に移行することを検討してください（tududiのCLAUDE.mdのような形）。
- 定期的に「CLAUDE.mdを見直して、実態と合っていない箇所を修正して」とClaude Codeに依頼すると、陳腐化を防げます。
