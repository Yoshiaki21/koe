//! クライアント API：/health、/status、/transcribe、WS /stream と、認証のミドルウェア。

use std::net::SocketAddr;

use axum::Json;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use koe_core::audio::{self, SAMPLE_RATE, StreamResampler};
use koe_core::models;
use koe_core::segmenter::{Mode, SegEvent, Segmenter};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;

use crate::auth;
use crate::error::ApiError;
use crate::state::{AppState, ClientEvent};

/// Kanaria の入力上限（約60秒）より少し短くする
const MAX_TRANSCRIBE_SEC: u64 = 58;

fn peer(req: &Request) -> Option<SocketAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0)
}

fn local_bypass(st: &AppState, req: &Request) -> bool {
    st.config().auth.allow_localhost_without_login
        && peer(req).is_some_and(|a| auth::is_local_request(&a, req.headers()))
}

/// クライアント API の認証：localhost の省略、トークン、WebUI のセッションのいずれか
pub async fn client_guard(
    State(st): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if local_bypass(&st, &req) {
        return Ok(next.run(req).await);
    }
    if let Some(token) = auth::presented_token(req.headers(), req.uri().query()) {
        return match st.tokens.verify(&token) {
            Some(_) => Ok(next.run(req).await),
            None => Err(ApiError::unauthorized()),
        };
    }
    if auth::same_origin(req.headers()) && st.admin.session_valid(req.headers()) {
        return Ok(next.run(req).await);
    }
    Err(ApiError::unauthorized())
}

/// 管理 API の認証：localhost の省略か、管理者のセッション。クライアントトークンでは通さない
pub async fn admin_guard(
    State(st): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if local_bypass(&st, &req) {
        return Ok(next.run(req).await);
    }
    if !auth::same_origin(req.headers()) {
        return Err(ApiError::forbidden(
            "cross_origin",
            "他のサイトからの操作は受け付けません",
        ));
    }
    if st.admin.session_valid(req.headers()) {
        return Ok(next.run(req).await);
    }
    let is_loopback = peer(&req).is_some_and(|a| a.ip().to_canonical().is_loopback());
    if !is_loopback && !st.admin.password_set() {
        return Err(ApiError::forbidden(
            "admin_password_not_set",
            "管理用パスワードが未設定のため、LAN からの管理はできません。localhost から設定してください",
        ));
    }
    Err(ApiError::new(
        axum::http::StatusCode::UNAUTHORIZED,
        "login_required",
        "管理者としてログインしてください",
    ))
}

pub async fn health() -> Json<serde_json::Value> {
    Json(json!({"status": "ok"}))
}

pub async fn status(State(st): State<AppState>) -> Json<serde_json::Value> {
    let hist = st.history();
    let recent: Vec<_> = hist.iter().take(20).collect();
    let n = recent.len().max(1) as f64;
    // 履歴がないときに -0.0 にならないよう 0.0 から足す
    let avg_decode = recent.iter().fold(0.0, |a, h| a + h.decode_ms as f64) / n;
    let avg_rtf = recent.iter().fold(0.0, |a, h| {
        a + h.decode_ms as f64 / h.audio_ms.max(1) as f64
    }) / n;
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "model": st.queue.current_model(),
        "loaded": st.queue.loaded_models(),
        "queue_len": st.queue.len(),
        "uptime_sec": st.started.elapsed().as_secs(),
        "recent": {
            "count": recent.len(),
            "avg_decode_ms": avg_decode,
            "avg_rtf": avg_rtf,
            "items": recent.iter().map(|h| json!({
                "utt_id": h.utt_id, "audio_ms": h.audio_ms, "decode_ms": h.decode_ms,
                "rtf": h.decode_ms as f64 / h.audio_ms.max(1) as f64, "model": h.model,
            })).collect::<Vec<_>>(),
        },
    }))
}

/// wav を1発話として認識する
pub async fn transcribe(State(st): State<AppState>, body: Bytes) -> Result<Response, ApiError> {
    if st.queue.current_model().is_none() {
        return Err(ApiError::model_not_loaded());
    }
    let samples =
        tokio::task::spawn_blocking(move || audio::decode_wav_16k_mono(std::io::Cursor::new(body)))
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?
            .map_err(|e| ApiError::bad_request("invalid_audio", e.to_string()))?;
    if samples.is_empty() {
        return Err(ApiError::bad_request("invalid_audio", "音声が空です"));
    }
    if samples.len() as u64 > MAX_TRANSCRIBE_SEC * SAMPLE_RATE as u64 {
        return Err(ApiError::bad_request(
            "audio_too_long",
            format!("音声が長すぎます（{MAX_TRANSCRIBE_SEC}秒まで）"),
        ));
    }
    let id = st.next_utt_id();
    let ev = st.recognize_utterance(id, samples, "transcribe").await?;
    Ok(Json(ev).into_response())
}

