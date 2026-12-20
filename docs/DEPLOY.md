# koe のデプロイ手順

koe の使い方は大きく2つあります。それぞれに合わせた構成を用意しています。

| | A. 自分の PC で使う | B. サーバに置いて API で使う |
|---|---|---|
| 動かす場所 | CachyOS（デスクトップ） | Proxmox VE の LXC コンテナ |
| 仕組み | podman（rootless）＋ systemd のユーザーサービス（Quadlet） | docker compose |
| マイク | **この PC のマイク・再生中の音声**（サーバ側の録音）、またはブラウザのマイク | **クライアント側のマイク**（FusenRust・koe-client・ブラウザ）。サーバには音声デバイスがない |
| 接続 | `http://127.0.0.1:18790/`（この PC だけ） | `http://<LXC の IP>:18790/`（LAN）。ブラウザのマイクを使うなら https の中継（任意） |
| 認証 | localhost なので省略できる | トークン（API）と管理用パスワード（WebUI） |

使うファイル（すべて `deploy/` にあります）：

| ファイル | 内容 | 使う構成 |
|---|---|---|
| `deploy/Containerfile` | コンテナイメージ（podman・docker 共用） | A・B |
| `.dockerignore` | イメージのビルドで送らないファイル（リポジトリの直下） | A・B |
| `deploy/podman/koe.container` | systemd のユーザーサービス（Quadlet） | A |
| `deploy/docker/compose.yaml` | docker compose の定義 | B |
| `deploy/docker/.env.example` | compose の設定の見本（`.env` にコピー） | B |
| `deploy/docker/Caddyfile` | https の中継（Caddy）の設定 | B（任意） |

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

koe を LAN のサーバに置き、マイクはクライアント側で使う構成です。

- クライアント（FusenRust・koe-client・ブラウザ）が録音し、音声を API（`/api/v1/stream`）で送ります。
- サーバには音声デバイスがないので、「サーバのマイク」「サーバの再生中の音声」は使えません（`capture_failed` になります）。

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
cp .env.example .env              # 必要なら編集（ポート・タイムゾーンなど）
docker compose up -d --build      # 初回はビルドに 10〜20 分
docker compose ps
docker compose logs -f koe        # 「koe 0.1.0 を起動しました: http://0.0.0.0:18790/」が出れば OK
```

ビルドは LXC の中で行わず、CachyOS で作ったイメージを送ることもできます（CPU が同じ x86_64 の場合）。

```bash
# CachyOS で
podman build -t localhost/koe:latest -f deploy/Containerfile .
podman save localhost/koe:latest | ssh root@<LXC の IP> docker load
# LXC で（--build を付けない）
cd /opt/koe/deploy/docker && docker compose up -d
```

### B-4. 初期設定

LAN から WebUI を管理するには、**管理用パスワード**が必要です。パスワードは localhost からしか設定できません。次のどちらかで設定します。

**方法1：SSH のポート転送で、自分の PC から localhost として開く（おすすめ）**

```bash
# 自分の PC で（LXC に SSH でログインできるようにしておく）
ssh -L 18790:127.0.0.1:18790 root@<LXC の IP>
```

この SSH を開いたまま、自分の PC のブラウザで http://127.0.0.1:18790/ を開きます（ログイン不要で全部操作できます）。次の3つを行います。

1. 「設定」で管理用パスワード（8 文字以上）を設定する
2. 「モデル」でモデルを取得してロードする
3. 「トークン」でクライアント用のトークンを発行する（FusenRust 用など、アプリごとに分けるのがおすすめ）

> Debian のテンプレートは、root のパスワードでの SSH ログインを受け付けません。公開鍵を登録するか、一般ユーザーを作ってください。

**方法2：LXC のシェルでパスワードだけ設定し、LAN のブラウザからログインする**

```bash
# LXC の中で（pct enter <CTID>）
read -rs -p "管理用パスワード（8文字以上）: " PW; echo
curl -s -X PUT -H 'Content-Type: application/json' -d "{\"new\":\"$PW\"}" http://127.0.0.1:18790/api/v1/admin/password; echo
unset PW
```

その後、LAN の PC のブラウザで `http://<LXC の IP>:18790/` を開いてログインし、モデルのロードとトークンの発行を行います。

### B-5. クライアントから使う

