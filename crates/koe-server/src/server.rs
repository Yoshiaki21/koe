//! HTTP サーバの起動とルーティング。

use std::net::SocketAddr;

use anyhow::Context;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware::from_fn_with_state;
use axum::routing::{delete, get, post, put};
use koe_core::paths::Home;

use crate::logging::LogRing;
use crate::state::{AppState, Inner};
use crate::{admin, api, files, models, web};

/// Ctrl+C の後、接続が閉じるのを待つ時間
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

pub fn router(st: AppState) -> Router {
    let client = Router::new()
        .route("/status", get(api::status))
        .route("/transcribe", post(api::transcribe))
        .route("/stream", get(api::stream))
        .route("/capture", get(api::capture))
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
        // 音声ファイルの文字起こしは大きなファイルを受け付ける（本文は一時ファイルに書き出す）
        .route(
            "/transcribe/file",
            post(files::transcribe_file).layer(DefaultBodyLimit::max(files::MAX_FILE_BYTES)),
        )
        .route_layer(from_fn_with_state(st.clone(), api::client_guard));

    let admin_protected = Router::new()
        .route("/models", get(admin::list_models))
        .route("/models/{id}/load", post(admin::load_model))
        .route("/models/unload", post(admin::unload_all))
        .route("/models/{id}/unload", post(admin::unload_model))
        .route("/models/{id}/download/cancel", post(admin::cancel_download))
        .route("/tokens", get(admin::list_tokens).post(admin::create_token))
        .route("/tokens/{id}", delete(admin::revoke_token))
        .route("/config", get(admin::get_config).put(admin::put_config))
        .route("/password", put(admin::set_password))
        .route("/events", get(admin::events))
        .route("/history", get(admin::history))
        .route("/compare/{utt_id}/save", post(admin::save_compare))
        .route("/capture/devices", get(admin::capture_devices))
        .route("/capture/stop", post(admin::stop_capture))
        .route_layer(from_fn_with_state(st.clone(), api::admin_guard));

    let admin_open = Router::new()
        .route("/session", get(admin::session_info))
        .route("/login", post(admin::login))
        .route("/logout", post(admin::logout));

    let v1 = Router::new()
        .route("/health", get(api::health))
        .merge(client)
        .nest("/admin", admin_protected.merge(admin_open));

    Router::new()
        .nest("/api/v1", v1)
        .fallback(get(web::static_file))
        .with_state(st)
}

/// 終了の合図：Ctrl+C（SIGINT）か SIGTERM（systemd・podman・docker の停止）
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// `bind` / `port` は config.toml より優先する（引数か環境変数 KOE_BIND / KOE_PORT）。config.toml には書き戻さない
pub async fn serve(
    home: Home,
    log_level: &str,
    bind: Option<String>,
    port: Option<u16>,
) -> anyhow::Result<()> {
    let ring = LogRing::new();
    let _guard = crate::logging::init_server(log_level, &home.logs_dir(), &ring)
        .context("ログを初期化できません")?;
    let cfg = koe_core::config::load_or_create(&home.config_file())?;
    let bind = bind.unwrap_or_else(|| cfg.server.bind.clone());
    let port = port.unwrap_or(cfg.server.port);
    // IPv6 のアドレスは [] で囲む
    let host = if bind.contains(':') && !bind.starts_with('[') {
        format!("[{bind}]")
    } else {
        bind
    };
    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .context("server.bind / server.port（または KOE_BIND / KOE_PORT）が正しくありません")?;
    let st = Inner::new(home, cfg, ring)?;

    files::clean_tmp(&st);
    models::spawn_autoload(&st);

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("{addr} で待ち受けできません"))?;
    tracing::info!(
        "koe {} を起動しました: http://{addr}/",
        env!("CARGO_PKG_VERSION")
    );
    if !addr.ip().is_loopback() && !st.admin.password_set() {
        tracing::warn!(
            "LAN に公開していますが、管理用パスワードが未設定です。LAN からの管理はできません"
        );
    }
    let shutdown = st.shutdown.clone();
    axum::serve(
        listener,
        router(st).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        // デプロイ対応で変更：SIGTERM（コンテナや systemd の停止）でも終了する
        shutdown_signal().await;
        tracing::info!("終了します");
        // WebUI の SSE などの開いたままの接続を閉じる（これがないと Ctrl+C で終わらなかった）
        shutdown.cancel();
        // それでも残る接続（アップロード中など）があれば、待たずに終わる
        tokio::spawn(async {
            tokio::select! {
                _ = tokio::time::sleep(SHUTDOWN_GRACE) => {
                    tracing::warn!("接続が閉じないので、待たずに終了します");
                }
                _ = tokio::signal::ctrl_c() => {
                    tracing::warn!("もう一度 Ctrl+C が押されたので、すぐに終了します");
                }
            }
            std::process::exit(0);
        });
    })
    .await?;
    Ok(())
}