// ----------------------------------------------------------------------
// WebSocket /stream
// ----------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum ClientMsg {
    Start {
        #[serde(default = "default_rate")]
        sample_rate: u32,
        #[serde(default = "default_format")]
        format: String,
        #[serde(default)]
        mode: Mode,
        /// 比較モード：各発話をロード済みの全モデルで認識する
        #[serde(default)]
        compare: bool,
    },
    Flush,
    Stop,
}

fn default_rate() -> u32 {
    SAMPLE_RATE
}
fn default_format() -> String {
    "s16le".into()
}

/// (utt_id, 音声, 比較モードか)
type Utterance = (u64, Vec<f32>, bool);

#[derive(Clone, Copy, PartialEq)]
enum Format {
    S16le,
    F32le,
}

struct Session {
    format: Format,
    resampler: StreamResampler,
    segmenter: Segmenter,
    /// 届いたバイト列の端数（サンプルの途中で切れた分）
    remainder: Vec<u8>,
    current_utt: Option<u64>,
    compare: bool,
}

pub async fn stream(State(st): State<AppState>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(4 * 1024 * 1024)
        .on_upgrade(move |socket| run_session(st, socket))
}

fn msg(v: serde_json::Value) -> Message {
    Message::Text(v.to_string().into())
}

fn error_msg(code: &str, message: &str) -> Message {
    msg(json!({"type": "error", "code": code, "message": message}))
}

