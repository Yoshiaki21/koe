# koe のデプロイ手順

koe の使い方は大きく2つあります。それぞれに合わせた構成を用意しています。

| | A. 自分の PC で使う | B. サーバに置いて API で使う |
|---|---|---|
| 動かす場所 | CachyOS（デスクトップ） | Proxmox VE の LXC コンテナ |
| 仕組み | podman（rootless）＋ systemd のユーザーサービス（Quadlet） | docker compose |
| マイク | **この PC のマイク・再生中の音声**（サーバ側の録音）、またはブラウザのマイク | **クライアント側のマイク**（FusenRust・koe-client・ブラウザ）。サーバには音声デバイスがない |
| 接続 | `http://127.0.0.1:18790/`（この PC だけ） | `https://<ドメイン>/api/v1`（Let's Encrypt。インターネットに公開） |
| WebUI | `http://127.0.0.1:18790/` | `https://<ドメイン>/admin/`（`.env` に管理用パスワードを書いたときだけ） |
| 認証 | localhost なので省略できる | トークン（API）と管理用パスワード（管理画面） |

使うファイル（すべて `deploy/` にあります）：

| ファイル | 内容 | 使う構成 |
|---|---|---|
| `deploy/Containerfile` | コンテナイメージ（podman・docker 共用） | A・B |
| `.dockerignore` | イメージのビルドで送らないファイル（リポジトリの直下） | A・B |
| `deploy/podman/koe.container` | systemd のユーザーサービス（Quadlet） | A |
| `deploy/docker/compose.yaml` | docker compose の定義 | B |
| `deploy/docker/.env.example` | compose の設定の見本（`.env` にコピー）。ドメイン・管理用パスワードなど | B |
| `deploy/docker/Caddyfile` | https の中継（Caddy。Let's Encrypt）の設定 | B |

---

## 共通：コンテナイメージ

- 中身：koe の実行ファイル（WebUI を埋め込み済み）と、PipeWire のクライアントのライブラリ（Debian 13 ベース、約 200MB）。
- 設定・モデル・トークン・ログは、すべて **`/data`** に置きます（ボリュームにする）。モデルは WebUI から取得すると `/data/models` に入ります。
- 環境変数：

| 変数 | 既定 | 内容 |
|---|---|---|
| `KOE_BIND` | （config.toml の値。初期値 `127.0.0.1`） | 待ち受けるアドレス。config.toml より優先される |
| `KOE_PORT` | （config.toml の値。初期値 `18790`） | 待ち受けるポート |
| `TZ` | `Asia/Tokyo` | ログや履歴の時刻 |
| `KOE_WEBUI_PATH` | `/` | WebUI を置くパス（例 `/admin`）。`/` 以外にすると、それ以外のパスは API を除いて 404 |
| `KOE_ADMIN_REQUIRE_PASSWORD` | `false` | `true` なら管理用パスワードが必須。パスワードがなければ WebUI と管理 API は 404。localhost でも認証を省略しない。パスワードは `KOE_ADMIN_PASSWORD` だけを使う |
| `KOE_ADMIN_PASSWORD` | （なし） | 管理用パスワード（12 文字以上）。あれば常にこれを使い、WebUI からは変えられない |

- コンテナの停止（SIGTERM）で、接続中のセッションを閉じてすぐに終了します。
- ビルドには数分〜20分ほどかかります（Rust のコンパイルと、sherpa-onnx のライブラリの取得のため。ネットワークが必要）。

> `KOE_BIND` / `KOE_PORT` で上書きしている間、WebUI の「設定」に表示される bind とポートは config.toml の値のままです（実際には環境変数の値で待ち受けています）。

---

## A. CachyOS（podman ＋ systemd）

この PC で koe を動かし、この PC のマイクで音声入力する構成です。
コンテナはホストのネットワークと PipeWire をそのまま使います。そのため、次のことはネイティブで動かす場合と同じです。

- `http://127.0.0.1:18790/` で開ける
- 認証を省略できる
- ブラウザのマイクも、サーバのマイクも使える

### A-1. 準備

```bash
sudo pacman -S --needed podman git
```

- podman 4.4 以上（Quadlet が入っている版）。rootless（一般ユーザー）で動かします。
- PipeWire が動いていること（CachyOS の標準）。`ls $XDG_RUNTIME_DIR/pipewire-0` でソケットがあるか確かめられます。
- 18790 番を使う koe を他に動かしていたら止めてください（ポートが重なります）。

### A-2. イメージを作る

