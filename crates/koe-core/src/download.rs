//! Hugging Face などから直接ファイルを取得する。`*.part` に書き込んで、完了したら rename する。

use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::models::{self, ModelPreset};
use crate::paths::Home;

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("通信エラー: {0}")]
    Http(#[from] reqwest::Error),
    #[error("ファイルの書き込みに失敗しました: {0}")]
    Io(#[from] std::io::Error),
    #[error("ダウンロードは中断されました")]
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct Progress {
    /// 取得中のファイル（相対パス）
    pub file: String,
    pub received: u64,
    /// 全体のバイト数（不明なファイルがあるときは分かっている分だけ）
    pub total: u64,
}

pub struct DownloadItem {
    pub url: String,
    pub dest: PathBuf,
    pub label: String,
}

/// プリセットのうち、手元にないファイルを列挙する
pub fn missing_items(home: &Home, preset: &ModelPreset) -> Vec<DownloadItem> {
    preset
        .files
        .iter()
        .filter(|f| !preset.file_path(home, f).is_file())
        .map(|f| DownloadItem {
            url: preset.url(f),
            dest: preset.file_path(home, f),
            label: f.clone(),
        })
        .collect()
}

pub fn vad_item(home: &Home) -> Option<DownloadItem> {
    let dest = models::vad_model_path(home);
    (!dest.is_file()).then(|| DownloadItem {
        url: models::VAD_URL.to_string(),
        dest,
        label: "vad/silero_vad.onnx".to_string(),
    })
}

/// 複数のファイルを順番に取得する。`on_progress` には全体の進捗を渡す。
pub async fn download_all(
    items: &[DownloadItem],
    cancel: &CancellationToken,
    mut on_progress: impl FnMut(&Progress),
) -> Result<(), DownloadError> {
    if items.is_empty() {
        return Ok(());
    }
    let client = reqwest::Client::builder()
        .user_agent(concat!("koe/", env!("CARGO_PKG_VERSION")))
        .build()?;

    // 先に全体のサイズを調べる（進捗表示のため）
    let mut total = 0u64;
    let mut responses = Vec::with_capacity(items.len());
    for item in items {
        let resp = client.get(&item.url).send().await?.error_for_status()?;
        total += resp.content_length().unwrap_or(0);
        responses.push(resp);
    }

    let mut received = 0u64;
    for (item, resp) in items.iter().zip(responses) {
        let part = part_path(&item.dest);
        if let Some(dir) = item.dest.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let result = async {
            let mut file = tokio::fs::File::create(&part).await?;
            let mut stream = resp.bytes_stream();
            loop {
                let chunk = tokio::select! {
                    _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
                    c = stream.next() => c,
                };
                let Some(chunk) = chunk else { break };
                let chunk = chunk?;
                file.write_all(&chunk).await?;
                received += chunk.len() as u64;
                on_progress(&Progress {
                    file: item.label.clone(),
                    received,
                    total,
                });
            }
            file.flush().await?;
            file.sync_all().await?;
            Ok(())
        }
        .await;
        if let Err(e) = result {
            // 壊れたファイルを残さない
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e);
        }
        tokio::fs::rename(&part, &item.dest).await?;
        tracing::info!("取得しました: {}", item.label);
    }
    Ok(())
}

fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}
