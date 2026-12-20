//! ログ：標準エラー、logs/koe.log（日ごとにローテーション）、WebUI 用の直近のログ（メモリ上）。

use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::time::ChronoLocal;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

/// ログの絞り込み。symphonia の細かい警告（ファイル先頭の余分なバイトなど）は出さない
fn filter(level: &str) -> EnvFilter {
    EnvFilter::new(format!("{level},symphonia_core=error,symphonia=error"))
}

const RING_CAPACITY: usize = 300;

/// 直近のログ（WebUI の状態タブ用）
#[derive(Clone)]
pub struct LogRing {
    lines: Arc<Mutex<VecDeque<String>>>,
    tx: broadcast::Sender<String>,
}

impl LogRing {
    pub fn new() -> Self {
        Self {
            lines: Arc::new(Mutex::new(VecDeque::with_capacity(RING_CAPACITY))),
            tx: broadcast::channel(256).0,
        }
    }

    pub fn snapshot(&self) -> Vec<String> {
        self.lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.tx.subscribe()
    }

    fn push(&self, line: String) {
        let mut l = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        if l.len() >= RING_CAPACITY {
            l.pop_front();
        }
        l.push_back(line.clone());
        let _ = self.tx.send(line);
    }
}

pub struct RingWriter {
    ring: LogRing,
    buf: Vec<u8>,
}

impl Write for RingWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for RingWriter {
    fn drop(&mut self) {
        let text = String::from_utf8_lossy(&self.buf);
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            self.ring.push(line.to_string());
        }
    }
}

impl<'a> MakeWriter<'a> for LogRing {
    type Writer = RingWriter;
    fn make_writer(&'a self) -> Self::Writer {
        RingWriter {
            ring: self.clone(),
            buf: Vec::new(),
        }
    }
}

/// ログの時刻はローカル時刻で出す（UTC だと読みにくいため）
fn local_time() -> ChronoLocal {
    ChronoLocal::new("%Y-%m-%d %H:%M:%S%.3f".into())
}

/// CLI 用：標準エラーだけに出す
pub fn init_stderr(level: &str) {
    tracing_subscriber::fmt()
        .with_timer(local_time())
        .with_env_filter(filter(level))
        .with_writer(std::io::stderr)
        .init();
}

/// サーバ用：標準エラー、ファイル、メモリ上のリングに出す。戻り値の guard は終了まで保持する
pub fn init_server(level: &str, logs_dir: &Path, ring: &LogRing) -> std::io::Result<WorkerGuard> {
    std::fs::create_dir_all(logs_dir)?;
    let appender = tracing_appender::rolling::daily(logs_dir, "koe.log");
    let (file_writer, guard) = tracing_appender::non_blocking(appender);
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_timer(local_time())
                .with_writer(std::io::stderr)
                .with_filter(filter(level)),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_timer(local_time())
                .with_writer(file_writer)
                .with_filter(filter(level)),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_target(false)
                .with_timer(ChronoLocal::new("%m-%d %H:%M:%S".into()))
                .with_writer(ring.clone())
                .with_filter(filter(level)),
        )
        .init();
    Ok(guard)
}
