//! サーバ全体の状態と、発話の認識（後処理・履歴・デバッグ用の保存）。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use chrono::{DateTime, Local};
use koe_core::config::Config;
use koe_core::paths::Home;
use koe_core::postprocess::PostProcessor;
use koe_core::queue::RecognitionQueue;
use serde::Serialize;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::auth::{AdminAuth, TokenStore};
use crate::error::ApiError;
use crate::logging::LogRing;

const HISTORY_MAX: usize = 200;
/// 比較した発話の音声を保持する件数（testdata への保存用）
const COMPARE_KEEP: usize = 20;

/// WebSocket のクライアントに送る通知
#[derive(Debug, Clone)]
pub enum ClientEvent {
    ModelChanged(String),
    ModelNotLoaded,
}

/// 管理画面（SSE）に送る通知
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AdminEvent {
    /// モデルの状態が変わった（一覧を取り直す）
    Models,
    DownloadProgress {
        model: String,
        file: String,
        received: u64,
        total: u64,
    },
    ModelError {
        model: String,
        message: String,
    },
}

/// 認識結果（WebSocket の final と、/transcribe の応答）
#[derive(Debug, Clone, Serialize)]
pub struct FinalEvent {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub utt_id: u64,
    pub text: String,
    pub raw_text: String,
    pub model: String,
    pub audio_ms: u64,
    pub decode_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryEntry {
    pub time: DateTime<Local>,
    pub utt_id: u64,
    pub source: &'static str,
    pub model: String,
    pub text: String,
    pub raw_text: String,
    pub audio_ms: u64,
    pub decode_ms: u64,
}

/// サーバ側で録音しているセッション（同時に1つまで）
#[derive(Debug, Clone, Serialize)]
pub struct CaptureInfo {
    pub source: &'static str,
    /// デバイスの表示名（開くまでは空）
    pub device: String,
    pub since: DateTime<Local>,
    /// 枠を取るたびに変わる番号（古いセッションが新しい枠を書き換えないように）
    #[serde(skip)]
    pub slot: u64,
    #[serde(skip)]
    pub cancel: CancellationToken,
}

/// ダウンロード中・ロード中などの、ファイルからは分からないモデルの状態
#[derive(Default)]
pub struct ModelRuntime {
    pub downloads: HashMap<String, (CancellationToken, u64, u64)>,
    pub loading: Option<String>,
    pub errors: HashMap<String, String>,
}

pub struct Inner {
    pub home: Home,
    pub config: RwLock<Config>,
    pub postprocess: RwLock<Arc<PostProcessor>>,
    pub queue: RecognitionQueue,
    pub tokens: TokenStore,
    pub admin: AdminAuth,
    pub web: WebOptions,
    pub history: Mutex<VecDeque<HistoryEntry>>,
    pub client_events: broadcast::Sender<ClientEvent>,
    pub admin_events: broadcast::Sender<AdminEvent>,
    pub logs: LogRing,
    pub models: Mutex<ModelRuntime>,
    /// 直近に比較した発話の音声 (utt_id, 音声)
    compare_audio: Mutex<VecDeque<(u64, Vec<f32>)>>,
    capture: Mutex<Option<CaptureInfo>>,
    /// ファイルの文字起こしは同時に1つまで
    pub file_jobs: Arc<tokio::sync::Semaphore>,
    /// 終了の合図（Ctrl+C）。開いたままの接続（SSE・WebSocket・ファイルの文字起こし）はこれで閉じる
    pub shutdown: tokio_util::sync::CancellationToken,
    capture_counter: AtomicU64,
    utt_counter: AtomicU64,
    pub started: Instant,
}

pub type AppState = Arc<Inner>;

/// WebUI と管理の出し方（serve の引数・環境変数で決まる。デプロイ対応で追加）
#[derive(Debug, Clone)]
pub struct WebOptions {
    /// WebUI を置くパス（"/" か "/admin" など。末尾の / なし）
    pub webui_path: String,
    /// 管理用パスワードが必須か（なければ WebUI と管理 API を出さない。localhost でも認証を省略しない）
    pub require_admin_password: bool,
}

impl Default for WebOptions {
    fn default() -> Self {
        Self {
            webui_path: "/".into(),
            require_admin_password: false,
        }
    }
}

impl Inner {
    pub fn new(
        home: Home,
        config: Config,
        logs: LogRing,
        web: WebOptions,
        env_password: Option<&str>,
    ) -> anyhow::Result<AppState> {
        let data = home.data_dir();
        std::fs::create_dir_all(&data)?;
        let postprocess = PostProcessor::new(&config.postprocess.replacements)?;
        let mut admin = AdminAuth::load(data.join("admin.json"))?;
        // パスワード必須のモードでは、環境変数のパスワードだけを使う
        admin.use_env_password(env_password, web.require_admin_password)?;
        Ok(Arc::new(Self {
            tokens: TokenStore::load(data.join("tokens.json"))?,
            admin,
            web,
            home,
            config: RwLock::new(config),
            postprocess: RwLock::new(Arc::new(postprocess)),
            queue: RecognitionQueue::start(),
            history: Mutex::new(VecDeque::new()),
            client_events: broadcast::channel(64).0,
            admin_events: broadcast::channel(256).0,
            logs,
            models: Mutex::new(ModelRuntime::default()),
            compare_audio: Mutex::new(VecDeque::new()),
            capture: Mutex::new(None),
            file_jobs: Arc::new(tokio::sync::Semaphore::new(1)),
            shutdown: tokio_util::sync::CancellationToken::new(),
            capture_counter: AtomicU64::new(0),
            utt_counter: AtomicU64::new(1),
            started: Instant::now(),
        }))
    }

