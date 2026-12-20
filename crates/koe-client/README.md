# koe-client

koe（ローカルの日本語音声入力サーバ）を他のアプリから使うための非同期クライアント。FusenRust への組み込みを想定している。

## 依存の追加
```toml
[dependencies]
koe-client = { git = "https://github.com/Yoshiaki21/koe", branch = "main" }   # またはローカルの path
# この PC のマイクを使わない（サーバ側の録音だけ使う、Android など）なら：
# koe-client = { git = "…", default-features = false }
```
- tokio のランタイムの中で使う（FusenRust の fusen-client と同じく、専用スレッドの tokio でよい）。
- HTTP は reqwest 0.13、WebSocket は tokio-tungstenite 0.30（rustls。デスクトップは OS の証明書ストア、Android は webpki-roots）。
- `mic` 機能（既定で有効）は koe-audio（cpal）を使う。Linux では PipeWire の開発用ファイル（`libpipewire-0.3`）と clang がビルドに必要。

## 使い方
```rust
use koe_client::{CaptureSource, Client, Event, Mode};

let client = Client::new("http://127.0.0.1:18790", Some(token))?;   // localhost で認証を省略しているなら None

// 1. サーバの PC で録音する（koe と同じ PC のアプリ向け）。同時に1つまで（使用中なら Api { code: "capture_busy" }）
let mut s = client.server_capture(CaptureSource::Mic, Mode::Ptt).await?;
// 2. この PC のマイクで録音して送る（koe が別の PC にある場合）
let mut s = client.local_mic(None, Mode::Ptt).await?;
// 3. 音声を自分で送る
let mut s = client.stream(48_000, Mode::Vad).await?;   // s.send_audio(&samples)

// Push-to-talk：キーを押したら begin、離したら flush
s.begin()?;
s.flush()?;

while let Some(ev) = s.next_event().await {
    match ev {
        Event::Final { text, .. } => { /* カーソル位置に挿入 */ }
        Event::Level { rms } => { /* 音量メーター */ }
        Event::Error { code, message } => { /* 表示 */ }
        _ => {}
    }
}
// 止める：残りの結果が届いてから next_event が None を返す。Session を drop すると即座に切断（録音も止まる）
s.stop()?;
```
- 他に `health()`、`status()`（メインモデル、サーバ側の録音の状態など）、`transcribe_wav(bytes)`（短い音声。wav 以外も可）。

### ファイルの文字起こし

```rust
let data = std::fs::read("会議.mp3")?;
// モデルはロード済みのものから選ぶ（None でメインモデル）。同時に1つまで
let mut job = client.transcribe_file(data, "会議.mp3", None).await?;
while let Some(ev) = job.next_event().await {
    match ev? {
        FileEvent::Segment { start_ms, end_ms, text, .. } => { /* 発話ごとの結果 */ }
        FileEvent::Progress { position_ms } => { /* どこまで読んだか */ }
        FileEvent::Done { segments, .. } => {}
        FileEvent::Error { message, .. } => {}
        _ => {}
    }
}
// 途中でやめるときは job を drop する（サーバも処理をやめる）
```
- 読める形式：wav、mp3、flac、ogg（Vorbis）、m4a（AAC・ALAC）、aiff、mkv。Opus は読めない。
- 例：`cargo run -p koe-client --example transcribe_file -- 音声.mp3 [--model …] [--token …]`
- 動く例：`cargo run -p koe-client --example listen -- --source server-mic|server-loopback|local-mic [--mode ptt] [--token …]`
- API の詳細は koe の `docs/SPEC.md`（11章と16章 フェーズ2）。
