//! Hugging Face などから直接ファイルを取得する。`*.part` に書き込んで、完了したら rename する。

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::{StatusCode, header};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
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

/// 途中で切れたときに、続きから取り直す回数
const MAX_RETRIES: u32 = 3;

/// 複数のファイルを順番に取得する。`on_progress` には全体の進捗を渡す。
///
/// フェーズ1.5で修正：以前は全ファイルの GET を先に送ってサイズを調べていたため、
/// 大きいファイルを読んでいる間に残りの接続が CDN に切られ、次のファイルで
/// 「error decoding response body」になっていた。サイズは HEAD で調べ、GET は読む直前に送る。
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
        .connect_timeout(Duration::from_secs(30))
        // 本体の受信が止まったまま待ち続けないように（全体の時間制限ではない）
        .read_timeout(Duration::from_secs(60))
        .build()?;

    // 先に全体のサイズを調べる（進捗表示のため。分からなければ 0 として扱う）
    let mut total = 0u64;
    for item in items {
        let size = tokio::select! {
            _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
            r = head_size(&client, &item.url) => r?,
        };
        total += size.unwrap_or(0);
    }

    let mut received = 0u64;
    for item in items {
        let part = part_path(&item.dest);
        if let Some(dir) = item.dest.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let result = download_one(&client, item, &part, cancel, |n| {
            received += n;
            on_progress(&Progress {
                file: item.label.clone(),
                received,
                total,
            });
        })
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

/// HEAD でファイルのサイズを調べる（リダイレクト先の Content-Length）
async fn head_size(client: &reqwest::Client, url: &str) -> Result<Option<u64>, DownloadError> {
    let resp = client.head(url).send().await?.error_for_status()?;
    Ok(resp
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok()))
}

/// 1ファイルを `part` に取得する。通信が途中で切れたら、続きから取り直す。
/// `on_bytes` には受け取ったバイト数を渡す（続きから取れず最初から取り直した場合は、
/// その分だけ進捗が実際より多めになる）
async fn download_one(
    client: &reqwest::Client,
    item: &DownloadItem,
    part: &Path,
    cancel: &CancellationToken,
    mut on_bytes: impl FnMut(u64),
) -> Result<(), DownloadError> {
    let mut file = tokio::fs::File::create(part).await?;
    let mut have = 0u64;
    let mut attempt = 0u32;
    loop {
        let mut req = client.get(&item.url);
        if have > 0 {
            req = req.header(header::RANGE, format!("bytes={have}-"));
        }
        let result: Result<(), DownloadError> = async {
            let resp = tokio::select! {
                _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
                r = req.send() => r?.error_for_status()?,
            };
            if have > 0 && resp.status() != StatusCode::PARTIAL_CONTENT {
                // 続きからの取得に対応していない：最初から書き直す
                file.set_len(0).await?;
                file.seek(std::io::SeekFrom::Start(0)).await?;
                have = 0;
            }
            let mut stream = resp.bytes_stream();
            loop {
                let chunk = tokio::select! {
                    _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
                    c = stream.next() => c,
                };
                let Some(chunk) = chunk else { break };
                let chunk = chunk?;
                file.write_all(&chunk).await?;
                have += chunk.len() as u64;
                on_bytes(chunk.len() as u64);
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => break,
            Err(DownloadError::Http(e)) if attempt < MAX_RETRIES && is_transient(&e) => {
                attempt += 1;
                tracing::warn!(
                    "{} の取得が途中で切れました。続きから取り直します（{attempt}/{MAX_RETRIES}）: {e}",
                    item.label
                );
                tokio::select! {
                    _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
                    _ = tokio::time::sleep(Duration::from_secs(2 * attempt as u64)) => {}
                }
            }
            Err(e) => return Err(e),
        }
    }
    file.flush().await?;
    file.sync_all().await?;
    Ok(())
}

/// 取り直せば直りそうなエラーか（404 などは取り直さない）
fn is_transient(e: &reqwest::Error) -> bool {
    match e.status() {
        Some(s) => s.is_server_error() || s == StatusCode::TOO_MANY_REQUESTS,
        None => e.is_body() || e.is_decode() || e.is_timeout() || e.is_connect() || e.is_request(),
    }
}

fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// 1回目の GET は途中で切り、Range 付きの2回目で続きを返すサーバ
    async fn flaky_server(body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut gets = 0;
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                let len = body.len();
                if req.starts_with("head") {
                    let h = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {len}\r\nconnection: close\r\n\r\n"
                    );
                    sock.write_all(h.as_bytes()).await.unwrap();
                    continue;
                }
                gets += 1;
                if gets == 1 {
                    let h = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {len}\r\nconnection: close\r\n\r\n"
                    );
                    sock.write_all(h.as_bytes()).await.unwrap();
                    sock.write_all(&body[..len / 3]).await.unwrap();
                    // ここで切る
                } else {
                    let start: usize = req
                        .split("range: bytes=")
                        .nth(1)
                        .and_then(|r| r.split('-').next())
                        .and_then(|v| v.parse().ok())
                        .expect("2回目は Range 付きのはず");
                    let rest = &body[start..];
                    let h = format!(
                        "HTTP/1.1 206 Partial Content\r\ncontent-length: {}\r\ncontent-range: bytes {start}-{}/{len}\r\nconnection: close\r\n\r\n",
                        rest.len(),
                        len - 1
                    );
                    sock.write_all(h.as_bytes()).await.unwrap();
                    sock.write_all(rest).await.unwrap();
                }
            }
        });
        format!("http://{addr}/file.bin")
    }

    #[tokio::test]
    async fn resumes_after_connection_drop() {
        let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let url = flaky_server(body.clone()).await;
        let dir = std::env::temp_dir().join(format!("koe-dl-test-{}", std::process::id()));
        let dest = dir.join("file.bin");
        let items = [DownloadItem {
            url,
            dest: dest.clone(),
            label: "file.bin".into(),
        }];
        let mut last = None;
        download_all(&items, &CancellationToken::new(), |p| {
            last = Some((p.received, p.total))
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(last, Some((body.len() as u64, body.len() as u64)));
        assert!(!part_path(&dest).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
