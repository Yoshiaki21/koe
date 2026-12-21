# koe

ローカルで動く日本語の音声入力サーバです。日本語の音声認識モデル **Kanaria** と **Haas-ja** を [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) で動かします。ブラウザの WebUI、コマンドライン、HTTP/WebSocket API から使えます。

- 音声はすべて手元の PC で処理します（クラウドには送りません）
- 実行ファイルは1つです（WebUI を埋め込み、sherpa-onnx を静的リンク）
- 実行ファイルのあるフォルダの外にはファイルを書きません（持ち運べる構成）
- Linux（PipeWire）と Windows で動作を確認しています

## できること

- **音声入力**：話すと発話ごとに文字になり、テキストエリアのカーソル位置に入ります
  - **自動で区切る（VAD）**か、**押している間だけ（Push-to-talk）**を選べます
  - 入力元は3つから選べます
    - ブラウザのマイク
    - サーバの PC のマイク
    - サーバの PC で再生中の音声（動画や会議の音声を文字にする）
- **ファイルの文字起こし**：wav、mp3、flac、ogg（Vorbis）、m4a（AAC・ALAC）、aiff、mkv に対応
  - 長いファイルは発話ごとに区切り、時刻付きで出力します
  - テキスト（.txt）と字幕（.srt）で保存できます
- **複数のモデルを同時にロード**し、同じ発話の結果を並べて比べられます（比較モード）
- **置換ルール**：よく誤認識する語を直します（正規表現も使えます）
- **他のアプリから使う**：トークン認証つきの API と、Rust のクライアント（`koe-client`）があります

## モデル

WebUI の「モデル」タブ、または `koe download <ID>` で Hugging Face から取得します。

| ID | モデル | 備考 |
|---|---|---|
| `kanaria-v1-q8` | Kanaria v1.0（INT8） | 既定。速くて軽い |
| `kanaria-v1-fp32` | Kanaria v1.0（FP32） | |
| `haas-ja-v1-int8` | Haas-ja v1.0（INT8） | sherpa-onnx 形式に変換されたもの |
| `haas-ja-v1-fp32` | Haas-ja v1.0（FP32） | 同上。ファイルが大きい（約 2.5GB） |
| `haas-ja-v1.5-int8` | Haas-ja v1.5（INT8） | 第三者による非公式の変換 |
| `reazonspeech-k2-ja-en-int8` | ReazonSpeech k2 v2 ja-en（INT8） | sherpa-onnx の配布。句読点は出ない |
| `reazonspeech-k2-ja-en-fp32` | ReazonSpeech k2 v2 ja-en（FP32） | 同上 |

- 発話の区切りに使う VAD のモデル（silero VAD）は、初回に自動で取得します
- 各モデルのライセンスは、配布元の Hugging Face のページで確認してください

## ビルド

Rust（stable）が必要です。

### Linux

PipeWire の開発用ファイルと clang が必要です。

```bash
# Arch / CachyOS
sudo pacman -S pipewire clang
# Debian / Ubuntu
sudo apt install libpipewire-0.3-dev clang

cargo build --release
```

### Windows

