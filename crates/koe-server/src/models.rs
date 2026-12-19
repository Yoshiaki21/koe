//! モデルの管理：一覧と状態、取得してからロード、アンロード、中断、state.json。

use std::sync::Arc;

use koe_core::{download, engine, models};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::ApiError;
use crate::state::{AdminEvent, AppState, ClientEvent};

#[derive(Debug, Default, Serialize, Deserialize)]
struct StateFile {
    /// 最後にロードしたモデル
    last_model: Option<String>,
}

fn state_path(st: &AppState) -> std::path::PathBuf {
    st.home.data_dir().join("state.json")
}

/// 起動時に自動でロードするモデル（state.json の値を優先）
pub fn autoload_target(st: &AppState) -> Option<String> {
    let cfg = st.config();
    if !cfg.model.autoload {
        return None;
    }
    let saved = std::fs::read(state_path(st))
        .ok()
        .and_then(|b| serde_json::from_slice::<StateFile>(&b).ok())
        .and_then(|s| s.last_model);
    Some(saved.unwrap_or(cfg.model.active))
}

fn save_last_model(st: &AppState, id: &str) {
    let s = StateFile {
        last_model: Some(id.to_string()),
    };
    let res = serde_json::to_vec_pretty(&s)
        .map_err(anyhow::Error::from)
        .and_then(|b| std::fs::write(state_path(st), b).map_err(Into::into));
    if let Err(e) = res {
        tracing::warn!("state.json を書けません: {e}");
    }
}

#[derive(Debug, Serialize)]
pub struct ModelView {
    pub id: String,
    pub name: String,
    pub engine: String,
    pub repo: String,
    pub revision: String,
    pub files: Vec<String>,
    /// not_downloaded / downloading / downloaded / loading / loaded
    pub state: &'static str,
    pub received: Option<u64>,
    pub total: Option<u64>,
    pub error: Option<String>,
    /// 手元にあるファイルの合計サイズ
    pub size_bytes: u64,
}

pub fn list(st: &AppState) -> Result<Vec<ModelView>, ApiError> {
    let presets = models::load_presets(&st.home).map_err(|e| ApiError::internal(e.to_string()))?;
    let loaded = st.queue.current_model();
    let rt = st.models.lock().unwrap_or_else(|e| e.into_inner());
    Ok(presets
        .into_iter()
        .map(|p| {
            let dl = rt.downloads.get(&p.id);
            let state = if loaded.as_deref() == Some(p.id.as_str()) {
                "loaded"
            } else if rt.loading.as_deref() == Some(p.id.as_str()) {
                "loading"
            } else if dl.is_some() {
                "downloading"
            } else if p.is_downloaded(&st.home) {
                "downloaded"
            } else {
                "not_downloaded"
            };
            let size_bytes = p
                .files
                .iter()
                .filter_map(|f| std::fs::metadata(p.file_path(&st.home, f)).ok())
                .map(|m| m.len())
                .sum();
            ModelView {
                state,
                received: dl.map(|d| d.1),
                total: dl.map(|d| d.2),
                error: rt.errors.get(&p.id).cloned(),
                size_bytes,
                id: p.id,
                name: p.name,
                engine: p.engine,
                repo: p.repo,
                revision: p.revision,
                files: p.files,
            }
        })
        .collect())
}

fn notify(st: &AppState) {
    let _ = st.admin_events.send(AdminEvent::Models);
}

