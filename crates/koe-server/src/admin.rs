//! 管理 API（WebUI 用）。

use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Json;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::Stream;
use koe_core::config::{self, Config};
use koe_core::postprocess::PostProcessor;
use serde::Deserialize;
use serde_json::json;

use crate::auth::{self, MIN_PASSWORD_LEN};
use crate::error::ApiError;
use crate::models;
use crate::state::AppState;

// ----------------------------------------------------------------------
// ログイン
// ----------------------------------------------------------------------

/// 認証の状態（WebUI がログイン画面を出すかを決めるため。認証なしで呼べる）
pub async fn session_info(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Json<serde_json::Value> {
    let local = !st.web.require_admin_password
        && st.config().auth.allow_localhost_without_login
        && auth::is_local_request(&addr, &headers);
    let logged_in = auth::same_origin(&headers) && st.admin.session_valid(&headers);
    Json(json!({
        "admin": local || logged_in,
        "localhost_bypass": local,
        "logged_in": logged_in,
        "password_set": st.admin.password_set(),
        // 環境変数で決まっていて、WebUI からは変えられない
        "password_fixed": st.admin.password_fixed(),
    }))
}

#[derive(Deserialize)]
pub struct LoginReq {
    password: String,
}

pub async fn login(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<LoginReq>,
) -> Result<Response, ApiError> {
    if !auth::same_origin(&headers) {
        return Err(ApiError::forbidden(
            "cross_origin",
            "他のサイトからの操作は受け付けません",
        ));
    }
    if !st.admin.password_set() {
        return Err(ApiError::forbidden(
            "admin_password_not_set",
            "管理用パスワードが未設定です。localhost から設定してください",
        ));
    }
    // 照合は1つずつ。失敗したら少し待たせる（総当たりを遅くするため）
    let _guard = st.admin.login_lock.lock().await;
    let st2 = st.clone();
    let ok = tokio::task::spawn_blocking(move || st2.admin.verify_password(&req.password))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    if !ok {
        tokio::time::sleep(Duration::from_secs(1)).await;
        tracing::warn!("管理者のログインに失敗しました");
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "wrong_password",
            "パスワードが違います",
        ));
    }
    let sid = st
        .admin
        .create_session()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    tracing::info!("管理者がログインしました");
    Ok((
        [(
            header::SET_COOKIE,
            auth::session_cookie(&sid, auth::via_https(&headers)),
        )],
        Json(json!({"ok": true})),
    )
        .into_response())
}

pub async fn logout(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(sid) = auth::cookie_value(&headers, auth::SESSION_COOKIE) {
        st.admin.remove_session(&sid);
    }
    (
        [(header::SET_COOKIE, auth::clear_session_cookie())],
        Json(json!({"ok": true})),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct PasswordReq {
    #[serde(default)]
    current: Option<String>,
    new: String,
}

pub async fn set_password(
    State(st): State<AppState>,
    Json(req): Json<PasswordReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if st.admin.password_fixed() {
        return Err(ApiError::conflict(
            "password_fixed",
            "管理用パスワードは環境変数 KOE_ADMIN_PASSWORD で決まっています。変えるときはそちらを直して再起動してください",
        ));
    }
    if req.new.chars().count() < MIN_PASSWORD_LEN {
        return Err(ApiError::bad_request(
            "weak_password",
            format!("パスワードは {MIN_PASSWORD_LEN} 文字以上にしてください"),
        ));
    }
    let _guard = st.admin.login_lock.lock().await;
    let st2 = st.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
        // 変更のときは、今のパスワードも確かめる
        if st2.admin.password_set()
            && !st2
                .admin
                .verify_password(req.current.as_deref().unwrap_or(""))
        {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "wrong_password",
                "今のパスワードが違います",
            ));
        }
        st2.admin
            .set_password(&req.new)
            .map_err(|e| ApiError::internal(e.to_string()))
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;
    if res.is_err() {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    res?;
    tracing::info!("管理用パスワードを設定しました");
    Ok(Json(json!({"ok": true})))
}

// ----------------------------------------------------------------------
// モデル
// ----------------------------------------------------------------------

pub async fn list_models(State(st): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(json!({
        "models": models::list(&st)?,
        "primary": st.queue.current_model(),
        "loaded": st.queue.loaded_models(),
    })))
}

#[derive(Deserialize, Default)]
pub struct LoadReq {
    /// "primary"（既定）または "additional"
    #[serde(rename = "as", default)]
    load_as: Option<String>,
}

pub async fn load_model(
    State(st): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<LoadReq>>,
) -> Result<Response, ApiError> {
    let primary = match body.and_then(|b| b.0.load_as).as_deref() {
        None | Some("primary") => true,
        Some("additional") => false,
        Some(other) => {
            return Err(ApiError::bad_request(
                "bad_request",
                format!("as は primary か additional で指定してください（{other}）"),
            ));
        }
    };
    models::start_load(&st, &id, primary)?;
    Ok((StatusCode::ACCEPTED, Json(json!({"ok": true}))).into_response())
}

pub async fn unload_all(State(st): State<AppState>) -> Json<serde_json::Value> {
    models::unload_all(&st);
    Json(json!({"ok": true}))
}

pub async fn unload_model(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    models::unload_one(&st, &id)?;
    Ok(Json(json!({"ok": true})))
}

pub async fn cancel_download(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    models::cancel_download(&st, &id)?;
    Ok(Json(json!({"ok": true})))
}

// ----------------------------------------------------------------------
// トークン
// ----------------------------------------------------------------------