[Build Tools for Visual Studio](https://visualstudio.microsoft.com/ja/downloads/) を入れます。インストール時に「**C++ によるデスクトップ開発**」を選んでください。

```powershell
cargo build --release
```

ビルドすると `target/release/koe`（Windows では `koe.exe`）ができます。

## デプロイ（コンテナ）

常駐させる方法を2つ用意しています。詳しい手順と、うまくいかないときの対処は **[docs/DEPLOY.md](docs/DEPLOY.md)** にあります。

| | A. 自分の PC で使う | B. サーバに置いて API で使う |
|---|---|---|
| 動かす場所 | CachyOS（デスクトップ） | Proxmox VE の LXC コンテナ |
| 仕組み | podman（rootless）＋ systemd のユーザーサービス（Quadlet） | docker compose ＋ Caddy（Let's Encrypt） |
| マイク | この PC のマイク・再生中の音声、ブラウザのマイク | クライアント側（FusenRust・koe-client・ブラウザ） |
| 接続 | `http://127.0.0.1:18790/` | `https://<ドメイン>/api/v1`（インターネットに公開） |
| WebUI | `http://127.0.0.1:18790/`（ログイン不要） | `https://<ドメイン>/admin/`（`.env` に管理用パスワードを書いたときだけ） |

使うファイルは `deploy/` にあります（`Containerfile`、`podman/koe.container`、`docker/compose.yaml`・`.env.example`・`Caddyfile`）。

### A. CachyOS（podman ＋ systemd）

```bash
sudo pacman -S --needed podman git
cd ~/GitHub/koe
podman build -t localhost/koe:latest -f deploy/Containerfile .   # イメージを作る（数分）
mkdir -p ~/.local/share/koe ~/.config/containers/systemd          # データの置き場所（/data になる）
cp deploy/podman/koe.container ~/.config/containers/systemd/
systemctl --user daemon-reload
systemctl --user start koe                                        # 以後はログインすると自動で起動
```

- ブラウザで http://127.0.0.1:18790/ を開き、モデルをロードして使います。
- ホストのネットワークと PipeWire をそのまま使うので、「サーバのマイク」「サーバの再生中の音声」も使えます。
- ログインしていなくても起動させるなら `loginctl enable-linger $USER`。
- ログは `journalctl --user -u koe -f`。
- 更新は `git pull` → `podman build …` → `systemctl --user restart koe`。

### B. Proxmox VE の LXC（docker compose ＋ Let's Encrypt）

事前に次の3つを用意します。

- ドメインの DNS（A レコード）を自宅の公開 IP に向ける
- ルーターで **80・443 番**を LXC に転送する
- LXC（Debian 13、非特権）の機能「nesting」「keyctl」を有効にして、Docker を入れる

```bash
git clone https://github.com/Yoshiaki21/koe.git /opt/koe
cd /opt/koe/deploy/docker
cp .env.example .env && chmod 600 .env
nano .env                       # KOE_DOMAIN、ACME_EMAIL、KOE_ADMIN_PASSWORD（12文字以上）を書く
docker compose up -d --build    # 初回はビルドに 10〜20 分。証明書は Caddy が自動で取得・更新
```

1. `https://<ドメイン>/admin/` にログインし、モデルの取得・ロードとトークンの発行をします。
2. 終わったら `.env` の `KOE_ADMIN_PASSWORD` を空に戻し、`docker compose up -d` を実行します。`/admin` と管理 API は 404 になります。発行済みのトークンとロードしたモデルは、そのまま使えます。
3. クライアント（FusenRust など）には URL `https://<ドメイン>` とトークンを設定します。

- トップ（`/`）など、API と `/admin` 以外のパスは 404 です。
- koe 本体は `127.0.0.1` で待ち受け、外からは Caddy（https）経由でしか届きません。
- 管理用パスワードは `.env` の値だけを使い、WebUI からは変えられません。この構成では、localhost でも認証を省略しません。
- 更新は `git pull && docker compose up -d --build`。

### コンテナ向けの環境変数

| 変数 | 内容 |
|---|---|
| `KOE_BIND` / `KOE_PORT` | 待ち受けるアドレスとポート（config.toml より優先） |
| `KOE_WEBUI_PATH` | WebUI を置くパス（例 `/admin`）。`/` 以外にすると、他のパスは API を除いて 404 |
| `KOE_ADMIN_REQUIRE_PASSWORD` | `true` なら管理用パスワードが必須。なければ WebUI と管理 API は 404 |
| `KOE_ADMIN_PASSWORD` | 管理用パスワード（12 文字以上） |
| `TZ` | ログや履歴の時刻（既定 `Asia/Tokyo`） |

## はじめかた

1. 実行ファイルを好きなフォルダに置きます。設定やモデルは、このフォルダの中に作られます。Windows では書き込みできる場所に置いてください。
2. サーバを起動します。
   ```bash
   ./koe            # または ./koe serve
   ```
3. ブラウザで http://127.0.0.1:18790/ を開きます。
4. 「モデル」タブで、モデルを取得してロードします。初めてなら `kanaria-v1-q8` がおすすめです。
5. 「音声入力」タブで「開始」を押して話します。

終了は Ctrl+C です。閉じない接続が残っていても5秒で終わり、もう一度 Ctrl+C を押せばすぐに終わります。

## WebUI

| タブ | 内容 |
|---|---|
| 音声入力 | 開始・停止、Push-to-talk（スペースキーでも操作できる）、入力元の選択、音量メーター、結果のテキストエリア、自動コピー、履歴 |
| ファイル | 音声ファイルの文字起こし。モデルはロード済みのものから選ぶ。時刻付きの結果、全文コピー、.txt・.srt で保存 |
| 比較 | ロード済みの全モデルで同じ発話を認識して並べる。正解を入れて保存すれば bench の評価データになる |
| モデル | 取得・ロード・アンロード。「メインとしてロード」したモデルが音声入力と API で使われる |
| トークン | 他のアプリ用のトークンの発行と無効化 |
| 設定 | VAD の調整、置換ルール、ブラウザの音声処理、サーバ側で録音するデバイス、管理用パスワードなど |
| 状態 | キューの長さ、処理時間、サーバ側の録音、ログ |

### LAN の別の PC やスマホから使う

1. `config.toml` の `[server] bind` を `"0.0.0.0"` にして、サーバを起動し直します。
2. WebUI の「設定」で**管理用パスワード**を設定します。LAN から WebUI を開くにはログインが必要です。

LAN から `http://` で開いた場合、ブラウザはマイクとクリップボードの使用を許可しません。これは安全な接続（https）を求めるブラウザの仕様です。その場合は、入力元に「サーバのマイク」を選ぶか、ファイルの文字起こしを使ってください。

インターネットに公開する場合は、[docs/DEPLOY.md](docs/DEPLOY.md) の B（ドメイン＋ Let's Encrypt の https、管理画面は `/admin/` でパスワードを設定したときだけ）の構成を使ってください。

## コマンドライン

```bash
koe serve                                    # サーバを起動（既定）
koe transcribe 会議.mp3                       # 文字起こしして標準出力へ
koe transcribe 会議.mp3 --format srt > 会議.srt   # 字幕（text / srt / tsv）
koe transcribe a.wav --model kanaria-v1-fp32 --postprocess   # モデルの指定、置換ルールの適用
koe download haas-ja-v1-int8                 # モデルを取得するだけ
koe bench testdata/ --model kanaria-v1-q8 haas-ja-v1-int8    # 精度（CER）と速さ（RTF）を測る
koe install-service                          # systemd のユーザーユニットを作る（Linux）
```

- `serve --bind <addr> --port <port>`（環境変数 `KOE_BIND` / `KOE_PORT`）で、config.toml の待ち受けを上書きできます（コンテナ向け）
- 共通のオプション
  - `--home <dir>`：設定・モデル・データの置き場所を変えます（既定は実行ファイルのあるフォルダ）
  - `--log-level`：ログの詳細度
- `bench` の入力：`<dir>/*.wav` と、同じ名前の `*.txt`（正解のテキスト）を用意します
- `install-service` の後は、次で有効にします
  ```bash
  systemctl --user daemon-reload && systemctl --user enable --now koe
  ```

## 他のアプリから使う

WebUI の「トークン」タブでトークンを発行し、`Authorization: Bearer <トークン>` を付けて呼びます。
同じ PC からのアクセス（localhost）は、トークンなしでも使えます。`[auth] allow_localhost_without_login` で切り替えられます。

```bash
# 短い音声を1発話として認識
curl -H "Authorization: Bearer koe_..." --data-binary @a.mp3 \
  "http://127.0.0.1:18790/api/v1/transcribe?name=a.mp3"

# 長いファイルを発話ごとに認識（結果は1行に1つの JSON で順に返る）
curl -N -H "Authorization: Bearer koe_..." --data-binary @会議.mp3 \
  "http://127.0.0.1:18790/api/v1/transcribe/file?name=会議.mp3"
```

主な API：

| API | 内容 |
|---|---|
| `GET /api/v1/health` | 動作確認（認証なし） |
| `GET /api/v1/status` | メインモデル、キューの長さ、サーバ側の録音の状態 |
| `POST /api/v1/transcribe` | 短い音声ファイルを認識 |
| `POST /api/v1/transcribe/file` | 長い音声ファイルを発話ごとに認識（NDJSON） |
| `WS /api/v1/stream` | クライアントから音声（PCM。例：16kHz・s16le・モノラル）を送り、結果を受け取る |
| `WS /api/v1/capture` | サーバの PC で録音して、結果を受け取る |

組み込み方の詳細（イベントの一覧、エラーコード、各言語の例）は **[docs/API.md](docs/API.md)** にまとめています。

### Rust から（koe-client）

```toml
[dependencies]
koe-client = { git = "https://github.com/Yoshiaki21/koe" }
```

使い方は [crates/koe-client/README.md](crates/koe-client/README.md) にあります。動く例もあります。

```bash
cargo run -p koe-client --example listen -- --source server-mic
cargo run -p koe-client --example transcribe_file -- 会議.mp3
```

## ファイルの置き場所

すべて実行ファイルのあるフォルダ（または `--home`）の中に作られます。

```
koe/
├─ koe(.exe)
├─ config.toml      設定（初回起動時に作る。手で書いたコメントは残る）
├─ models/          取得したモデル
├─ data/            トークン（ハッシュ）、管理用パスワード（ハッシュ）、状態など
└─ logs/            ログ（日ごとに切り替え）
```

- 認識結果のテキストと音声は、ログに出しません
  - 出すのは、デバッグ用の設定（`[debug]`）を有効にしたときだけです
- 例外は、`install-service` が作る systemd のユニット（`~/.config/systemd/user/koe.service`）です

## 知っておくとよいこと

- 数字は漢数字（例：十八）、英字は小文字で出ることがあります
- Kanaria は数十秒続く長い発話だと、後半の句読点が抜けやすくなります。短めに区切るほうが精度が上がります
- Opus（`.opus`、ブラウザで録音した `.webm` など）は読めません。wav や mp3 に変換してください