/// 指定したモデルをロードする。手元にファイルがなければ取得してからロードする（バックグラウンドで実行）
pub fn start_load(st: &AppState, id: &str) -> Result<(), ApiError> {
    let preset =
        models::find_preset(&st.home, id).map_err(|e| ApiError::not_found(e.to_string()))?;
    {
        let mut rt = st.models.lock().unwrap_or_else(|e| e.into_inner());
        if rt.loading.is_some() {
            return Err(ApiError::conflict("busy", "別のモデルをロード中です"));
        }
        if rt.downloads.contains_key(id) {
            return Err(ApiError::conflict("busy", "このモデルは取得中です"));
        }
        rt.errors.remove(id);
        let items_needed = !download::missing_items(&st.home, &preset).is_empty()
            || download::vad_item(&st.home).is_some();
        if items_needed {
            rt.downloads
                .insert(id.to_string(), (CancellationToken::new(), 0, 0));
        } else {
            rt.loading = Some(id.to_string());
        }
    }
    notify(st);
    let st = st.clone();
    tokio::spawn(async move {
        if let Err(msg) = load_task(&st, &preset).await {
            tracing::warn!("モデル {} を使えませんでした: {msg}", preset.id);
            let mut rt = st.models.lock().unwrap_or_else(|e| e.into_inner());
            rt.downloads.remove(&preset.id);
            if rt.loading.as_deref() == Some(preset.id.as_str()) {
                rt.loading = None;
            }
            rt.errors.insert(preset.id.clone(), msg.clone());
            drop(rt);
            let _ = st.admin_events.send(AdminEvent::ModelError {
                model: preset.id.clone(),
                message: msg,
            });
        }
        notify(&st);
    });
    Ok(())
}

async fn load_task(st: &AppState, preset: &models::ModelPreset) -> Result<(), String> {
    let id = preset.id.clone();
    // 取得
    let cancel = st
        .models
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .downloads
        .get(&id)
        .map(|d| d.0.clone());
    if let Some(cancel) = cancel {
        let mut items = download::missing_items(&st.home, preset);
        items.extend(download::vad_item(&st.home));
        tracing::info!("モデル {id} を取得します");
        let mut last_pct = u64::MAX;
        let res = download::download_all(&items, &cancel, |p| {
            if let Some(d) = st
                .models
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .downloads
                .get_mut(&id)
            {
                d.1 = p.received;
                d.2 = p.total;
            }
            // 通知は 0.5% ごとに間引く
            let pct = (p.received * 200).checked_div(p.total).unwrap_or(0);
            if pct != last_pct {
                last_pct = pct;
                let _ = st.admin_events.send(AdminEvent::DownloadProgress {
                    model: id.clone(),
                    file: p.file.clone(),
                    received: p.received,
                    total: p.total,
                });
            }
        })
        .await;
        res.map_err(|e| e.to_string())?;
        let mut rt = st.models.lock().unwrap_or_else(|e| e.into_inner());
        rt.downloads.remove(&id);
        if rt.loading.is_some() {
            return Err("別のモデルをロード中のため、取得だけで終えました".into());
        }
        rt.loading = Some(id.clone());
        drop(rt);
        notify(st);
    }

    // ロード（CPU を使うので spawn_blocking で行う）
    tracing::info!("モデル {id} をロードします");
    let (home, p, threads) = (
        st.home.clone(),
        preset.clone(),
        st.config().model.num_threads,
    );
    let t = std::time::Instant::now();
    let eng = tokio::task::spawn_blocking(move || {
        let eng = engine::create_engine(&home, &p, threads)?;
        // 初回の認識は遅いので、ロード直後に無音で1回空打ちしておく
        eng.transcribe(&vec![0.0; koe_core::audio::SAMPLE_RATE as usize])?;
        Ok::<_, engine::EngineError>(eng)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    // 処理中の発話は古いエンジンで終え、その後の発話から新しいエンジンを使う
    st.queue.set_engine(Some(Arc::from(eng)));
    st.models.lock().unwrap_or_else(|e| e.into_inner()).loading = None;
    tracing::info!(
        "モデル {id} をロードしました（{} ms）",
        t.elapsed().as_millis()
    );
    save_last_model(st, &id);
    let _ = st.client_events.send(ClientEvent::ModelChanged(id));
    Ok(())
}

pub fn unload(st: &AppState) {
    if st.queue.current_model().is_some() {
        st.queue.set_engine(None);
        tracing::info!("モデルをアンロードしました");
        let _ = st.client_events.send(ClientEvent::ModelNotLoaded);
        notify(st);
    }
}

pub fn cancel_download(st: &AppState, id: &str) -> Result<(), ApiError> {
    let rt = st.models.lock().unwrap_or_else(|e| e.into_inner());
    match rt.downloads.get(id) {
        Some(d) => {
            d.0.cancel();
            Ok(())
        }
        None => Err(ApiError::not_found("このモデルは取得中ではありません")),
    }
}
