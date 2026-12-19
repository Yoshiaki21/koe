//! 認識キュー。1本の専用スレッドで、FIFO で1発話ずつ処理する（エンジンを複数のスレッドから同時に呼ばない）。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock, mpsc};

use tokio::sync::oneshot;

use crate::engine::{AsrEngine, EngineError, Transcript};

#[derive(Debug, thiserror::Error)]
pub enum QueueError {
    #[error("モデルがロードされていません")]
    ModelNotLoaded,
    #[error(transparent)]
    Engine(#[from] EngineError),
    #[error("認識キューが停止しています")]
    Closed,
}

#[derive(Debug, Clone)]
pub struct Recognized {
    pub transcript: Transcript,
    /// 認識に使ったモデルの id
    pub model: String,
}

struct Job {
    samples: Vec<f32>,
    reply: oneshot::Sender<Result<Recognized, QueueError>>,
}

type EngineSlot = Arc<RwLock<Option<Arc<dyn AsrEngine>>>>;

#[derive(Clone)]
pub struct RecognitionQueue {
    tx: mpsc::Sender<Job>,
    engine: EngineSlot,
    pending: Arc<AtomicUsize>,
}

impl RecognitionQueue {
    /// 専用スレッドを起動する
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let engine: EngineSlot = Arc::new(RwLock::new(None));
        let pending = Arc::new(AtomicUsize::new(0));
        let (eng, pend) = (engine.clone(), pending.clone());
        std::thread::Builder::new()
            .name("koe-recognizer".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    // 処理中の発話は、取り出した時点のエンジンで最後まで処理する（差し替えはその後）
                    let current = eng.read().unwrap_or_else(|e| e.into_inner()).clone();
                    let result = match current {
                        None => Err(QueueError::ModelNotLoaded),
                        Some(e) => e
                            .transcribe(&job.samples)
                            .map(|t| Recognized {
                                transcript: t,
                                model: e.id().to_string(),
                            })
                            .map_err(QueueError::from),
                    };
                    pend.fetch_sub(1, Ordering::SeqCst);
                    let _ = job.reply.send(result);
                }
            })
            .expect("認識スレッドを起動できません");
        Self {
            tx,
            engine,
            pending,
        }
    }

    /// 発話をキューに入れ、結果を待つ
    pub async fn recognize(&self, samples: Vec<f32>) -> Result<Recognized, QueueError> {
        let (reply, rx) = oneshot::channel();
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(Job { samples, reply }).is_err() {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            return Err(QueueError::Closed);
        }
        rx.await.map_err(|_| QueueError::Closed)?
    }

    /// 待っている発話と処理中の発話の数
    pub fn len(&self) -> usize {
        self.pending.load(Ordering::SeqCst)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// エンジンを差し替える（None でアンロード）
    pub fn set_engine(&self, engine: Option<Arc<dyn AsrEngine>>) {
        *self.engine.write().unwrap_or_else(|e| e.into_inner()) = engine;
    }

    pub fn current_model(&self) -> Option<String> {
        self.engine
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|e| e.id().to_string())
    }
}
