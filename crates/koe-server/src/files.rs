//! 音声ファイルの文字起こし（POST /api/v1/transcribe/file）。
//!
//! - 本文（音声ファイル）を `<home>/data/tmp/` に書き出してから、少しずつ読んで VAD で発話に区切り、認識キューで1発話ずつ認識する。
//!   1発話ずつ入れるので、ほかのセッションの音声入力は最大1発話分しか待たない。
//! - 結果は NDJSON（1行に1つの JSON）で、認識できたところから順に返す。接続が切れたら処理をやめる。
//! - 同時に処理するファイルは1つまで（CPU を占有するため）。結果は認識履歴に入れない（長くなるため）。

use std::path::PathBuf;
use std::time::Instant;

use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use futures_util::StreamExt;
use koe_core::longform::{self, LongformEvent};
use koe_core::models;
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

use crate::error::ApiError;
use crate::state::AppState;

/// 受け付けるファイルの大きさの上限
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024 * 1024;

#[derive(Deserialize)]
pub struct FileQuery {
    /// 使うモデル（ロード済みのものだけ。省略でメインモデル）
    model: Option<String>,
    /// 元のファイル名（形式の手がかりと表示に使う）
    name: Option<String>,
}

/// 一時ファイル。drop で消す
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// 起動時に、前回の残りの一時ファイルを消す
pub fn clean_tmp(st: &AppState) {
    let _ = std::fs::remove_dir_all(st.home.data_dir().join("tmp"));
}

fn line(v: serde_json::Value) -> Bytes {
    let mut s = v.to_string();
    s.push('\n');
    Bytes::from(s)
}