```bash
git clone https://github.com/Yoshiaki21/koe.git ~/GitHub/koe   # すでにあれば不要
cd ~/GitHub/koe
podman build -t localhost/koe:latest -f deploy/Containerfile .
```

### A-3. サービスを入れる

```bash
mkdir -p ~/.local/share/koe                      # 設定・モデル・データの置き場所（/data になる）
mkdir -p ~/.config/containers/systemd
cp deploy/podman/koe.container ~/.config/containers/systemd/
systemctl --user daemon-reload
systemctl --user start koe
systemctl --user status koe
```

- Quadlet が `koe.container` から `koe.service` を作ります。`[Install]` があるので、**ログインすると自動で起動します**。
  `systemctl --user enable koe` は不要です（Quadlet が作ったユニットには使えず、エラーになります）。
- ログインしていなくても起動しておきたい場合は、次を実行します（PipeWire もユーザーのサービスとして一緒に起動します）。
  ```bash
  loginctl enable-linger $USER
  ```

### A-4. 初期設定

1. ブラウザで http://127.0.0.1:18790/ を開きます（localhost なのでログインは不要）。
2. 「モデル」タブで、モデルを取得してロードします（初めてなら `kanaria-v1-q8`）。
3. 音声入力の入力元を選びます。
   - **ブラウザのマイク**：そのまま使えます（localhost は https でなくてもマイクを許可されます）。
   - **サーバのマイク**：「設定」タブで「サーバのマイク」のデバイスを選びます（空なら既定のマイク）。
   - **サーバの再生中の音声**：動画や会議の音声を文字にします。デバイスが空なら、既定の出力に追従します。
4. 他のアプリ（同じ PC の FusenRust など）からは `http://127.0.0.1:18790` に、トークンなしで接続できます。

### A-5. 運用

| やること | コマンド |
|---|---|
| ログを見る | `journalctl --user -u koe -f`（ファイルは `~/.local/share/koe/logs/`） |
| 止める・再起動 | `systemctl --user stop koe` / `systemctl --user restart koe` |
| 更新する | `cd ~/GitHub/koe && git pull && podman build -t localhost/koe:latest -f deploy/Containerfile . && systemctl --user restart koe` |
| 古いイメージを消す | `podman image prune` |
| 設定を手で変える | `~/.local/share/koe/config.toml` を編集して再起動 |
| バックアップ | `~/.local/share/koe/` をコピー（`models/` は取り直せるので除いてもよい） |
| やめる | `systemctl --user stop koe && rm ~/.config/containers/systemd/koe.container && systemctl --user daemon-reload` |

- ネイティブで使っていた設定やモデルを引き継ぐなら、起動前に `config.toml`・`models/`・`data/` を `~/.local/share/koe/` にコピーします。
- LAN の他の PC からも使う場合は、次の2つを行います。
  1. `koe.container` の `Environment=KOE_BIND=127.0.0.1` を `0.0.0.0` に変え、`systemctl --user daemon-reload && systemctl --user restart koe` で反映します。
  2. WebUI の「設定」で管理用パスワードを設定します。

### A-6. うまくいかないとき

| 症状 | 原因と対処 |
|---|---|
| 起動しない（`statfs …/pipewire-0: no such file or directory`） | PipeWire が動いていない。`systemctl --user start pipewire.socket pipewire` |
| 起動しない（`~/.local/share/koe` がない） | `mkdir -p ~/.local/share/koe` |
| 「サーバのマイク」のデバイスの一覧が空、または ALSA と表示される | PipeWire のソケットがコンテナに渡っていない。`koe.container` の `Volume=%t/pipewire-0:…` を確認 |
| `address already in use` | 18790 番を他の koe が使っている。止めるか、`KOE_PORT` を変える |

---

## B. Proxmox VE の LXC（docker compose）

koe をサーバに置き、**ドメイン＋ Let's Encrypt の https** で使う構成です。マイクはクライアント側で使います。

- クライアント（FusenRust・koe-client・ブラウザ）が録音し、音声を API（`https://<ドメイン>/api/v1/stream`）で送ります。
- 管理画面（今の WebUI）は `https://<ドメイン>/admin/` です。普段は使わないので、**`.env` に管理用パスワードを書いたときだけ**開けます。パスワードが空なら `/admin` と管理 API は 404 です。
- トップ（`https://<ドメイン>/`）など、API と `/admin` 以外は 404 です。
- サーバには音声デバイスがないので、「サーバのマイク」「サーバの再生中の音声」は使えません（`capture_failed` になります）。