    pub fn config(&self) -> Config {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn next_utt_id(&self) -> u64 {
        self.utt_counter.fetch_add(1, Ordering::SeqCst)
    }

    pub fn history(&self) -> Vec<HistoryEntry> {
        self.history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .rev()
            .cloned()
            .collect()
    }

    /// 1発話を認識し、後処理して結果を返す
    pub async fn recognize_utterance(
        &self,
        utt_id: u64,
        samples: Vec<f32>,
        source: &'static str,
    ) -> Result<FinalEvent, ApiError> {
        let audio_ms = samples.len() as u64 * 1000 / koe_core::audio::SAMPLE_RATE as u64;
        let cfg = self.config();
        let recording = cfg.debug.save_recordings.then(|| samples.clone());
        let r = self.queue.recognize(samples).await?;
        let pp = self
            .postprocess
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let text = pp.apply(&r.transcript.text);
        let ev = FinalEvent {
            kind: "final",
            utt_id,
            text,
            raw_text: r.transcript.text,
            model: r.model,
            audio_ms,
            decode_ms: r.transcript.decode_ms,
        };
        // 認識結果のテキストは、設定で有効にしたときだけログに出す
        if cfg.debug.log_transcripts {
            tracing::info!("認識 #{utt_id}: {}", ev.text);
        } else {
            tracing::debug!(
                "認識 #{utt_id}: 音声 {}ms、処理 {}ms",
                ev.audio_ms,
                ev.decode_ms
            );
        }
        let entry = HistoryEntry {
            time: Local::now(),
            utt_id,
            source,
            model: ev.model.clone(),
            text: ev.text.clone(),
            raw_text: ev.raw_text.clone(),
            audio_ms,
            decode_ms: ev.decode_ms,
        };
        if cfg.debug.save_history {
            self.append_history_file(&entry);
        }
        if let Some(rec) = recording {
            self.save_recording(&entry, &rec);
        }
        {
            let mut h = self.history.lock().unwrap_or_else(|e| e.into_inner());
            if h.len() >= HISTORY_MAX {
                h.pop_front();
            }
            h.push_back(entry);
        }
        Ok(ev)
    }

    /// サーバ側の録音の枠を取る。使用中なら None
    pub fn claim_capture(&self, source: &'static str, cancel: CancellationToken) -> Option<u64> {
        let mut c = self.capture.lock().unwrap_or_else(|e| e.into_inner());
        if c.is_some() {
            return None;
        }
        let slot = self.capture_counter.fetch_add(1, Ordering::Relaxed) + 1;
        *c = Some(CaptureInfo {
            source,
            device: String::new(),
            since: Local::now(),
            slot,
            cancel,
        });
        Some(slot)
    }

    pub fn set_capture_device(&self, slot: u64, device: &str) {
        let mut c = self.capture.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(info) = c.as_mut().filter(|i| i.slot == slot) {
            info.device = device.to_string();
        }
    }

    pub fn release_capture(&self) {
        *self.capture.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn capture_info(&self) -> Option<CaptureInfo> {
        self.capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 管理者が録音を止める。録音中でなければ false
    pub fn stop_capture(&self) -> bool {
        match self.capture_info() {
            Some(c) => {
                c.cancel.cancel();
                true
            }
            None => false,
        }
    }

    /// 比較モード：1発話をロード済みの全モデルで認識し、compare イベントを返す（履歴には入れない）
    pub async fn compare_utterance(&self, utt_id: u64, samples: Vec<f32>) -> serde_json::Value {
        let audio_ms = samples.len() as u64 * 1000 / koe_core::audio::SAMPLE_RATE as u64;
        {
            let mut c = self.compare_audio.lock().unwrap_or_else(|e| e.into_inner());
            if c.len() >= COMPARE_KEEP {
                c.pop_front();
            }
            c.push_back((utt_id, samples.clone()));
        }
        let pp = self
            .postprocess
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let results: Vec<serde_json::Value> = self
            .queue
            .recognize_all(samples)
            .await
            .into_iter()
            .map(|(model, r)| match r {
                Ok(r) => serde_json::json!({
                    "model": model,
                    "text": pp.apply(&r.transcript.text),
                    "raw_text": r.transcript.text,
                    "decode_ms": r.transcript.decode_ms,
                }),
                Err(e) => serde_json::json!({"model": model, "error": e.to_string()}),
            })
            .collect();
        if results.is_empty() {
            return serde_json::json!({"type": "model_not_loaded"});
        }
        serde_json::json!({"type": "compare", "utt_id": utt_id, "audio_ms": audio_ms, "results": results})
    }

    /// 比較した発話の音声と正解テキストを <home>/testdata に保存する。保存したファイル名（拡張子なし）を返す
    pub fn save_compare(&self, utt_id: u64, reference: &str) -> Result<String, ApiError> {
        let samples = self
            .compare_audio
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(id, _)| *id == utt_id)
            .map(|(_, s)| s.clone())
            .ok_or_else(|| {
                ApiError::not_found("この発話の音声は残っていません（直近の20件まで）")
            })?;
        let dir = self.home.root().join("testdata");
        let stem = format!("{}-{utt_id:06}", Local::now().format("%Y%m%d-%H%M%S"));
        let res = std::fs::create_dir_all(&dir)
            .map_err(anyhow::Error::from)
            .and_then(|_| {
                koe_core::audio::write_wav_16k(&dir.join(format!("{stem}.wav")), &samples)
                    .map_err(anyhow::Error::from)
            })
            .and_then(|_| {
                std::fs::write(dir.join(format!("{stem}.txt")), format!("{reference}\n"))
                    .map_err(anyhow::Error::from)
            });
        res.map_err(|e| ApiError::internal(format!("保存できません: {e}")))?;
        Ok(stem)
    }

    fn append_history_file(&self, entry: &HistoryEntry) {
        use std::io::Write;
        let path = self.home.data_dir().join("history.jsonl");
        let res = (|| -> anyhow::Result<()> {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            writeln!(f, "{}", serde_json::to_string(entry)?)?;
            Ok(())
        })();
        if let Err(e) = res {
            tracing::warn!("history.jsonl に書けません: {e}");
        }
    }

    fn save_recording(&self, entry: &HistoryEntry, samples: &[f32]) {
        let dir = self.home.data_dir().join("recordings");
        let name = format!(
            "{}-{:06}.wav",
            entry.time.format("%Y%m%d-%H%M%S"),
            entry.utt_id
        );
        let res = std::fs::create_dir_all(&dir)
            .map_err(anyhow::Error::from)
            .and_then(|_| {
                koe_core::audio::write_wav_16k(&dir.join(name), samples).map_err(Into::into)
            });
        if let Err(e) = res {
            tracing::warn!("録音を保存できません: {e}");
        }
    }
}