pub async fn transcribe_file(
    State(st): State<AppState>,
    Query(q): Query<FileQuery>,
    body: Body,
) -> Result<Response, ApiError> {
    let model = match q.model.filter(|m| !m.is_empty()) {
        Some(m) if st.queue.is_loaded(&m) => m,
        Some(m) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "model_not_loaded",
                format!("モデル {m} はロードされていません（ロード済みのモデルだけ選べます）"),
            ));
        }
        None => st
            .queue
            .current_model()
            .ok_or_else(ApiError::model_not_loaded)?,
    };
    let vad_model = models::vad_model_path(&st.home);
    if !vad_model.is_file() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "vad_not_ready",
            "VAD のモデルがありません（モデルタブでモデルをロードすると取得されます）",
        ));
    }

    // 本文を一時ファイルに書き出す（長いファイルをメモリに載せないため）
    let name = q.name.unwrap_or_default();
    let ext = std::path::Path::new(&name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()));
    let dir = st.home.data_dir().join("tmp");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let path = dir.join(format!(
        "{}.{}",
        uuid::Uuid::now_v7(),
        ext.as_deref().unwrap_or("bin")
    ));
    let tmp = TempFile(path.clone());
    let mut file = tokio::fs::File::create(&path)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut size = 0usize;
    let mut data = body.into_data_stream();
    while let Some(chunk) = data.next().await {
        let chunk = chunk.map_err(|e| ApiError::bad_request("upload_failed", e.to_string()))?;
        size += chunk.len();
        if size > MAX_FILE_BYTES {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "file_too_large",
                "ファイルが大きすぎます（2GB まで）",
            ));
        }
        file.write_all(&chunk)
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    file.flush()
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    drop(file);
    if size == 0 {
        return Err(ApiError::bad_request("invalid_audio", "ファイルが空です"));
    }

    // 読める形式かを先に確かめる（読めなければ、結果を返し始める前にエラーにする）
    let probe_path = path.clone();
    let probe_ext = ext.clone();
    let info = tokio::task::spawn_blocking(move || {
        let f = std::fs::File::open(&probe_path)?;
        koe_core::audio::AudioStream::open(Box::new(f), probe_ext.as_deref()).map(|s| s.info)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?
    .map_err(|e| ApiError::bad_request("invalid_audio", e.to_string()))?;
    // 同時に1つまで（読めない形式などは、処理中でも先に断れるよう、確かめた後で枠を取る）
    let permit = st.file_jobs.clone().try_acquire_owned().map_err(|_| {
        ApiError::new(
            StatusCode::CONFLICT,
            "file_busy",
            "別のファイルを処理中です。終わってからもう一度送ってください",
        )
    })?;
    tracing::info!(
        "ファイルの文字起こしを始めます（{:.1} MB、モデル {model}）",
        size as f64 / 1e6
    );

    let (out_tx, mut out_rx) = mpsc::channel::<Bytes>(64);
    let _ = out_tx
        .send(line(json!({
            "type": "start", "model": model, "name": name, "duration_ms": info.duration_ms,
        })))
        .await;
    tokio::spawn(run(st, model, path, tmp, permit, out_tx));

    let stream = futures_util::stream::poll_fn(move |cx| {
        out_rx
            .poll_recv(cx)
            .map(|o| o.map(Ok::<_, std::convert::Infallible>))
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "application/x-ndjson; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(stream))
        .map_err(|e| ApiError::internal(e.to_string()))
}

/// 区切りと認識。接続が切れたら（out_tx に送れなくなったら）やめる
async fn run(
    st: AppState,
    model: String,
    path: PathBuf,
    tmp: TempFile,
    _permit: tokio::sync::OwnedSemaphorePermit,
    out_tx: mpsc::Sender<Bytes>,
) {
    let started = Instant::now();
    let cfg = st.config();
    let vad_model = models::vad_model_path(&st.home);
    // 区切りは別スレッドで行い、少しずつ受け取る（先に読み進めすぎないよう、溜める数を絞る）
    let (ev_tx, mut ev_rx) = mpsc::channel::<LongformEvent>(4);
    let vad = cfg.vad.clone();
    let splitter = tokio::task::spawn_blocking(move || {
        longform::split_file(&path, &vad_model, &vad, |ev| {
            ev_tx.blocking_send(ev).is_ok()
        })
    });
    let pp = st
        .postprocess
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let (mut segments, mut decode_ms, mut skipped) = (0usize, 0u64, 0usize);
    let mut failed: Option<(String, String)> = None;
    let mut disconnected = false;
    loop {
        let ev = tokio::select! {
            ev = ev_rx.recv() => match ev {
                Some(ev) => ev,
                None => break,
            },
            _ = st.shutdown.cancelled() => {
                tracing::info!("サーバを終了するので、ファイルの文字起こしをやめました");
                disconnected = true;
                break;
            }
        };
        let msg = match ev {
            LongformEvent::Info(_) => continue,
            LongformEvent::Progress { position_ms } => {
                json!({"type": "progress", "position_ms": position_ms})
            }
            LongformEvent::Piece(p) => {
                let r = match st.queue.recognize_with(&model, p.samples).await {
                    Ok(r) => r,
                    Err(koe_core::queue::QueueError::Engine(e)) => {
                        // 1発話の失敗でファイル全体を止めない（飛ばして数える）
                        tracing::warn!(
                            "発話 {} を認識できませんでした（飛ばします）: {e}",
                            p.index
                        );
                        skipped += 1;
                        continue;
                    }
                    Err(e) => {
                        let code = match e {
                            koe_core::queue::QueueError::ModelNotLoaded => "model_not_loaded",
                            _ => "recognize_failed",
                        };
                        failed = Some((code.into(), e.to_string()));
                        break;
                    }
                };
                decode_ms += r.transcript.decode_ms;
                let text = pp.apply(&r.transcript.text);
                if text.trim().is_empty() {
                    continue;
                }
                segments += 1;
                // 認識結果のテキストは、設定で有効にしたときだけログに出す
                if cfg.debug.log_transcripts {
                    tracing::info!("ファイル {}: {text}", p.index);
                }
                json!({
                    "type": "segment", "index": p.index, "start_ms": p.start_ms, "end_ms": p.end_ms,
                    "text": text, "raw_text": r.transcript.text, "decode_ms": r.transcript.decode_ms,
                })
            }
        };
        if out_tx.send(line(msg)).await.is_err() {
            tracing::info!("接続が切れたので、ファイルの文字起こしをやめました");
            disconnected = true;
            break;
        }
    }
    // 受け取りをやめると、区切りのスレッドも次の送信で止まる
    drop(ev_rx);
    let result = splitter.await;
    if disconnected {
        return;
    }
    let last = match (failed, result) {
        (Some((code, message)), _) => json!({"type": "error", "code": code, "message": message}),
        (None, Ok(Ok(duration_ms))) => {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            tracing::info!(
                "ファイルの文字起こしが終わりました（音声 {} 秒、{segments} 発話、{:.1} 秒）",
                duration_ms / 1000,
                elapsed_ms as f64 / 1000.0
            );
            json!({
                "type": "done", "duration_ms": duration_ms, "segments": segments,
                "skipped": skipped, "decode_ms": decode_ms, "elapsed_ms": elapsed_ms,
            })
        }
        (None, Ok(Err(e))) => {
            json!({"type": "error", "code": "invalid_audio", "message": e.to_string()})
        }
        (None, Err(e)) => json!({"type": "error", "code": "internal", "message": e.to_string()}),
    };
    let _ = out_tx.send(line(last)).await;
    drop(tmp);
}