```
クライアント ──https──> ルーター（80/443 を転送）──> LXC：Caddy（証明書・https）──> koe（127.0.0.1:18790）
```

**この構成は koe をインターネットに公開します。** 認証は次の2つです。

- API：トークン（256 ビットの乱数。WebUI で発行）
- 管理画面：パスワード（12 文字以上。使うときだけ設定）

ログインに失敗すると1秒待たせ、照合は1回ずつ行うので、総当たりは遅くなります。それでも、パスワードは長くランダムなものにしてください。

### B-0. 必要なもの

- ドメイン（例 `koe.example.com`）と、その DNS の A レコード（ご自宅の公開 IP。IP が変わるなら DDNS）。
- ルーターのポート転送：**80 番と 443 番**を LXC の IP に転送します。Let's Encrypt の確認（HTTP-01 / TLS-ALPN-01）と https に使います。
- LAN の中からもドメインで開く場合：ルーターがヘアピン NAT（LAN から自分の公開 IP に戻れる）に対応しているか、LAN の DNS でドメインを LXC の IP に向けます。

### B-1. LXC コンテナを作る（Proxmox VE の画面）

| 項目 | 値 |
|---|---|
| テンプレート | `debian-13-standard`（Debian 13 trixie） |
| 種類 | 非特権コンテナ（Unprivileged） |
| CPU | 4 コア以上（認識の速さに効く。推論は 4 スレッドで頭打ち） |
| メモリ | 4GB 以上。FP32 のモデルや複数のモデルを同時にロードするなら 8GB |
| ディスク | 32GB 以上（イメージのビルドとモデル。FP32 のモデルは約 2.5GB） |
| ネットワーク | 固定 IP を推奨（クライアントに設定するため） |

作った後、**docker を動かすための機能**を有効にします（オプション → 機能 → 「ネスト」と「keyctl」）。シェルからなら次のとおりです。

```bash
# Proxmox VE のホストで（<CTID> はコンテナの番号）
pct set <CTID> --features nesting=1,keyctl=1
pct start <CTID>
pct enter <CTID>
```

### B-2. Docker を入れる（LXC の中で）

Docker の公式のリポジトリから入れます。

```bash
apt update && apt install -y ca-certificates curl git
install -m 0755 -d /etc/apt/keyrings
curl -fsSL https://download.docker.com/linux/debian/gpg -o /etc/apt/keyrings/docker.asc
chmod a+r /etc/apt/keyrings/docker.asc
echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/debian $(. /etc/os-release && echo "$VERSION_CODENAME") stable" \
  > /etc/apt/sources.list.d/docker.list
apt update && apt install -y docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin
docker run --rm hello-world     # 動作確認
```

### B-3. koe を起動する

```bash
git clone https://github.com/Yoshiaki21/koe.git /opt/koe
cd /opt/koe/deploy/docker
cp .env.example .env && chmod 600 .env
nano .env                         # KOE_DOMAIN、ACME_EMAIL、KOE_ADMIN_PASSWORD（初期設定のため）を書く
docker compose up -d --build      # 初回はビルドに 10〜20 分
docker compose ps
docker compose logs -f            # koe：「起動しました」、caddy：「certificate obtained successfully」が出れば OK
```

`.env` の項目：

| 項目 | 内容 |
|---|---|
| `KOE_DOMAIN` | 使うドメイン（例 `koe.example.com`） |
| `ACME_EMAIL` | Let's Encrypt に登録するメールアドレス（証明書の期限切れの通知など） |
| `KOE_ADMIN_PASSWORD` | 管理用パスワード（12 文字以上）。**管理画面を使うときだけ書く**。空なら `/admin` は 404。例：`openssl rand -base64 24` で作る |
| `KOE_BIND` | koe の待ち受け。既定 `127.0.0.1`（Caddy からだけ）。LAN から http でも直接使うなら `0.0.0.0` |
| `KOE_PORT` / `TZ` | koe のポート（既定 18790）とタイムゾーン |

- 証明書は Caddy が自動で取得・更新します（`caddy-data` のボリュームに保存）。
- ビルドを LXC の中で行わず、CachyOS で作ったイメージを送ることもできます（CPU が同じ x86_64 の場合）。
  ```bash
  # CachyOS で
  podman build -t localhost/koe:latest -f deploy/Containerfile .
  podman save localhost/koe:latest | ssh root@<LXC の IP> docker load
  # LXC で（--build を付けない）
  cd /opt/koe/deploy/docker && docker compose up -d
  ```