| クライアント | 設定 |
|---|---|
| FusenRust・koe-client | URL `http://<LXC の IP>:18790`、発行したトークン。録音は `local_mic`（クライアントのマイク → `/stream`）を使う |
| 自作のアプリ | [docs/API.md](API.md) を参照。`Authorization: Bearer <トークン>` |
| ブラウザ（WebUI の音声入力） | https が必要（次の B-6）。http のままだと、ブラウザがマイクを許可しない |

ファイルの文字起こし（WebUI の「ファイル」タブ、`/transcribe/file`）は、マイクを使わないので http のままでも使えます。

### B-6. https の中継（ブラウザのマイクを使う場合だけ）

ブラウザは、http で開いたページにマイクを許可しません。Caddy で https の中継を立て、LAN 用の自前の認証局で証明書を発行します。

1. `.env` の `KOE_HOST` を、ブラウザで開くときのホスト名か IP にします（例 `KOE_HOST=192.168.1.50` や `KOE_HOST=koe.lan`）。ホスト名にする場合は、DNS か各 PC の hosts に登録してください。
2. 中継も起動します。
   ```bash
   docker compose --profile https up -d
   ```
3. 認証局の証明書（`root.crt`）を取り出します（Caddy が最初に起動したときに作られます）。
   ```bash
   docker compose cp caddy:/data/caddy/pki/authorities/local/root.crt ./koe-root.crt
   ```
4. `koe-root.crt` を、ブラウザで使う各端末に「信頼するルート証明書」として入れます。

   | 端末 | 入れ方 |
   |---|---|
   | Windows | `koe-root.crt` を開く →「証明書のインストール」→「ローカル コンピューター」→「信頼されたルート証明機関」 |
   | CachyOS（Chrome 系） | `sudo trust anchor koe-root.crt` |
   | Firefox | 設定 → プライバシーとセキュリティ → 証明書を表示 → 認証局証明書 → 読み込む（「ウェブサイトの識別に使用する」にチェック） |
   | Android | 設定 → セキュリティ → 暗号化と認証情報 → 証明書のインストール → CA 証明書 |

5. `https://<KOE_HOST>/` を開きます（`KOE_HTTPS_PORT` を変えたなら `https://<KOE_HOST>:<ポート>/`）。

- 中継を通るアクセスは LAN からのアクセスとして扱われます（ログインかトークンが必要）。
- https にしても、`http://<LXC の IP>:18790` は今までどおり使えます（FusenRust などはこちらでよい）。
- この認証局の証明書は、koe 以外のサイトの証明書も作れてしまいます。信頼する端末は自分のものだけにしてください。

### B-7. 運用

| やること | コマンド（`/opt/koe/deploy/docker` で） |
|---|---|
| ログを見る | `docker compose logs -f koe` |
| 止める・起動 | `docker compose stop` / `docker compose start`（https も使うなら `--profile https` を付ける） |
| 更新する | `git pull && docker compose up -d --build` |
| 古いイメージを消す | `docker image prune` |
| 設定を手で変える | `docker compose exec koe sh -c 'cat /data/config.toml'` で確認。変更は WebUI の「設定」から |
| バックアップ | `docker run --rm -v koe_koe-data:/data -v "$PWD":/backup debian:trixie-slim tar czf /backup/koe-data.tgz -C /data --exclude=./models .` |
| 復元 | `docker run --rm -v koe_koe-data:/data -v "$PWD":/backup debian:trixie-slim tar xzf /backup/koe-data.tgz -C /data`（ファイルの所有者は UID 10001） |

- LXC の起動時に koe も自動で起動します（`restart: unless-stopped`）。
- Proxmox のスナップショットやバックアップ（vzdump）でも、ボリュームごと保存できます。

### B-8. 注意

- **インターネットには公開しないでください**（LAN まで）。http ではトークンが平文で流れます。外から使いたいときは VPN を使ってください。
- 必要なら、Proxmox のファイアウォールで 18790 番（と https のポート）を LAN からだけ許可してください。
- 「サーバのマイク」は使えません。WebUI で選ぶとエラー（`capture_failed`）になります。

---

## 参考：コンテナを使わない場合

ネイティブのバイナリを systemd のユーザーサービスにすることもできます（README の「コマンドライン」）。

```bash
cargo build --release
cp target/release/koe ~/koe/ && ~/koe/koe install-service
systemctl --user daemon-reload && systemctl --user enable --now koe
```
