# koe API 仕様書（組み込み向け）

他のアプリ（FusenRust など）から koe の音声認識を使うための仕様です。
この文書だけで組み込めるように書いています。WebUI 用の管理 API（`/api/v1/admin/*`）は対象外です。

- 対象：koe 0.1 系、API バージョン `v1`（パスの `/api/v1`）
- Rust のアプリなら、まず [koe-client](#8-rust-から使うkoe-client) を検討してください。この仕様をそのまま実装したクライアントです

---

## 目次

1. [概要](#1-概要)
2. [接続と認証](#2-接続と認証)
3. [共通の約束事](#3-共通の約束事)
4. [HTTP API](#4-http-api)
5. [WebSocket：音声を送って認識する（/stream）](#5-websocket音声を送って認識するstream)
6. [WebSocket：サーバの PC で録音して認識する（/capture）](#6-websocketサーバの-pc-で録音して認識するcapture)
7. [組み込みの例](#7-組み込みの例)
8. [Rust から使う（koe-client）](#8-rust-から使うkoe-client)
9. [エラーコード一覧](#9-エラーコード一覧)
10. [制限と注意](#10-制限と注意)

---

## 1. 概要

koe は日本語の音声認識サーバです。音声を渡すと、発話ごとのテキストを返します。

| やりたいこと | 使う API |
|---|---|
| 録音済みの短い音声（〜58秒）を文字にする | `POST /api/v1/transcribe` |
| 録音済みの長い音声ファイルを文字にする（時刻付き） | `POST /api/v1/transcribe/file` |
| アプリで録音した音声をリアルタイムに送って、話すたびに文字を受け取る | `WS /api/v1/stream` |
| koe が動いている PC のマイク（または再生中の音声）で録音して、文字を受け取る | `WS /api/v1/capture` |
| 動いているか、どのモデルか | `GET /api/v1/health`、`GET /api/v1/status` |

用語：

- **発話（utterance）**：区切られた1回分の音声。発話ごとに認識結果が1つ返ります。
- **vad モード**：無音を検出して自動で区切ります（話し終えて約0.5秒で結果が出ます）。
- **ptt モード**（Push-to-talk）：クライアントが「ここまで」と合図（`flush`）するまでを1発話にします。
- **メインモデル**：音声認識に使われるモデル。どのモデルを使うかは koe の WebUI で決めます。クライアントからは選べません（ファイルの文字起こしだけは例外で、ロード済みのものから選べます）。

---

## 2. 接続と認証

### 2.1 ベース URL

```
http://<host>:<port>/api/v1
```

- 既定は `http://127.0.0.1:18790`。LAN から使うには、koe 側で `config.toml` の `[server] bind = "0.0.0.0"` が必要です。
- WebSocket は `ws://<host>:<port>/api/v1/stream` のように `ws://` を使います。
- koe 自体は https を提供しません。インターネットに公開する構成（docs/DEPLOY.md の B）では、前に置いた Caddy が https にします。ベース URL は `https://<ドメイン>/api/v1`、WebSocket は `wss://<ドメイン>/api/v1/stream` です。

### 2.2 トークン

1. koe の WebUI の「トークン」タブで、名前を付けてトークンを発行します（`koe_` で始まる文字列。表示されるのは発行時の1回だけ）。
2. リクエストに次のヘッダーを付けます。

```
Authorization: Bearer koe_0123abcd...
```

- ヘッダーを付けられない場合（ブラウザの WebSocket など）は、クエリ `?token=koe_...` でも渡せます。URL はログやプロキシに残りやすいので、できるだけヘッダーを使ってください。
- トークンが無効・取り消し済みのときは `401 unauthorized`。
- トークンは WebUI でいつでも無効にできます。アプリは 401 を受けたら、トークンの再設定を利用者に促してください。

### 2.3 同じ PC からの利用（トークンの省略）

koe と同じ PC から接続する場合は、トークンなしでも使えます（`[auth] allow_localhost_without_login = true`、既定で有効）。ただし次のすべてを満たすときだけです。

- 接続元がループバック（`127.0.0.1` / `::1`）
- `Host` ヘッダーが `127.0.0.1` / `localhost` / `[::1]`
- `Origin` ヘッダーがない、または同じホスト（ブラウザで開いた他のサイトからの接続は省略の対象外）

満たさないときは、トークンが必要です。**配布するアプリは、トークンを設定できるようにしておくことを推奨します**（利用者が省略を無効にしている場合があるため）。

### 2.4 ブラウザから使う場合

- koe は CORS のヘッダーを返しません。他のオリジンのページから `fetch` で HTTP API を呼ぶことはできません。
- WebSocket は CORS の対象外なので、他のオリジンのページからも `?token=` 付きで接続できます。

---

## 3. 共通の約束事

### 3.1 エラーの形（HTTP）

エラーのときは、HTTP ステータスと次の JSON を返します。

```json
{"error": {"code": "model_not_loaded", "message": "モデルがロードされていません"}}
```

- `code` は機械向け（英字。分岐にはこちらを使う）、`message` は人向け（日本語。そのまま表示してよい）。
- 一覧は [9章](#9-エラーコード一覧)。

### 3.2 イベントの形（WebSocket・NDJSON）

サーバから届くメッセージは、すべて `type` を持つ JSON です。

```json
{"type": "final", "utt_id": 3, "text": "…", ...}
```

- **知らない `type` は無視してください。** 後のバージョンでイベントが増えることがあります。
- 既存のイベントに項目が増えることもあります。知らない項目も無視してください。

### 3.3 認識結果のテキスト

- `text`：koe の置換ルール（WebUI で設定）を適用した後のテキスト。通常はこちらを使います。
- `raw_text`：置換ルールを適用する前の、モデルの出力そのまま。
- 数字は漢数字（「十八」など）で出ることがあります。英字は小文字半角になりやすいです。
- 句読点（「、」「。」）はモデルが付けます。付かないこともあります。
- 何も認識できなかった発話は、`text` が空文字列になります（`/stream`・`/capture`）。空の結果は捨ててよいです。

### 3.4 音声の形式

| 場面 | 形式 |
|---|---|
| ファイル（`/transcribe`、`/transcribe/file`） | wav、mp3、flac、ogg（Vorbis）、m4a / mp4（AAC・ALAC）、aiff、mkv / webm（Vorbis）。サンプリングレートとチャンネル数は任意（サーバでモノラル 16kHz に変換） |
| 生の PCM（`/stream`） | `s16le`（16bit 符号付き整数・リトルエンディアン）か `f32le`（32bit 浮動小数・リトルエンディアン）。**モノラル**。サンプリングレートは 8000〜192000 Hz で指定（16000 を推奨） |

- **Opus は読めません**（`.opus`、ブラウザの MediaRecorder が作る `.webm` の多くは Opus）。wav などに変換するか、PCM を `/stream` に送ってください。

---

## 4. HTTP API

### 4.1 `GET /api/v1/health`

認証なし。動いていれば 200。

```json
{"status": "ok"}
```

### 4.2 `GET /api/v1/status`

```json
{
  "version": "0.1.0",
  "model": "kanaria-v1-q8",
  "loaded": ["kanaria-v1-q8", "haas-ja-v1-int8"],
  "queue_len": 0,
  "capture": null,
  "uptime_sec": 3600,
  "recent": {"count": 20, "avg_decode_ms": 85.2, "avg_rtf": 0.02, "items": [ ... ]}
}
```

| 項目 | 内容 |
|---|---|
| `model` | メインモデルの ID。ロードされていなければ `null`（このとき認識はできない） |
| `loaded` | ロード済みのモデルの ID（`/transcribe/file` の `model` に使える） |
| `queue_len` | 認識待ちの発話の数 |
| `capture` | サーバ側で録音中なら `{"source": "mic" \| "loopback", "device": "…", "since": "…"}`、していなければ `null` |

アプリの起動時に呼んで、`model` が `null` なら「koe でモデルをロードしてください」と表示するのがおすすめです。

### 4.3 `POST /api/v1/transcribe` — 短い音声を1発話として認識

| | |
|---|---|
| クエリ | `name`（省略可）：元のファイル名。拡張子が形式の手がかりになる（例 `a.mp3`）。省略しても中身から判定する |
| 本文 | 音声ファイルのバイト列そのまま（multipart ではない）。32MB まで。**音声は 58 秒まで** |
| Content-Type | 任意（`application/octet-stream` や `audio/wav` など） |

音声全体を区切らずに1発話として認識し、結果を返します（VAD は使いません）。

```bash
curl -H "Authorization: Bearer $KOE_TOKEN" --data-binary @memo.wav \
  "http://127.0.0.1:18790/api/v1/transcribe?name=memo.wav"
```

応答（200）：

```json
{"type": "final", "utt_id": 12, "text": "明日の打ち合わせは午後二時からです。", "raw_text": "明日の打ち合わせは午後二時からです。",
 "model": "kanaria-v1-q8", "audio_ms": 3120, "decode_ms": 74}
```

| 項目 | 内容 |
|---|---|
| `utt_id` | サーバ内で一意な発話の番号（再起動で1から） |
| `audio_ms` | 音声の長さ |
| `decode_ms` | 認識にかかった時間 |

主なエラー：`400 invalid_audio`（読めない・空）、`400 audio_too_long`、`503 model_not_loaded`。

### 4.4 `POST /api/v1/transcribe/file` — 長い音声ファイルを発話ごとに認識

| | |
|---|---|
| クエリ | `name`（推奨）：元のファイル名。`model`（省略可）：**ロード済みの**モデルの ID。省略するとメインモデル |
| 本文 | 音声ファイルのバイト列そのまま。2GB まで |
| 応答 | `200`、`Content-Type: application/x-ndjson`。1行に1つの JSON を、処理が進むたびに送る |

無音で発話ごとに区切りながら認識し、区切れたところから順に返します。区切りには VAD を使いますが、VAD が発話と判定しなかった区間も、音が鳴っていれば（-40 dBFS 以上）認識します（声によって VAD が取りこぼすため）。BGM や雑音だけの区間からも、余計な文字が出ることがあります。

```bash
curl -N -H "Authorization: Bearer $KOE_TOKEN" --data-binary @meeting.mp3 \
  "http://127.0.0.1:18790/api/v1/transcribe/file?name=meeting.mp3"
```

応答の行（この順に届く）：

```jsonl
{"type":"start","model":"kanaria-v1-q8","name":"meeting.mp3","duration_ms":1776361}
{"type":"progress","position_ms":10007}
{"type":"segment","index":0,"start_ms":510,"end_ms":12868,"text":"…","raw_text":"…","decode_ms":182}
{"type":"progress","position_ms":20011}
{"type":"segment","index":1,"start_ms":15166,"end_ms":19236,"text":"…","raw_text":"…","decode_ms":95}
...
{"type":"done","duration_ms":1776361,"segments":245,"skipped":0,"decode_ms":20480,"elapsed_ms":21002}
```

| type | 項目 |
|---|---|
| `start` | `model`、`name`、`duration_ms`（分からなければ `null`） |
| `progress` | `position_ms`：どこまで読んだか（約10秒ごと）。進捗バーは `position_ms / duration_ms` |
| `segment` | `index`（発話の番号。空の結果は送らないので飛ぶことがある）、`start_ms` / `end_ms`（ファイルの先頭からの時刻）、`text`、`raw_text`、`decode_ms` |
| `done` | `duration_ms`、`segments`（返した数）、`skipped`（認識に失敗して飛ばした発話の数）、`decode_ms`（合計）、`elapsed_ms` |
| `error` | `code`、`message`。処理の途中で止まった（この後に `done` は来ない） |

- **同時に1ファイルだけ**です。処理中に送ると `409 file_busy`。少し待って再送してください。
- 読めない形式は、本文を受け取った後、結果を返し始める前に `400 invalid_audio` で返します。
- **途中でやめるには接続を切ります**。サーバも処理をやめます。
- ファイルの文字起こしは音声入力と同じ認識キューを使います（発話ごとに交互に処理されるので、音声入力が長く待たされることはありません）。
- 結果は koe の履歴には残りません。

主なエラー（応答を返し始める前）：`400 invalid_audio`、`409 model_not_loaded`（指定したモデルがロードされていない）、`409 file_busy`、`413 file_too_large`、`503 model_not_loaded`（メインモデルがない）、`503 vad_not_ready`。

---

## 5. WebSocket：音声を送って認識する（/stream）

アプリで録音した音声を koe に送り続け、発話ごとに結果を受け取ります。

```
ws://127.0.0.1:18790/api/v1/stream
```

### 5.1 流れ

```
クライアント                                  サーバ
    | ---- 接続（Authorization ヘッダー）--------> |
    | ---- {"type":"start", ...} ---------------> |
    | <--- {"type":"ready","model":"…"} ---------- |
    | ==== バイナリ：PCM（100ms ごと）==========> |
    | <--- {"type":"speech_start","utt_id":1} ---- |   話し始めた
    | ==== バイナリ：PCM =======================> |
    | <--- {"type":"speech_end","utt_id":1,…} ---- |   区切れた（認識を開始）
    | <--- {"type":"final","utt_id":1,"text":…} -- |   結果
    |               …（繰り返し）…                |
    | ---- {"type":"stop"} ---------------------> |
    | <--- {"type":"final",…}（残りの結果）------- |
    | <--- Close -------------------------------- |
```

### 5.2 クライアントが送るもの

**最初に `start`（テキスト）を1回：**

```json
{"type": "start", "sample_rate": 16000, "format": "s16le", "mode": "vad"}
```

| 項目 | 既定 | 内容 |
|---|---|---|
| `sample_rate` | 16000 | 送る PCM のサンプリングレート（8000〜192000）。サーバで 16kHz に変換する |
| `format` | `"s16le"` | `"s16le"` か `"f32le"` |
| `mode` | `"vad"` | `"vad"`（自動で区切る）か `"ptt"`（`flush` で区切る） |

**その後、音声をバイナリフレームで：**

- モノラルの PCM をそのまま（ヘッダーなし）。
- 100ms 前後ずつ送るのがおすすめです（16kHz・s16le なら 3200 バイト）。フレームの大きさは自由で、サンプルの途中で切れても構いません。1フレーム 4MB まで。
- リアルタイムより速く送っても構いません（録音済みの音声を流すときなど）。

**制御メッセージ（テキスト）：**

| メッセージ | 意味 |
|---|---|
| `{"type":"flush"}` | ptt モード：ここまでの音声を1発話として認識する（ボタンを離したときに送る）。vad モード：今話している途中の音声も区切って認識する |
| `{"type":"stop"}` | 終了。残っている音声を認識し、結果をすべて送ってからサーバが接続を閉じる |

- `stop` を送らずに接続を切った場合も、サーバは残りを認識しますが、結果は受け取れません。
- 1つの接続で `start` は1回だけです（2回目は `already_started`）。

### 5.3 サーバが送るもの（テキスト）

| type | 項目 | いつ |
|---|---|---|
| `ready` | `model` | `start` を受け付けた |
| `model_not_loaded` | — | `start` の時点でモデルがない（接続は続く。この後の発話も `model_not_loaded` になる）、または途中でモデルがアンロードされた |
| `speech_start` | `utt_id` | 発話が始まった（vad：声を検出した。ptt：最初の音声が届いた） |
| `speech_end` | `utt_id`、`audio_ms` | 発話が区切れて、認識を始めた |
| `final` | `utt_id`、`text`、`raw_text`、`model`、`audio_ms`、`decode_ms` | 認識結果（[4.3](#43-post-apiv1transcribe--短い音声を1発話として認識) と同じ形） |
| `model_changed` | `model` | 管理者がメインモデルを切り替えた（次の発話から新しいモデル） |
| `error` | `code`、`message` | エラー（[9章](#9-エラーコード一覧)） |

- `final` は発話の順に届きます。`speech_end` から `final` までは通常 0.05〜0.3 秒です（モデルと PC による）。
- `speech_start` には必ず対応する `final`（または `error`）が来るとは限りません（ごく短い雑音は捨てられることがあります）。UI の「認識中」表示は `speech_end` から `final` までにするのが確実です。
- ptt で `flush` しても音声に声がなければ、`final` は来ません。
- vad では、VAD が発話と判定しなかった音も、音が鳴っていれば（-40 dBFS 以上）発話として認識します（声によって VAD が取りこぼすため）。この発話は、話し終わってから約 0.8 秒（`min_silence_ms`＋0.3 秒）後に `speech_start` と `speech_end` が続けて届きます。VAD の発話の途中に届くこともあるので、`speech_start` と `speech_end` は入れ子になることがあります（例：`speech_start` 2 → `speech_start` 3 → `speech_end` 3 → `speech_end` 2）。発話は `utt_id` で区別してください。
- `final` の `text` に改行は入りません。発話ごとに改行するなどの整形は、クライアント側で行ってください。

### 5.4 ptt（Push-to-talk）の使い方

```
start (mode: "ptt")
  ボタンを押す → 音声を送り始める
  ボタンを離す → 音声を止めて {"type":"flush"} → final が届く
  （繰り返し）
stop
```

- ボタンを押していない間は音声を送らないでください（送った分は次の発話に含まれます）。
- 前後の無音はサーバが削ります。
- 30 秒を超えると、その時点で区切って認識します（続きは次の発話）。

---

## 6. WebSocket：サーバの PC で録音して認識する（/capture）

koe が動いている PC のマイク、または再生中の音声（ループバック）を koe 自身が録音します。
クライアントは音声を送らず、結果だけを受け取ります。スマホなど、マイクを扱いにくいクライアント向けです。

```
ws://127.0.0.1:18790/api/v1/capture
```

### 6.1 クライアントが送るもの（すべてテキスト）

```json
{"type": "start", "source": "mic", "mode": "vad", "levels": true}
```

| 項目 | 既定 | 内容 |
|---|---|---|
| `source` | `"mic"` | `"mic"`（マイク）か `"loopback"`（再生中の音声） |
| `mode` | `"vad"` | `"vad"` か `"ptt"` |
| `levels` | `false` | `true` なら音量のイベント（`level`）を約100msごとに送る |

| メッセージ | 意味 |
|---|---|
| `{"type":"begin"}` | ptt：押し始め。ここから `flush` までの音声を1発話にする（押していない間の音声は捨てる） |
| `{"type":"flush"}` | ptt：押し終わり。認識する。vad：今の発話を区切る |
| `{"type":"stop"}` | 録音を止めて、残りを認識してから閉じる |

- 使うデバイスは koe の WebUI の設定で決まります（クライアントからは選べません）。
- バイナリを送ると `not_supported`。

### 6.2 サーバが送るもの

[5.3](#53-サーバが送るものテキスト) のイベントに加えて：

| type | 項目 | いつ |
|---|---|---|
| `ready` | `model`、`source`、`device`（実際に開いたデバイス名） | 録音を始めた |
| `level` | `rms`（0〜1） | `levels: true` のとき約100msごと。音量メーター用 |
| `capture_stopped` | `reason`（`"admin"`） | 管理者が WebUI から録音を止めた。この後、接続は閉じる |

### 6.3 注意

- **サーバ側の録音は同時に1つだけ**です。他の接続が録音中だと `error`（`capture_busy`）を送って接続を閉じます。
- **接続が切れると録音も止まります**（クライアントが落ちてもマイクが開いたままにならないように）。
- デバイスを開けないときは `error`（`capture_failed`）を送って閉じます。

---

## 7. 組み込みの例

### 7.1 curl

```bash
TOKEN=koe_...
curl -s http://127.0.0.1:18790/api/v1/health
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:18790/api/v1/status
curl -s -H "Authorization: Bearer $TOKEN" --data-binary @a.wav "http://127.0.0.1:18790/api/v1/transcribe?name=a.wav"
curl -sN -H "Authorization: Bearer $TOKEN" --data-binary @long.mp3 "http://127.0.0.1:18790/api/v1/transcribe/file?name=long.mp3"
```

### 7.2 Python：wav を /stream に流す

`pip install websockets`（14 以降）。16kHz・16bit・モノラルの wav を想定しています。

```python
import asyncio, json, wave
import websockets

URL = "ws://127.0.0.1:18790/api/v1/stream"
TOKEN = None  # 例: "koe_..."（同じ PC なら None でよい）

async def main(path):
    headers = {"Authorization": f"Bearer {TOKEN}"} if TOKEN else {}
    async with websockets.connect(URL, additional_headers=headers) as ws:
        w = wave.open(path)
        await ws.send(json.dumps({"type": "start", "sample_rate": w.getframerate(),
                                  "format": "s16le", "mode": "vad"}))

        async def sender():
            chunk = w.getframerate() // 10          # 100ms
            while data := w.readframes(chunk):
                await ws.send(data)
                await asyncio.sleep(0.1)            # 録音と同じ速さで送る（省略してもよい）
            await ws.send(json.dumps({"type": "stop"}))

        task = asyncio.create_task(sender())
        async for m in ws:                          # サーバが閉じるまで
            ev = json.loads(m)
            if ev["type"] == "final" and ev["text"]:
                print(ev["text"])
            elif ev["type"] in ("error", "model_not_loaded"):
                print("エラー:", ev)
        await task

asyncio.run(main("a.wav"))
```

### 7.3 Python：長いファイルの文字起こし（NDJSON）

```python
import json, requests

with open("meeting.mp3", "rb") as f:
    r = requests.post("http://127.0.0.1:18790/api/v1/transcribe/file",
                      params={"name": "meeting.mp3"}, data=f, stream=True,
                      headers={})  # 必要なら {"Authorization": "Bearer koe_..."}
    if r.status_code != 200:
        raise SystemExit(r.json()["error"]["message"])
    for line in r.iter_lines():
        if not line:
            continue
        ev = json.loads(line)
        if ev["type"] == "segment":
            print(f'{ev["start_ms"]/1000:7.1f}s  {ev["text"]}')
        elif ev["type"] == "error":
            print("エラー:", ev["message"])
```

### 7.4 ブラウザの JavaScript：マイクを /stream に送る

```js
const ws = new WebSocket("ws://127.0.0.1:18790/api/v1/stream?token=koe_...");
const ctx = new AudioContext();
const mic = await navigator.mediaDevices.getUserMedia({ audio: true });
ws.onopen = () => ws.send(JSON.stringify({ type: "start", sample_rate: ctx.sampleRate, format: "f32le", mode: "vad" }));
ws.onmessage = (e) => {
  const ev = JSON.parse(e.data);
  if (ev.type === "final" && ev.text) console.log(ev.text);
};
// AudioWorklet などで Float32Array（モノラル）を取り出し、そのまま送る
//   ws.send(float32array.buffer)
```

- マイクを使うには secure context（`https://` か `http://localhost`）が必要です。
- `sample_rate` には AudioContext の実際のレートを渡せば、サーバで 16kHz に変換します。

### 7.5 アプリへの組み込み方のおすすめ

| アプリの形 | おすすめ |
|---|---|
| ショートカットキーを押している間だけ音声入力（FusenRust など） | `/stream` か `/capture` を **ptt** で。キーを押したら音声を送り始め（`/capture` なら `begin`）、離したら `flush`。`final` の `text` をカーソル位置に挿入 |
| 話すたびに自動で入力 | `/stream` か `/capture` を **vad** で。接続を開いたままにし、`final` が来るたびに挿入 |
| 録音ボタン → 停止で文字にする（短いメモ） | 録音を wav にして `/transcribe`（58秒まで） |
| 長い録音・会議の文字起こし | `/transcribe/file`。`segment` の時刻で字幕や議事録にする |

- 接続は使う間だけ開き、使い終わったら `stop` してください。開きっぱなしでもかまいませんが、`/capture` は録音を独占します。
- koe が起動していないとき（接続できない）、`model_not_loaded` のときに、利用者へ分かるように表示してください。
- 再接続：接続が切れたら、数秒あけて再接続してください（koe の再起動中など）。

---

## 8. Rust から使う（koe-client）

この API を実装した非同期クライアント（tokio）です。sherpa-onnx などの重い依存は含みません。

```toml
[dependencies]
koe-client = { git = "https://github.com/Yoshiaki21/koe" }
# この PC のマイクを使わない（Android など）なら：
# koe-client = { git = "https://github.com/Yoshiaki21/koe", default-features = false }
```

```rust
use koe_client::{CaptureSource, Client, Event, Mode};

let client = Client::new("http://127.0.0.1:18790", Some("koe_...".into()))?;
let mut s = client.server_capture(CaptureSource::Mic, Mode::Ptt).await?; // /capture
// let mut s = client.local_mic(None, Mode::Ptt).await?;                  // この PC のマイク → /stream
// let mut s = client.stream(16000, Mode::Vad).await?;                    // 自分で PCM を送る → s.send_audio(&samples)
s.begin()?;          // ptt：押した
s.flush()?;          // ptt：離した
while let Some(ev) = s.next_event().await {
    if let Event::Final { text, .. } = ev { println!("{text}"); }
}
```

| メソッド | API |
|---|---|
| `health()`、`status()` | `/health`、`/status` |
| `transcribe_wav(bytes)` | `/transcribe` |
| `transcribe_file(bytes, name, model)` → `FileJob::next_event()` | `/transcribe/file` |
| `server_capture(source, mode)` | `/capture` |
| `stream(sample_rate, mode)` → `send_audio(&[f32])` | `/stream` |
| `local_mic(device, mode)` | この PC のマイクで録音して `/stream`（`mic` 機能） |

詳しくは [crates/koe-client/README.md](../crates/koe-client/README.md)。動く例：`crates/koe-client/examples/listen.rs`、`transcribe_file.rs`。

---

## 9. エラーコード一覧

HTTP では `{"error":{"code","message"}}`、WebSocket・NDJSON では `{"type":"error","code","message"}` で届きます。

| code | HTTP | どこで | 意味・対処 |
|---|---|---|---|
| `unauthorized` | 401 | すべて | トークンがない・正しくない。WebSocket では接続（アップグレード）の時点で 401 |
| `model_not_loaded` | 503 / 409 | すべて | メインモデルがロードされていない（503）。`/transcribe/file` で指定したモデルがロードされていない（409）。koe の WebUI でロードしてもらう |
| `vad_not_ready` | 503 | /stream、/capture、/transcribe/file | 発話の区切りに使うモデルがまだ取得されていない（モデルをロードすると取得される） |
| `invalid_audio` | 400 | /transcribe、/transcribe/file | 音声を読めない、空、対応していない形式（Opus など） |
| `audio_too_long` | 400 | /transcribe | 58 秒を超えた。`/transcribe/file` を使う |
| `file_too_large` | 413 | /transcribe/file | 2GB を超えた |
| `file_busy` | 409 | /transcribe/file | 別のファイルを処理中。終わってから再送 |
| `upload_failed` | 400 | /transcribe/file | 送信が途中で切れた |
| `recognize_failed` | — | /transcribe/file | 処理を続けられない失敗（1発話の認識の失敗は飛ばして `done` の `skipped` に数える） |
| `bad_message` | — | WS | JSON として解釈できないメッセージ |
| `bad_format` | — | /stream | `format` が `s16le` / `f32le` 以外 |
| `bad_sample_rate` | — | /stream | `sample_rate` が範囲外 |
| `bad_source` | — | /capture | `source` が `mic` / `loopback` 以外 |
| `already_started` | — | WS | `start` を2回送った |
| `not_started` | — | /stream | `start` の前に音声を送った |
| `not_supported` | — | /capture | 音声を送った（/capture では受け付けない） |
| `capture_busy` | — | /capture | 他の接続がサーバで録音中。この後、接続は閉じる |
| `capture_failed` | — | /capture | デバイスを開けない、録音が途中で止まった。この後、接続は閉じる |
| `vad_error` | — | WS | 発話の区切りで内部エラー |
| `internal` | 500 | すべて | サーバ内部のエラー。WebSocket では1発話の認識に失敗したときもこれ（その発話の `final` は来ない） |

---

## 10. 制限と注意

| 項目 | 値 |
|---|---|
| `/transcribe` の本文 | 32MB、音声は 58 秒まで |
| `/transcribe/file` の本文 | 2GB、同時に1つ |
| `/stream` の1フレーム | 4MB |
| 1発話の最長 | 30 秒（koe の設定 `[vad] max_utterance_sec`。超えると区切る） |
| サーバ側の録音 | 同時に1つ |
| 認識の順番 | すべての接続で1本のキュー（先に区切れた発話から順に） |

- 発話の区切り方（無音の長さなど）は koe の設定（WebUI の「設定」）で決まり、クライアントからは変えられません。
- 認識結果のテキストと音声は、koe のログに出ません（koe のデバッグ設定を有効にしたときだけ）。
- http で使うと、トークンが平文で流れます。LAN の外から使うときは、https の構成（docs/DEPLOY.md の B）にしてください。
- API に互換性のない変更をするときは、パスのバージョン（`/api/v1`）を上げます。`v1` の中では、イベントや項目の**追加**だけを行います。