### B-4. 初期設定（管理画面）

1. `.env` に `KOE_ADMIN_PASSWORD` を書いて `docker compose up -d` を実行します（B-3 で書いていれば不要）。
2. ブラウザで `https://<ドメイン>/admin/` を開き、パスワードでログインします。
3. 「モデル」タブで、モデルを取得してロードします（初めてなら `kanaria-v1-q8`）。ロードしたモデルは、次に起動したときも自動でロードされます。
4. 「トークン」タブで、クライアント用のトークンを発行します。アプリや端末ごとに分けておくと、1つだけ無効にできます。
5. 終わったら `.env` の `KOE_ADMIN_PASSWORD` を空に戻し、`docker compose up -d` を実行します（`/admin` が 404 になります）。

- パスワードは `.env` の値だけが使われます（WebUI からは変えられません）。変えるときは `.env` を直して `docker compose up -d` を実行します。
- パスワードを空にしても、発行済みのトークン・ロードしたモデル・設定はそのまま使えます。
- この構成では、localhost からでも認証は省略されません。

### B-5. クライアントから使う

| クライアント | 設定 |
|---|---|
| FusenRust・koe-client | URL `https://<ドメイン>`、発行したトークン。録音は `local_mic`（クライアントのマイク → `/stream`） |
| 自作のアプリ | [docs/API.md](API.md) を参照。ベース URL は `https://<ドメイン>/api/v1`、`Authorization: Bearer <トークン>` |
| ブラウザの WebUI | 管理画面（`/admin/`）の「音声入力」「ファイル」タブも使えます（管理用パスワードが必要） |

### B-6. 運用

| やること | コマンド（`/opt/koe/deploy/docker` で） |
|---|---|
| ログを見る | `docker compose logs -f koe`（Caddy は `docker compose logs -f caddy`） |
| 止める・起動 | `docker compose stop` / `docker compose start` |
| 管理画面を開ける・閉じる | `.env` の `KOE_ADMIN_PASSWORD` を書く・空にする → `docker compose up -d` |
| 更新する | `git pull && docker compose up -d --build` |
| 古いイメージを消す | `docker image prune` |
| バックアップ | `docker run --rm -v koe_koe-data:/data -v "$PWD":/backup debian:trixie-slim tar czf /backup/koe-data.tgz -C /data --exclude=./models .` |
| 復元 | `docker run --rm -v koe_koe-data:/data -v "$PWD":/backup debian:trixie-slim tar xzf /backup/koe-data.tgz -C /data`（ファイルの所有者は UID 10001） |

- LXC の起動時に koe と Caddy も自動で起動します（`restart: unless-stopped`）。
- Proxmox のスナップショットやバックアップ（vzdump）でも、ボリュームごと保存できます。
- `caddy-data` のボリュームは消さないでください。証明書を取り直すことになり、Let's Encrypt の回数制限にかかることがあります。

### B-7. うまくいかないとき

| 症状 | 原因と対処 |
|---|---|
| Caddy のログに `challenge failed` / `timeout during connect` | インターネットから 80・443 番が LXC に届いていない。ルーターのポート転送と DNS の A レコードを確認 |
| LAN の中からドメインで開けない（外からは開ける） | ヘアピン NAT が使えない。LAN の DNS（ルーターや Pi-hole など）でドメインを LXC の IP に向ける |
| `/admin/` が 404 | `.env` の `KOE_ADMIN_PASSWORD` が空か、`docker compose up -d` をしていない。`docker compose logs koe` に「管理用パスワードが必須のモードです」と出ていれば有効 |
| koe が起動しない（`KOE_ADMIN_PASSWORD は 12 文字以上…`） | パスワードが短い |
| クライアントが 401 | トークンが違う・無効にされた |

### B-8. 注意

- `.env` にはパスワードが平文で入ります。`chmod 600 .env` にして、git には入れないでください（`.gitignore` 済み）。管理が終わったら空に戻すのがおすすめです。
- `docker inspect koe` で環境変数（パスワード）が見えます。LXC に入れる人を限ってください。
- API のトークンは、使わなくなったら管理画面で無効にしてください。

---

## 参考：コンテナを使わない場合

ネイティブのバイナリを systemd のユーザーサービスにすることもできます（README の「コマンドライン」）。

```bash
cargo build --release
cp target/release/koe ~/koe/ && ~/koe/koe install-service
systemctl --user daemon-reload && systemctl --user enable --now koe
```
