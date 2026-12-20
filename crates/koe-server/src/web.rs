//! WebUI の静的ファイル（web/ をバイナリに埋め込む）。

use axum::extract::State;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

use crate::state::AppState;

#[derive(RustEmbed)]
#[folder = "../../web/"]
struct Assets;

// デプロイ対応で変更：WebUI を / 以外のパス（/admin など）に置けるようにした。
// パスワード必須のモードでパスワードがなければ出さない
pub async fn static_file(State(st): State<AppState>, uri: Uri) -> Response {
    if crate::api::admin_hidden(&st) {
        return (StatusCode::NOT_FOUND, "見つかりません").into_response();
    }
    let base = st.web.webui_path.as_str();
    let rest = if base == "/" {
        uri.path()
    } else {
        uri.path().strip_prefix(base).unwrap_or("")
    };
    let path = rest.trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    match Assets::get(path) {
        Some(file) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            (
                [
                    (header::CONTENT_TYPE, mime.as_ref().to_string()),
                    (header::CACHE_CONTROL, "no-cache".to_string()),
                ],
                file.data.into_owned(),
            )
                .into_response()
        }
        None => (StatusCode::NOT_FOUND, "見つかりません").into_response(),
    }
}

/// /admin → /admin/（相対パスでファイルを読むため）。出さないときは 404
pub async fn redirect_to_slash(State(st): State<AppState>) -> Response {
    if crate::api::admin_hidden(&st) {
        return (StatusCode::NOT_FOUND, "見つかりません").into_response();
    }
    axum::response::Redirect::to(&format!("{}/", st.web.webui_path)).into_response()
}