async fn run_session(st: AppState, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(256);
    // 送信は専用のタスクで行う
    let writer = tokio::spawn(async move {
        while let Some(m) = out_rx.recv().await {
            let close = matches!(m, Message::Close(_));
            if sink.send(m).await.is_err() || close {
                break;
            }
        }
    });
    // 発話を順番に認識して final を返すタスク（結果の順序を保つため1本にする）
    let (utt_tx, mut utt_rx) = mpsc::unbounded_channel::<Utterance>();
    let rec_out = out_tx.clone();
    let rec_st = st.clone();
    let recognizer = tokio::spawn(async move {
        while let Some((id, samples, compare)) = utt_rx.recv().await {
            if compare {
                let ev = rec_st.compare_utterance(id, samples).await;
                let _ = rec_out.send(msg(ev)).await;
                continue;
            }
            let m = match rec_st.recognize_utterance(id, samples, "stream").await {
                Ok(ev) => msg(serde_json::to_value(ev).unwrap_or_default()),
                Err(e) if e.code == "model_not_loaded" => msg(json!({"type": "model_not_loaded"})),
                Err(e) => error_msg(e.code, &e.message),
            };
            let _ = rec_out.send(m).await;
        }
    });

    let mut events = st.client_events.subscribe();
    let mut session: Option<Session> = None;
    loop {
        tokio::select! {
            ev = events.recv() => {
                let m = match ev {
                    Ok(ClientEvent::ModelChanged(id)) => msg(json!({"type": "model_changed", "model": id})),
                    Ok(ClientEvent::ModelNotLoaded) => msg(json!({"type": "model_not_loaded"})),
                    Err(_) => continue,
                };
                let _ = out_tx.send(m).await;
            }
            incoming = stream.next() => {
                let Some(Ok(incoming)) = incoming else { break };
                match incoming {
                    Message::Text(t) => {
                        match serde_json::from_str::<ClientMsg>(t.as_str()) {
                            Ok(ClientMsg::Start { sample_rate, format, mode, compare }) => {
                                match start_session(&st, sample_rate, &format, mode) {
                                    Ok(mut s) => {
                                        s.compare = compare;
                                        session = Some(s);
                                        let m = match st.queue.current_model() {
                                            Some(model) => msg(json!({"type": "ready", "model": model})),
                                            None => msg(json!({"type": "model_not_loaded"})),
                                        };
                                        let _ = out_tx.send(m).await;
                                    }
                                    Err(e) => { let _ = out_tx.send(error_msg(e.code, &e.message)).await; }
                                }
                            }
                            Ok(ClientMsg::Flush) => {
                                if let Some(s) = session.as_mut() {
                                    let evs = tokio::task::block_in_place(|| s.segmenter.flush());
                                    handle_events(&st, s, evs, &out_tx, &utt_tx).await;
                                }
                            }
                            Ok(ClientMsg::Stop) => {
                                if let Some(s) = session.as_mut() {
                                    let tail = s.resampler.process(&[], true);
                                    let mut evs = Ok(Vec::new());
                                    if !tail.is_empty() {
                                        evs = tokio::task::block_in_place(|| s.segmenter.accept(&tail));
                                    }
                                    handle_events(&st, s, evs, &out_tx, &utt_tx).await;
                                    let evs = tokio::task::block_in_place(|| s.segmenter.flush());
                                    handle_events(&st, s, evs, &out_tx, &utt_tx).await;
                                }
                                break;
                            }
                            Err(e) => {
                                let _ = out_tx.send(error_msg("bad_message", &format!("メッセージを解釈できません: {e}"))).await;
                            }
                        }
                    }
                    Message::Binary(data) => {
                        let Some(s) = session.as_mut() else {
                            let _ = out_tx.send(error_msg("not_started", "start を送ってから音声を送ってください")).await;
                            continue;
                        };
                        let samples = decode_pcm(s, &data);
                        let samples = s.resampler.process(&samples, false);
                        if samples.is_empty() { continue; }
                        let evs = tokio::task::block_in_place(|| s.segmenter.accept(&samples));
                        handle_events(&st, s, evs, &out_tx, &utt_tx).await;
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }
    // 残っている発話を認識し終えてから閉じる
    drop(utt_tx);
    let _ = recognizer.await;
    let _ = out_tx.send(Message::Close(None)).await;
    drop(out_tx);
    let _ = writer.await;
}

fn start_session(
    st: &AppState,
    sample_rate: u32,
    format: &str,
    mode: Mode,
) -> Result<Session, ApiError> {
    let format = match format {
        "s16le" => Format::S16le,
        "f32le" => Format::F32le,
        other => {
            return Err(ApiError::bad_request(
                "bad_format",
                format!("対応していない形式です: {other}（s16le か f32le）"),
            ));
        }
    };
    if !(8000..=192_000).contains(&sample_rate) {
        return Err(ApiError::bad_request(
            "bad_sample_rate",
            "sample_rate は 8000〜192000 で指定してください",
        ));
    }
    let resampler =
        StreamResampler::new(sample_rate).map_err(|e| ApiError::internal(e.to_string()))?;
    let cfg = st.config();
    let vad_path = models::vad_model_path(&st.home);
    let segmenter = Segmenter::new(&vad_path, &cfg.vad, mode).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "vad_not_ready",
            format!("{e}（モデルタブでモデルをロードすると取得されます）"),
        )
    })?;
    Ok(Session {
        format,
        resampler,
        segmenter,
        remainder: Vec::new(),
        current_utt: None,
        compare: false,
    })
}

fn decode_pcm(s: &mut Session, data: &[u8]) -> Vec<f32> {
    let width = match s.format {
        Format::S16le => 2,
        Format::F32le => 4,
    };
    let mut bytes = std::mem::take(&mut s.remainder);
    bytes.extend_from_slice(data);
    let usable = bytes.len() / width * width;
    s.remainder = bytes[usable..].to_vec();
    let body = &bytes[..usable];
    match s.format {
        Format::S16le => body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b) as f32 / 32768.0)
            .collect(),
        Format::F32le => body
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect(),
    }
}

async fn handle_events(
    st: &AppState,
    s: &mut Session,
    evs: Result<Vec<SegEvent>, koe_core::segmenter::SegmenterError>,
    out: &mpsc::Sender<Message>,
    utt_tx: &mpsc::UnboundedSender<Utterance>,
) {
    let evs = match evs {
        Ok(v) => v,
        Err(e) => {
            let _ = out.send(error_msg("vad_error", &e.to_string())).await;
            return;
        }
    };
    for ev in evs {
        match ev {
            SegEvent::SpeechStart => {
                let id = st.next_utt_id();
                s.current_utt = Some(id);
                let _ = out
                    .send(msg(json!({"type": "speech_start", "utt_id": id})))
                    .await;
            }
            SegEvent::Utterance(samples) => {
                let id = s.current_utt.take().unwrap_or_else(|| st.next_utt_id());
                let audio_ms = samples.len() as u64 * 1000 / SAMPLE_RATE as u64;
                let _ = out
                    .send(msg(
                        json!({"type": "speech_end", "utt_id": id, "audio_ms": audio_ms}),
                    ))
                    .await;
                let _ = utt_tx.send((id, samples, s.compare));
            }
        }
    }
}
