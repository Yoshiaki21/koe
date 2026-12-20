//! koe の API を使うための非同期クライアント（tokio）。FusenRust などの他アプリが依存として使う。
//!
//! ```no_run
//! # async fn run() -> Result<(), koe_client::ClientError> {
//! use koe_client::{Client, CaptureSource, Event, Mode};
//! let client = Client::new("http://127.0.0.1:18790", Some("koe_…".into()))?;
//! let mut session = client.server_capture(CaptureSource::Mic, Mode::Vad).await?;
//! while let Some(ev) = session.next_event().await {
//!     if let Event::Final { text, .. } = ev {
//!         println!("{text}");
//!     }
//! }
//! # Ok(()) }
//! ```
//!
//! - 録音の方法は3つ：サーバ側で録音（[`Client::server_capture`]）、この PC のマイク（[`Client::local_mic`]。`mic` 機能）、
//!   自分で音声を送る（[`Client::stream`]）。どれも同じ [`Session`] を返す。
//! - トークンは `Authorization: Bearer` で送る。localhost で認証を省略しているサーバなら `None` でよい。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{self, Message, client::IntoClientRequest, http::HeaderValue};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("URL が正しくありません: {0}")]
    BadUrl(String),
    #[error("通信エラー: {0}")]
    Http(#[from] reqwest::Error),
    #[error("WebSocket のエラー: {0}")]
    WebSocket(#[from] tungstenite::Error),
    /// サーバが返したエラー（`code` は `unauthorized`、`capture_busy`、`model_not_loaded` など）
    #[error("{message}（{code}）")]
    Api { code: String, message: String },
    #[cfg(feature = "mic")]
    #[error("マイクを開けません: {0}")]
    Audio(#[from] koe_audio::AudioError),
    #[error("サーバとの接続が切れました")]
    Closed,
    #[error("この操作はこのセッションではできません: {0}")]
    Unsupported(&'static str),
}

pub type Result<T> = std::result::Result<T, ClientError>;

/// 発話の区切り方
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// 無音で自動的に区切る
    Vad,
    /// [`Session::begin`] から [`Session::flush`] までを1発話にする（Push-to-talk）
    Ptt,
}

/// サーバ側で録音するときの入力元
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureSource {
    /// サーバの PC のマイク
    Mic,
    /// サーバの PC で再生中の音声
    Loopback,
}

/// サーバから届くイベント
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Ready {
        model: String,
        /// サーバ側の録音のときだけ
        #[serde(default)]
        source: Option<String>,
        #[serde(default)]
        device: Option<String>,
    },
    SpeechStart {
        utt_id: u64,
    },
    SpeechEnd {
        utt_id: u64,
        audio_ms: u64,
    },
    /// 認識結果。`text` は置換ルールを適用した後、`raw_text` は適用前
    Final {
        utt_id: u64,
        text: String,
        raw_text: String,
        model: String,
        audio_ms: u64,
        decode_ms: u64,
    },
    /// 音量（0〜1 の RMS。約100msごと。サーバ側の録音で levels を有効にしたとき、または local_mic）
    Level {
        rms: f32,
    },
    ModelChanged {
        model: String,
    },
    ModelNotLoaded,
    /// 管理者が録音を止めた
    CaptureStopped {
        reason: String,
    },
    Error {
        code: String,
        message: String,
    },
    /// このクライアントが知らない種類（新しいサーバ）
    #[serde(other)]
    Other,
}

/// `/status` の応答（使う項目だけ）
#[derive(Debug, Clone, Deserialize)]
pub struct Status {
    pub version: String,
    /// メインモデル
    pub model: Option<String>,
    #[serde(default)]
    pub loaded: Vec<String>,
    pub queue_len: usize,
    #[serde(default)]
    pub capture: Option<CaptureStatus>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CaptureStatus {
    pub source: String,
    pub device: String,
    pub since: String,
}

/// `/transcribe` の応答
#[derive(Debug, Clone, Deserialize)]
pub struct Transcript {
    pub utt_id: u64,
    pub text: String,
    pub raw_text: String,
    pub model: String,
    pub audio_ms: u64,
    pub decode_ms: u64,
}

/// ファイルの文字起こしで届くイベント
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FileEvent {
    Start {
        model: String,
        name: String,
        /// 音声の長さ（分からなければ None）
        duration_ms: Option<u64>,
    },
    /// どこまで読んだか（約10秒ごと）
    Progress {
        position_ms: u64,
    },
    /// 1発話分の結果（空の結果は送られない）
    Segment {
        index: usize,
        start_ms: u64,
        end_ms: u64,
        text: String,
        raw_text: String,
        decode_ms: u64,
    },
    Done {
        duration_ms: u64,
        segments: usize,
        /// 認識できずに飛ばした発話の数
        #[serde(default)]
        skipped: usize,
        decode_ms: u64,
        elapsed_ms: u64,
    },
    Error {
        code: String,
        message: String,
    },
    #[serde(other)]
    Other,
}

type ByteStream =
    std::pin::Pin<Box<dyn futures_util::Stream<Item = reqwest::Result<bytes::Bytes>> + Send>>;

/// ファイルの文字起こしの結果を受け取る。drop すると接続を切り、サーバも処理をやめる
pub struct FileJob {
    stream: ByteStream,
    buf: Vec<u8>,
}

impl FileJob {
    /// 次のイベント。終わったら None
    pub async fn next_event(&mut self) -> Option<Result<FileEvent>> {
        loop {
            if let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                if line.iter().all(|b| b.is_ascii_whitespace()) {
                    continue;
                }
                return Some(serde_json::from_slice(&line).map_err(|e| ClientError::Api {
                    code: "bad_response".into(),
                    message: e.to_string(),
                }));
            }
            match self.stream.next().await {
                Some(Ok(chunk)) => self.buf.extend_from_slice(&chunk),
                Some(Err(e)) => return Some(Err(e.into())),
                None => return None,
            }
        }
    }
}

#[derive(Deserialize)]
struct ApiErrorBody {
    error: ApiErrorInner,
}
#[derive(Deserialize)]
struct ApiErrorInner {
    code: String,
    message: String,
}

#[derive(Clone)]
pub struct Client {
    /// 例：`http://127.0.0.1:18790`（末尾の / なし）
    base: String,
    token: Option<String>,
    http: reqwest::Client,
}

impl Client {
    /// `base_url` は `http://host:port`（`/api/v1` は付けない）
    pub fn new(base_url: &str, token: Option<String>) -> Result<Self> {
        let base = base_url.trim_end_matches('/').to_string();
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err(ClientError::BadUrl(base_url.to_string()));
        }
        let http = reqwest::Client::builder()
            .user_agent(concat!("koe-client/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            base,
            token: token.filter(|t| !t.is_empty()),
            http,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base)
    }

    fn ws_url(&self, path: &str) -> String {
        let url = self.url(path);
        match url.strip_prefix("https://") {
            Some(rest) => format!("wss://{rest}"),
            None => format!("ws://{}", url.trim_start_matches("http://")),
        }
    }

    fn auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.token {
            Some(t) => req.bearer_auth(t),
            None => req,
        }
    }

    async fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status();
        let body = resp.bytes().await.unwrap_or_default();
        Err(match serde_json::from_slice::<ApiErrorBody>(&body) {
            Ok(b) => ClientError::Api {
                code: b.error.code,
                message: b.error.message,
            },
            Err(_) => ClientError::Api {
                code: status.as_u16().to_string(),
                message: String::from_utf8_lossy(&body).into_owned(),
            },
        })
    }

    /// サーバが動いているか
    pub async fn health(&self) -> Result<()> {
        Self::check(self.http.get(self.url("/health")).send().await?).await?;
        Ok(())
    }

    pub async fn status(&self) -> Result<Status> {
        let resp = self.auth(self.http.get(self.url("/status"))).send().await?;
        Ok(Self::check(resp).await?.json().await?)
    }

    /// wav ファイル（のバイト列）を1発話として認識する（58秒まで）
    pub async fn transcribe_wav(&self, wav: Vec<u8>) -> Result<Transcript> {
        let req = self
            .http
            .post(self.url("/transcribe"))
            .header(reqwest::header::CONTENT_TYPE, "audio/wav")
            .body(wav);
        let resp = self.auth(req).send().await?;
        Ok(Self::check(resp).await?.json().await?)
    }

    /// 音声ファイル（wav、mp3、flac、ogg、m4a など。2GB まで）を文字起こしする。長いファイルは発話ごとに区切って、
    /// 認識できたところから [`FileJob::next_event`] で返す。`name` は元のファイル名（形式の手がかり）、
    /// `model` はロード済みのモデルの id（None でメインモデル）。同時に1つまで（処理中なら `file_busy`）
    pub async fn transcribe_file(
        &self,
        data: Vec<u8>,
        name: &str,
        model: Option<&str>,
    ) -> Result<FileJob> {
        let mut query = vec![("name", name)];
        if let Some(m) = model {
            query.push(("model", m));
        }
        let req = self
            .http
            .post(self.url("/transcribe/file"))
            .query(&query)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(data);
        let resp = Self::check(self.auth(req).send().await?).await?;
        Ok(FileJob {
            stream: Box::pin(resp.bytes_stream()),
            buf: Vec::new(),
        })
    }

    /// サーバの PC で録音する。別のセッションが録音中なら `capture_busy` のエラーになる。
    /// Session を drop する（接続を切る）と録音も止まる
    pub async fn server_capture(&self, source: CaptureSource, mode: Mode) -> Result<Session> {
        let start =
            serde_json::json!({"type": "start", "source": source, "mode": mode, "levels": true});
        let (session, _, _) = self
            .open("/capture", start, SessionKind::Capture, mode)
            .await?;
        Ok(session)
    }

    /// 自分で音声を送るセッション。[`Session::send_audio`] で `sample_rate` のモノラルの音声を送る
    pub async fn stream(&self, sample_rate: u32, mode: Mode) -> Result<Session> {
        let start = serde_json::json!({"type": "start", "sample_rate": sample_rate, "format": "s16le", "mode": mode});
        let (session, _, _) = self
            .open("/stream", start, SessionKind::Stream, mode)
            .await?;
        Ok(session)
    }

    /// この PC のマイクで録音して送る。`device` は koe_audio のデバイス ID（None なら既定のマイク）
    #[cfg(feature = "mic")]
    pub async fn local_mic(&self, device: Option<&str>, mode: Mode) -> Result<Session> {
        // 先にマイクを開いてレートを知る。音声は Session ができるまで溜めておく
        let (audio_tx, mut audio_rx) = mpsc::unbounded_channel::<koe_audio::CaptureEvent>();
        let device = device.map(str::to_string);
        let capture = tokio::task::spawn_blocking(move || {
            koe_audio::start(koe_audio::Source::Mic, device.as_deref(), move |ev| {
                let _ = audio_tx.send(ev);
            })
        })
        .await
        .map_err(|_| ClientError::Closed)??;
        let rate = capture.sample_rate();
        let start = serde_json::json!({"type": "start", "sample_rate": rate, "format": "s16le", "mode": mode});
        let (mut session, cmd_tx, ev_tx) = self
            .open("/stream", start, SessionKind::LocalMic, mode)
            .await?;
        // マイクの音声を送るタスク。ptt では押している間だけ送る。
        // マイクが止まるか、接続が切れたら終わる（ev_tx を持ち続けると next_event が None を返せないため）
        let gate = session.gate.clone();
        tokio::spawn(async move {
            let mut meter = (0usize, 0f64);
            while let Some(ev) = audio_rx.recv().await {
                if cmd_tx.is_closed() {
                    break;
                }
                match ev {
                    koe_audio::CaptureEvent::Samples(s) => {
                        meter.0 += s.len();
                        meter.1 += s.iter().map(|x| (*x as f64).powi(2)).sum::<f64>();
                        if meter.0 >= (rate as usize / 10).max(1) {
                            let rms = (meter.1 / meter.0 as f64).sqrt() as f32;
                            let _ = ev_tx.send(Event::Level { rms });
                            meter = (0, 0.0);
                        }
                        if gate.load(Ordering::Relaxed) && cmd_tx.send(Cmd::Audio(s)).is_err() {
                            break;
                        }
                    }
                    koe_audio::CaptureEvent::Error(e) => {
                        let _ = ev_tx.send(Event::Error {
                            code: "capture_failed".into(),
                            message: format!("マイクの録音が止まりました: {e}"),
                        });
                    }
                }
            }
        });
        session.capture = Some(capture);
        Ok(session)
    }

    async fn open(
        &self,
        path: &str,
        start: serde_json::Value,
        kind: SessionKind,
        mode: Mode,
    ) -> Result<(
        Session,
        mpsc::UnboundedSender<Cmd>,
        mpsc::UnboundedSender<Event>,
    )> {
        let mut req = self.ws_url(path).into_client_request()?;
        if let Some(t) = &self.token {
            let v = HeaderValue::from_str(&format!("Bearer {t}"))
                .map_err(|_| ClientError::BadUrl("トークンに使えない文字があります".into()))?;
            req.headers_mut().insert("authorization", v);
        }
        let (ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| match e {
                tungstenite::Error::Http(resp) if resp.status() == 401 => ClientError::Api {
                    code: "unauthorized".into(),
                    message: "トークンが正しくありません".into(),
                },
                e => ClientError::WebSocket(e),
            })?;
        let (mut sink, mut stream) = ws.split();
        sink.send(Message::Text(start.to_string().into())).await?;

        // 最初の応答（ready / model_not_loaded / error）を待つ
        let first = loop {
            match stream.next().await {
                Some(Ok(Message::Text(t))) => match serde_json::from_str::<Event>(&t) {
                    Ok(ev @ (Event::Ready { .. } | Event::ModelNotLoaded)) => break ev,
                    Ok(Event::Error { code, message }) => {
                        return Err(ClientError::Api { code, message });
                    }
                    _ => continue,
                },
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(e.into()),
                None => return Err(ClientError::Closed),
            }
        };

        let (ev_tx, ev_rx) = mpsc::unbounded_channel::<Event>();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Cmd>();
        let _ = ev_tx.send(first);
        let task_ev = ev_tx.clone();
        let ev_tx = (kind == SessionKind::LocalMic).then_some(ev_tx);
        // WebSocket を持つタスク：コマンドを送り、イベントを受け取る
        tokio::spawn(async move {
            let mut stopping = false;
            loop {
                tokio::select! {
                    cmd = cmd_rx.recv(), if !stopping => {
                        let m = match cmd {
                            Some(Cmd::Text(v)) => {
                                stopping = v["type"] == "stop";
                                Message::Text(v.to_string().into())
                            }
                            Some(Cmd::Audio(s)) => Message::Binary(to_s16le(&s).into()),
                            // Session が drop された：接続を閉じる
                            None => {
                                let _ = sink.send(Message::Close(None)).await;
                                break;
                            }
                        };
                        if sink.send(m).await.is_err() {
                            break;
                        }
                    }
                    incoming = stream.next() => match incoming {
                        Some(Ok(Message::Text(t))) => {
                            if let Ok(ev) = serde_json::from_str::<Event>(&t)
                                && task_ev.send(ev).is_err()
                            {
                                break;
                            }
                        }
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                        Some(Ok(_)) => {}
                    }
                }
            }
        });
        let session = Session {
            kind,
            mode,
            cmd: cmd_tx.clone(),
            events: ev_rx,
            gate: Arc::new(AtomicBool::new(mode == Mode::Vad)),
            #[cfg(feature = "mic")]
            capture: None,
        };
        // local_mic 以外では送信側を残さない（接続が閉じたら next_event が None を返すように）
        let ev_tx = ev_tx.unwrap_or_else(|| mpsc::unbounded_channel().0);
        Ok((session, cmd_tx, ev_tx))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum SessionKind {
    Stream,
    Capture,
    LocalMic,
}

enum Cmd {
    Text(serde_json::Value),
    Audio(Vec<f32>),
}

fn to_s16le(samples: &[f32]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|x| ((x.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())
        .collect()
}

/// 1回の録音のセッション。drop すると接続を切る（サーバ側の録音・この PC のマイクも止まる）
pub struct Session {
    kind: SessionKind,
    mode: Mode,
    cmd: mpsc::UnboundedSender<Cmd>,
    events: mpsc::UnboundedReceiver<Event>,
    /// local_mic で音声を送るか（vad は常に、ptt は begin〜flush の間）
    gate: Arc<AtomicBool>,
    #[cfg(feature = "mic")]
    capture: Option<koe_audio::Capture>,
}

impl Session {
    /// 次のイベント。接続が閉じたら None
    pub async fn next_event(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    fn send(&self, v: serde_json::Value) -> Result<()> {
        self.cmd.send(Cmd::Text(v)).map_err(|_| ClientError::Closed)
    }

    /// Push-to-talk：押し始め
    pub fn begin(&self) -> Result<()> {
        if self.mode != Mode::Ptt {
            return Err(ClientError::Unsupported("begin は ptt のときだけ使えます"));
        }
        match self.kind {
            SessionKind::Capture => self.send(serde_json::json!({"type": "begin"})),
            SessionKind::LocalMic => {
                self.gate.store(true, Ordering::Relaxed);
                Ok(())
            }
            // 自分で音声を送る場合は、押している間だけ send_audio すればよい
            SessionKind::Stream => Ok(()),
        }
    }

    /// Push-to-talk：離した。ここまでの音声を1発話として認識する
    pub fn flush(&self) -> Result<()> {
        self.gate.store(self.mode == Mode::Vad, Ordering::Relaxed);
        self.send(serde_json::json!({"type": "flush"}))
    }

    /// 自分で音声を送る（[`Client::stream`] のセッションだけ）。モノラル、-1.0〜1.0
    pub fn send_audio(&self, samples: &[f32]) -> Result<()> {
        if self.kind != SessionKind::Stream {
            return Err(ClientError::Unsupported(
                "send_audio は Client::stream のセッションだけで使えます",
            ));
        }
        self.cmd
            .send(Cmd::Audio(samples.to_vec()))
            .map_err(|_| ClientError::Closed)
    }

    /// 録音を止める。残っている音声の結果が届いてから、next_event が None を返す
    pub fn stop(&mut self) -> Result<()> {
        #[cfg(feature = "mic")]
        if let Some(c) = self.capture.take() {
            c.stop();
        }
        self.send(serde_json::json!({"type": "stop"}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let c = Client::new("http://127.0.0.1:18790/", None).unwrap();
        assert_eq!(c.url("/status"), "http://127.0.0.1:18790/api/v1/status");
        assert_eq!(c.ws_url("/capture"), "ws://127.0.0.1:18790/api/v1/capture");
        let c = Client::new("https://koe.example", None).unwrap();
        assert_eq!(c.ws_url("/stream"), "wss://koe.example/api/v1/stream");
        assert!(Client::new("127.0.0.1:18790", None).is_err());
    }

    #[test]
    fn parse_events() {
        let ev: Event = serde_json::from_str(
            r#"{"type":"final","utt_id":3,"text":"a","raw_text":"b","model":"m","audio_ms":10,"decode_ms":2}"#,
        )
        .unwrap();
        assert!(matches!(ev, Event::Final { utt_id: 3, .. }));
        let ev: Event = serde_json::from_str(r#"{"type":"ready","model":"m"}"#).unwrap();
        assert_eq!(
            ev,
            Event::Ready {
                model: "m".into(),
                source: None,
                device: None
            }
        );
        let ev: Event = serde_json::from_str(r#"{"type":"compare","results":[]}"#).unwrap();
        assert_eq!(ev, Event::Other);
        let ev: Event = serde_json::from_str(r#"{"type":"model_not_loaded"}"#).unwrap();
        assert_eq!(ev, Event::ModelNotLoaded);
    }

    #[test]
    fn s16le() {
        assert_eq!(
            to_s16le(&[0.0, 1.0, -1.0, 2.0]),
            vec![0, 0, 0xff, 0x7f, 0x01, 0x80, 0xff, 0x7f]
        );
    }
}
