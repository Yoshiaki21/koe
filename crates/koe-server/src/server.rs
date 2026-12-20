//! HTTP サーバの起動とルーティング。

use std::net::SocketAddr;

use anyhow::Context;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::routing::{delete, get, post, put};
use koe_core::paths::Home;

use crate::logging::LogRing;
use crate::state::{AppState, Inner, WebOptions};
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
        // パスワード必須のモードでパスワードがなければ、管理 API はすべて 404
        .nest(
            "/admin",
            admin_protected
                .merge(admin_open)
                .route_layer(from_fn_with_state(st.clone(), api::admin_gate)),
        );

    let router = Router::new().nest("/api/v1", v1);
    // デプロイ対応で変更：WebUI を / 以外（/admin など）にも置けるようにした
    let path = st.web.webui_path.clone();
    let router = if path == "/" {
        router.fallback(get(web::static_file))
    } else {
        router
            .route(&path, get(web::redirect_to_slash))
            .route(&format!("{path}/"), get(web::static_file))
            .route(&format!("{path}/{{*file}}"), get(web::static_file))
            .fallback(|| async { (StatusCode::NOT_FOUND, "見つかりません") })
    };
    router.with_state(st)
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

/// serve の引数（環境変数でも指定できる。コンテナ向け）。config.toml より優先し、書き戻さない
#[derive(Debug, Clone, clap::Parser)]
pub struct ServeOptions {
    /// 待ち受けるアドレス（config.toml の server.bind より優先）
    #[arg(long, env = "KOE_BIND")]
    pub bind: Option<String>,
    /// 待ち受けるポート（config.toml の server.port より優先）
    #[arg(long, env = "KOE_PORT")]
    pub port: Option<u16>,
    /// WebUI を置くパス（例 /admin）。/ 以外にすると、それ以外のパス（/ を含む）は API を除いて 404
    #[arg(long, env = "KOE_WEBUI_PATH", default_value = "/")]
    pub webui_path: String,
    /// 管理用パスワードを必須にする：パスワード（環境変数 KOE_ADMIN_PASSWORD）がなければ WebUI と管理 API を出さず、
    /// localhost でも認証を省略しない
    #[arg(long, env = "KOE_ADMIN_REQUIRE_PASSWORD", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    pub admin_require_password: bool,
}

/// WebUI のパスを "/" か "/xxx"（末尾の / なし）にそろえる
fn normalize_webui_path(p: &str) -> anyhow::Result<String> {
    let p = p.trim().trim_end_matches('/');
    if p.is_empty() {
        return Ok("/".into());
    }
    let ok = p.starts_with('/')
        && p[1..].split('/').all(|seg| {
            !seg.is_empty()
                && seg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
        && !(p == "/api" || p.starts_with("/api/"));
    if !ok {
        anyhow::bail!(
            "KOE_WEBUI_PATH が正しくありません: {p}（例 /admin。英数字・-・_ だけ。/api は使えない）"
        );
    }
    Ok(p.to_string())
}

pub async fn serve(home: Home, log_level: &str, opts: ServeOptions) -> anyhow::Result<()> {
    let ring = LogRing::new();
    let _guard = crate::logging::init_server(log_level, &home.logs_dir(), &ring)
        .context("ログを初期化できません")?;
    let cfg = koe_core::config::load_or_create(&home.config_file())?;
    let bind = opts.bind.unwrap_or_else(|| cfg.server.bind.clone());
    let port = opts.port.unwrap_or(cfg.server.port);
    let web = WebOptions {
        webui_path: normalize_webui_path(&opts.webui_path)?,
        require_admin_password: opts.admin_require_password,
    };
    // パスワードは引数では受け取らない（ps などで見えるため）。環境変数だけ
    let env_password = std::env::var("KOE_ADMIN_PASSWORD")
        .ok()
        .filter(|v| !v.is_empty());
    // IPv6 のアドレスは [] で囲む
    let host = if bind.contains(':') && !bind.starts_with('[') {
        format!("[{bind}]")
    } else {
        bind
    };
    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .context("server.bind / server.port（または KOE_BIND / KOE_PORT）が正しくありません")?;
    let st = Inner::new(home, cfg, ring, web, env_password.as_deref())?;

    files::clean_tmp(&st);
    models::spawn_autoload(&st);

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("{addr} で待ち受けできません"))?;
    tracing::info!(
        "koe {} を起動しました: http://{addr}/",
        env!("CARGO_PKG_VERSION")
    );
    if st.web.webui_path != "/" {
        tracing::info!("WebUI は {}/ にあります", st.web.webui_path);
    }
    if st.web.require_admin_password {
        if st.admin.password_set() {
            tracing::info!("管理用パスワードが必須のモードです（WebUI と管理 API を使えます）");
        } else {
            tracing::info!(
                "管理用パスワードが必須のモードで、パスワードがないので WebUI と管理 API は使えません（KOE_ADMIN_PASSWORD で設定）"
            );
        }
    } else if !addr.ip().is_loopback() && !st.admin.password_set() {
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

#[cfg(test)]
mod tests {
    use super::normalize_webui_path;

    #[test]
    fn webui_path() {
        assert_eq!(normalize_webui_path("/").unwrap(), "/");
        assert_eq!(normalize_webui_path("").unwrap(), "/");
        assert_eq!(normalize_webui_path("/admin/").unwrap(), "/admin");
        assert_eq!(normalize_webui_path("/a/b-c_d").unwrap(), "/a/b-c_d");
        for bad in ["admin", "/api", "/api/x", "/a//b", "/a b", "/../x"] {
            assert!(normalize_webui_path(bad).is_err(), "{bad}");
        }
    }
}
