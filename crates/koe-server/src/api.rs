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
use tokio_util::sync::CancellationToken;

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

/// 管理を出してよいか：パスワード必須のモードでパスワードがなければ、管理 API も WebUI もないものとして 404
pub fn admin_hidden(st: &AppState) -> bool {
    st.web.require_admin_password && !st.admin.password_set()
}

/// デプロイ対応で追加：パスワード必須のモードで、パスワードがなければ管理 API を 404 にする
pub async fn admin_gate(
    State(st): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if admin_hidden(&st) {
        return Err(ApiError::not_found("見つかりません"));
    }
    Ok(next.run(req).await)
}

/// 管理 API の認証：localhost の省略か、管理者のセッション。クライアントトークンでは通さない
pub async fn admin_guard(
    State(st): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    // パスワード必須のモードでは、localhost でも認証を省略しない
    if !st.web.require_admin_password && local_bypass(&st, &req) {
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
        "capture": st.capture_info().map(|c| json!({"source": c.source, "device": c.device, "since": c.since})),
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

#[derive(Deserialize)]
pub struct TranscribeQuery {
    /// 元のファイル名（形式の手がかり。省略可）
    name: Option<String>,
}

/// 音声（wav、mp3、flac など）を1発話として認識する
// 音声ファイル対応で変更：wav 以外の形式も受け付ける（wav は従来どおり hound で読む）
pub async fn transcribe(
    State(st): State<AppState>,
    axum::extract::Query(q): axum::extract::Query<TranscribeQuery>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if st.queue.current_model().is_none() {
        return Err(ApiError::model_not_loaded());
    }
    let ext = q.name.as_deref().and_then(|n| {
        std::path::Path::new(n)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
    });
    let samples = tokio::task::spawn_blocking(move || {
        audio::decode_bytes_16k_mono(body.to_vec(), ext.as_deref())
    })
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
// WebSocket /stream（クライアントが音声を送る）と /capture（サーバ側で録音する）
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
        /// /capture：録音する入力元（"mic" | "loopback"）
        #[serde(default)]
        source: Option<String>,
        /// /capture：音量のイベント（level）を送るか
        #[serde(default)]
        levels: bool,
    },
    /// /capture の ptt：押し始め。ここから flush までの音声を1発話にする
    Begin,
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

/// どちらのエンドポイントのセッションか
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Stream,
    Capture,
}

#[derive(Clone, Copy, PartialEq)]
enum Format {
    S16le,
    F32le,
}

/// 音量のイベントを送る間隔（入力のサンプル数で数える）
struct LevelMeter {
    every: usize,
    count: usize,
    sum_sq: f64,
}

/// サーバ側の録音（/capture）。drop すると録音が止まり、録音中の枠も空く
struct CaptureRun {
    device: Option<koe_audio::Capture>,
    rx: mpsc::UnboundedReceiver<koe_audio::CaptureEvent>,
    cancel: CancellationToken,
    meter: Option<LevelMeter>,
    /// ptt で、押している間（begin〜flush）か。vad では None（常に使う）
    pressed: Option<bool>,
    _slot: CaptureSlotGuard,
}

struct Session {
    format: Format,
    resampler: StreamResampler,
    segmenter: Segmenter,
    /// 届いたバイト列の端数（サンプルの途中で切れた分）
    remainder: Vec<u8>,
    current_utt: Option<u64>,
    compare: bool,
    /// 認識履歴に記録する入力元
    history_source: &'static str,
}

pub async fn stream(State(st): State<AppState>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(4 * 1024 * 1024)
        .on_upgrade(move |socket| run_session(st, socket, Kind::Stream))
}

/// サーバ側で録音するセッション。WebSocket の接続が切れたら録音も止める
pub async fn capture(State(st): State<AppState>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(64 * 1024)
        .on_upgrade(move |socket| run_session(st, socket, Kind::Capture))
}

fn msg(v: serde_json::Value) -> Message {
    Message::Text(v.to_string().into())
}

fn error_msg(code: &str, message: &str) -> Message {
    msg(json!({"type": "error", "code": code, "message": message}))
}

/// 録音中なら次の音声を待つ。録音していなければ待ち続ける（select! の枝を止めるため）
async fn next_capture(run: &mut Option<CaptureRun>) -> CaptureSignal {
    match run {
        Some(r) => tokio::select! {
            _ = r.cancel.cancelled() => CaptureSignal::Cancelled,
            ev = r.rx.recv() => match ev {
                Some(ev) => CaptureSignal::Event(ev),
                None => CaptureSignal::Ended,
            },
        },
        None => std::future::pending().await,
    }
}

enum CaptureSignal {
    Event(koe_audio::CaptureEvent),
    /// 管理者が止めた
    Cancelled,
    Ended,
}

// フェーズ2で変更：/capture と共通にするため、入力元の種類（Kind）を受け取り、サーバ側の録音の枝を足した
async fn run_session(st: AppState, socket: WebSocket, kind: Kind) {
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
    let history_source = std::sync::Arc::new(std::sync::Mutex::new("stream"));
    let rec_source = history_source.clone();
    let recognizer = tokio::spawn(async move {
        while let Some((id, samples, compare)) = utt_rx.recv().await {
            if compare {
                let ev = rec_st.compare_utterance(id, samples).await;
                let _ = rec_out.send(msg(ev)).await;
                continue;
            }
            let source = *rec_source.lock().unwrap_or_else(|e| e.into_inner());
            let m = match rec_st.recognize_utterance(id, samples, source).await {
                Ok(ev) => msg(serde_json::to_value(ev).unwrap_or_default()),
                Err(e) if e.code == "model_not_loaded" => msg(json!({"type": "model_not_loaded"})),
                Err(e) => error_msg(e.code, &e.message),
            };
            let _ = rec_out.send(m).await;
        }
    });

    let mut events = st.client_events.subscribe();
    let mut session: Option<Session> = None;
    let mut cap: Option<CaptureRun> = None;
    loop {
        tokio::select! {
            // Ctrl+C で終了するときは、残りの発話を認識し終えて閉じる（開いたままだとサーバが終わらないため）
            _ = st.shutdown.cancelled() => break,
            ev = events.recv() => {
                let m = match ev {
                    Ok(ClientEvent::ModelChanged(id)) => msg(json!({"type": "model_changed", "model": id})),
                    Ok(ClientEvent::ModelNotLoaded) => msg(json!({"type": "model_not_loaded"})),
                    Err(_) => continue,
                };
                let _ = out_tx.send(m).await;
            }
            sig = next_capture(&mut cap) => {
                let Some(s) = session.as_mut() else { continue };
                match sig {
                    CaptureSignal::Event(koe_audio::CaptureEvent::Samples(samples)) => {
                        if let Some(m) = cap.as_mut().and_then(|r| r.meter.as_mut()).and_then(|m| m.feed(&samples)) {
                            let _ = out_tx.send(m).await;
                        }
                        // ptt で押していない間の音声は捨てる（サーバ側の録音は止まらずに流れてくるため）
                        if cap.as_ref().and_then(|r| r.pressed) != Some(false) {
                            feed(&st, s, &samples, &out_tx, &utt_tx).await;
                        }
                    }
                    CaptureSignal::Event(koe_audio::CaptureEvent::Error(e)) => {
                        tracing::warn!("録音が途中で止まりました: {e}");
                        let _ = out_tx.send(error_msg("capture_failed", &format!("録音が途中で止まりました: {e}"))).await;
                        finish(&st, s, &mut cap, &out_tx, &utt_tx).await;
                        break;
                    }
                    CaptureSignal::Cancelled => {
                        let _ = out_tx.send(msg(json!({"type": "capture_stopped", "reason": "admin"}))).await;
                        finish(&st, s, &mut cap, &out_tx, &utt_tx).await;
                        break;
                    }
                    CaptureSignal::Ended => {
                        finish(&st, s, &mut cap, &out_tx, &utt_tx).await;
                        break;
                    }
                }
            }
            incoming = stream.next() => {
                let Some(Ok(incoming)) = incoming else { break };
                match incoming {
                    Message::Text(t) => {
                        match serde_json::from_str::<ClientMsg>(t.as_str()) {
                            Ok(ClientMsg::Start { sample_rate, format, mode, compare, source, levels }) => {
                                if session.is_some() {
                                    let _ = out_tx.send(error_msg("already_started", "セッションはすでに始まっています")).await;
                                    continue;
                                }
                                let started = match kind {
                                    Kind::Stream => start_session(&st, sample_rate, &format, mode)
                                        .map(|s| (s, None)),
                                    Kind::Capture => start_capture(&st, source.as_deref(), mode, levels).await,
                                };
                                match started {
                                    Ok((mut s, run)) => {
                                        s.compare = compare;
                                        *history_source.lock().unwrap_or_else(|e| e.into_inner()) = s.history_source;
                                        let mut ready = match st.queue.current_model() {
                                            Some(model) => json!({"type": "ready", "model": model}),
                                            None => json!({"type": "model_not_loaded"}),
                                        };
                                        if let Some(r) = &run {
                                            let slot = st.capture_info();
                                            ready["source"] = json!(slot.as_ref().map(|c| c.source));
                                            ready["device"] = json!(r.device.as_ref().map(|d| d.device_name().to_string()));
                                        }
                                        session = Some(s);
                                        cap = run;
                                        let _ = out_tx.send(msg(ready)).await;
                                    }
                                    Err(e) => {
                                        let _ = out_tx.send(error_msg(e.code, &e.message)).await;
                                        // 録音できないなら接続を続ける意味がない（capture_busy など）
                                        if kind == Kind::Capture { break; }
                                    }
                                }
                            }
                            Ok(ClientMsg::Begin) => {
                                if let Some(p) = cap.as_mut().and_then(|r| r.pressed.as_mut()) {
                                    *p = true;
                                }
                            }
                            Ok(ClientMsg::Flush) => {
                                if let Some(p) = cap.as_mut().and_then(|r| r.pressed.as_mut()) {
                                    *p = false;
                                }
                                if let Some(s) = session.as_mut() {
                                    let evs = tokio::task::block_in_place(|| s.segmenter.flush());
                                    handle_events(&st, s, evs, &out_tx, &utt_tx).await;
                                }
                            }
                            Ok(ClientMsg::Stop) => {
                                if let Some(s) = session.as_mut() {
                                    finish(&st, s, &mut cap, &out_tx, &utt_tx).await;
                                }
                                break;
                            }
                            Err(e) => {
                                let _ = out_tx.send(error_msg("bad_message", &format!("メッセージを解釈できません: {e}"))).await;
                            }
                        }
                    }
                    Message::Binary(data) => {
                        if kind == Kind::Capture {
                            let _ = out_tx.send(error_msg("not_supported", "/capture では音声を受け付けません（サーバ側で録音します）")).await;
                            continue;
                        }
                        let Some(s) = session.as_mut() else {
                            let _ = out_tx.send(error_msg("not_started", "start を送ってから音声を送ってください")).await;
                            continue;
                        };
                        let samples = decode_pcm(s, &data);
                        feed(&st, s, &samples, &out_tx, &utt_tx).await;
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }
    // 録音を止めてから（接続が切れた場合も）、残っている発話を認識し終えて閉じる
    drop(cap);
    drop(utt_tx);
    let _ = recognizer.await;
    let _ = out_tx.send(Message::Close(None)).await;
    drop(out_tx);
    let _ = writer.await;
}

/// 入力のレートの音声を 16kHz にして VAD に渡す
async fn feed(
    st: &AppState,
    s: &mut Session,
    samples: &[f32],
    out: &mpsc::Sender<Message>,
    utt_tx: &mpsc::UnboundedSender<Utterance>,
) {
    let samples = s.resampler.process(samples, false);
    if samples.is_empty() {
        return;
    }
    let evs = tokio::task::block_in_place(|| s.segmenter.accept(&samples));
    handle_events(st, s, evs, out, utt_tx).await;
}

/// 録音を止め、残っている音声をすべて区切って認識に回す
async fn finish(
    st: &AppState,
    s: &mut Session,
    cap: &mut Option<CaptureRun>,
    out: &mpsc::Sender<Message>,
    utt_tx: &mpsc::UnboundedSender<Utterance>,
) {
    if let Some(r) = cap.as_mut() {
        // デバイスを閉じてから、届いている分を読み切る
        if let Some(d) = r.device.take() {
            tokio::task::block_in_place(|| d.stop());
        }
        if r.pressed == Some(false) {
            // ptt で押していないなら、残りの音声（リサンプラーに残っている分も）は使わない
            while r.rx.try_recv().is_ok() {}
            let evs = tokio::task::block_in_place(|| s.segmenter.flush());
            handle_events(st, s, evs, out, utt_tx).await;
            return;
        }
        let mut rest = Vec::new();
        while let Ok(ev) = r.rx.try_recv() {
            if let koe_audio::CaptureEvent::Samples(x) = ev {
                rest.extend_from_slice(&x);
            }
        }
        if !rest.is_empty() {
            feed(st, s, &rest, out, utt_tx).await;
        }
    }
    let tail = s.resampler.process(&[], true);
    if !tail.is_empty() {
        let evs = tokio::task::block_in_place(|| s.segmenter.accept(&tail));
        handle_events(st, s, evs, out, utt_tx).await;
    }
    let evs = tokio::task::block_in_place(|| s.segmenter.flush());
    handle_events(st, s, evs, out, utt_tx).await;
}

fn new_segmenter(st: &AppState, mode: Mode) -> Result<Segmenter, ApiError> {
    let cfg = st.config();
    let vad_path = models::vad_model_path(&st.home);
    Segmenter::new(&vad_path, &cfg.vad, mode).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "vad_not_ready",
            format!("{e}（モデルタブでモデルをロードすると取得されます）"),
        )
    })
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
    Ok(Session {
        format,
        resampler,
        segmenter: new_segmenter(st, mode)?,
        remainder: Vec::new(),
        current_utt: None,
        compare: false,
        history_source: "stream",
    })
}

/// サーバ側の録音を始める。同時に1つまで
async fn start_capture(
    st: &AppState,
    source: Option<&str>,
    mode: Mode,
    levels: bool,
) -> Result<(Session, Option<CaptureRun>), ApiError> {
    let source: koe_audio::Source = source
        .unwrap_or("mic")
        .parse()
        .map_err(|e: String| ApiError::bad_request("bad_source", e))?;
    let segmenter = new_segmenter(st, mode)?;
    let cfg = st.config();
    let device = match source {
        koe_audio::Source::Mic => cfg.capture.mic_device.clone(),
        koe_audio::Source::Loopback => cfg.capture.loopback_device.clone(),
    };
    // 先に枠を取る（開いている間に2つ目が来ても断れるように）
    let cancel = CancellationToken::new();
    let slot = st
        .claim_capture(source.as_str(), cancel.clone())
        .ok_or_else(|| {
            ApiError::new(
                axum::http::StatusCode::CONFLICT,
                "capture_busy",
                "別のセッションがサーバで録音中です",
            )
        })?;
    let guard = CaptureSlotGuard(st.clone());
    let (tx, rx) = mpsc::unbounded_channel();
    let opened = tokio::task::spawn_blocking(move || {
        koe_audio::start(source, Some(&device), move |ev| {
            let _ = tx.send(ev);
        })
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?
    .map_err(|e| {
        tracing::warn!("録音を開始できません: {e}");
        ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "capture_failed",
            format!("録音を開始できません: {e}"),
        )
    })?;
    st.set_capture_device(slot, opened.device_name());
    let resampler = StreamResampler::new(opened.sample_rate())
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let rate = opened.sample_rate() as usize;
    let session = Session {
        format: Format::F32le,
        resampler,
        segmenter,
        remainder: Vec::new(),
        current_utt: None,
        compare: false,
        history_source: match source {
            koe_audio::Source::Mic => "capture-mic",
            koe_audio::Source::Loopback => "capture-loopback",
        },
    };
    let run = CaptureRun {
        device: Some(opened),
        rx,
        cancel,
        meter: levels.then(|| LevelMeter {
            every: (rate / 10).max(1),
            count: 0,
            sum_sq: 0.0,
        }),
        pressed: (mode == Mode::Ptt).then_some(false),
        _slot: guard,
    };
    Ok((session, Some(run)))
}

impl LevelMeter {
    /// 約100msごとに level イベントを返す
    fn feed(&mut self, samples: &[f32]) -> Option<Message> {
        for &x in samples {
            self.sum_sq += (x as f64) * (x as f64);
        }
        self.count += samples.len();
        if self.count < self.every {
            return None;
        }
        let rms = (self.sum_sq / self.count as f64).sqrt();
        self.count = 0;
        self.sum_sq = 0.0;
        Some(msg(
            json!({"type": "level", "rms": (rms * 10000.0).round() / 10000.0}),
        ))
    }
}

/// 録音中の枠を、セッションが終わったら（どの経路でも）空ける
struct CaptureSlotGuard(AppState);

impl Drop for CaptureSlotGuard {
    fn drop(&mut self) {
        self.0.release_capture();
        tracing::info!("サーバ側の録音を終了しました");
    }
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
            SegEvent::Utterance {
                samples,
                standalone,
                ..
            } => {
                let id = if standalone {
                    // VAD が拾わず音量で見つけた発話。VAD の発話の途中に来ることがあるので、別の番号にする
                    let id = st.next_utt_id();
                    let _ = out
                        .send(msg(json!({"type": "speech_start", "utt_id": id})))
                        .await;
                    id
                } else {
                    s.current_utt.take().unwrap_or_else(|| st.next_utt_id())
                };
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