pub async fn list_tokens(State(st): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({"tokens": st.tokens.list()}))
}

#[derive(Deserialize)]
pub struct CreateTokenReq {
    name: String,
}

pub async fn create_token(
    State(st): State<AppState>,
    Json(req): Json<CreateTokenReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(ApiError::bad_request(
            "bad_name",
            "名前は 1〜100 文字で指定してください",
        ));
    }
    let (info, token) = st
        .tokens
        .create(name)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    tracing::info!("トークンを発行しました: {}（{}）", info.name, info.id);
    // 平文はこの応答にだけ含める
    Ok(Json(json!({"token": token, "info": info})))
}

pub async fn revoke_token(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    match st.tokens.revoke(&id) {
        Ok(true) => {
            tracing::info!("トークンを無効化しました: {id}");
            Ok(Json(json!({"ok": true})))
        }
        Ok(false) => Err(ApiError::not_found("トークンが見つかりません")),
        Err(e) => Err(ApiError::internal(e.to_string())),
    }
}

// ----------------------------------------------------------------------
// 設定
// ----------------------------------------------------------------------

pub async fn get_config(State(st): State<AppState>) -> Json<Config> {
    Json(st.config())
}

pub async fn put_config(
    State(st): State<AppState>,
    Json(new): Json<Config>,
) -> Result<Json<serde_json::Value>, ApiError> {
    new.validate()
        .map_err(|e| ApiError::bad_request("invalid_config", e.to_string()))?;
    let pp = PostProcessor::new(&new.postprocess.replacements)
        .map_err(|e| ApiError::bad_request("invalid_config", e.to_string()))?;
    let path = st.home.config_file();
    let old = st.config();
    // 書き戻してから、メモリ上の設定を差し替える
    let (o, n) = (old.clone(), new.clone());
    tokio::task::spawn_blocking(move || config::save_changes(&path, &o, &n))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let restart_required = old.server != new.server;
    *st.config.write().unwrap_or_else(|e| e.into_inner()) = new;
    *st.postprocess.write().unwrap_or_else(|e| e.into_inner()) = std::sync::Arc::new(pp);
    tracing::info!("設定を更新しました");
    Ok(Json(
        json!({"ok": true, "restart_required": restart_required}),
    ))
}

// ----------------------------------------------------------------------
// サーバ側の録音
// ----------------------------------------------------------------------

/// マイクとループバックに使えるデバイスの一覧
pub async fn capture_devices() -> Result<Json<serde_json::Value>, ApiError> {
    let list = tokio::task::spawn_blocking(koe_audio::list_devices)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
        .map_err(|e| ApiError::internal(format!("デバイスの一覧を取得できません: {e}")))?;
    let devs = |v: &[koe_audio::DeviceInfo]| {
        v.iter()
            .map(|d| json!({"id": d.id, "name": d.name, "default": d.is_default}))
            .collect::<Vec<_>>()
    };
    Ok(Json(json!({
        "backend": list.backend,
        "mic": devs(&list.mic),
        "loopback": devs(&list.loopback),
    })))
}

/// 録音中のセッションを止める
pub async fn stop_capture(State(st): State<AppState>) -> Json<serde_json::Value> {
    let stopped = st.stop_capture();
    if stopped {
        tracing::info!("管理者がサーバ側の録音を止めました");
    }
    Json(json!({"ok": true, "stopped": stopped}))
}

// ----------------------------------------------------------------------
// 比較モード
// ----------------------------------------------------------------------

#[derive(Deserialize)]
pub struct SaveCompareReq {
    reference: String,
}

pub async fn save_compare(
    State(st): State<AppState>,
    Path(utt_id): Path<u64>,
    Json(req): Json<SaveCompareReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let reference = req.reference.trim();
    if reference.is_empty() {
        return Err(ApiError::bad_request(
            "empty_reference",
            "正解テキストを入力してください",
        ));
    }
    let st2 = st.clone();
    let reference = reference.to_string();
    let stem = tokio::task::spawn_blocking(move || st2.save_compare(utt_id, &reference))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))??;
    tracing::info!("比較の音声を testdata に保存しました: {stem}");
    Ok(Json(json!({"ok": true, "name": stem})))
}

// ----------------------------------------------------------------------
// 履歴・イベント
// ----------------------------------------------------------------------

pub async fn history(State(st): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({"history": st.history()}))
}

pub async fn events(
    State(st): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let admin_rx = st.admin_events.subscribe();
    let log_rx = st.logs.subscribe();
    let snapshot = st.logs.snapshot();
    let first = Event::default().data(json!({"type": "logs", "lines": snapshot}).to_string());
    let init = futures_util::stream::once(async move { Ok::<_, Infallible>(first) });
    let rest = futures_util::stream::unfold((admin_rx, log_rx), |(mut a, mut l)| async move {
        loop {
            let data = tokio::select! {
                r = a.recv() => match r {
                    Ok(ev) => serde_json::to_string(&ev).unwrap_or_default(),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return None,
                },
                r = l.recv() => match r {
                    Ok(line) => json!({"type": "log", "line": line}).to_string(),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return None,
                },
            };
            return Some((Ok(Event::default().data(data)), (a, l)));
        }
    });
    use futures_util::StreamExt;
    // Ctrl+C で終了するときに閉じる（開いたままだと graceful shutdown が終わらないため）
    let rest = rest.take_until(st.shutdown.clone().cancelled_owned());
    Sse::new(init.chain(rest)).keep_alive(KeepAlive::default())
}
