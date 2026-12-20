//! 認識キュー。1本の専用スレッドで、FIFO で1発話ずつ処理する（エンジンを複数のスレッドから同時に呼ばない）。
//!
//! 複数のモデルを同時にロードでき、そのうち1つをメインモデルとする。
//! 通常の認識はメインモデルで行い、比較モードではロード済みの全モデルで行う。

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

enum Target {
    Primary,
    Model(String),
}

struct Job {
    samples: Arc<[f32]>,
    target: Target,
    reply: oneshot::Sender<Result<Recognized, QueueError>>,
}

/// ロード済みのエンジン（ロードした順）と、メインモデルの id
#[derive(Default)]
struct Engines {
    list: Vec<Arc<dyn AsrEngine>>,
    primary: Option<String>,
}

impl Engines {
    fn get(&self, id: &str) -> Option<Arc<dyn AsrEngine>> {
        self.list.iter().find(|e| e.id() == id).cloned()
    }
}

#[derive(Clone)]
pub struct RecognitionQueue {
    tx: mpsc::Sender<Job>,
    engines: Arc<RwLock<Engines>>,
    pending: Arc<AtomicUsize>,
}

impl RecognitionQueue {
    /// 専用スレッドを起動する
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let engines: Arc<RwLock<Engines>> = Arc::default();
        let pending = Arc::new(AtomicUsize::new(0));
        let (eng, pend) = (engines.clone(), pending.clone());
        std::thread::Builder::new()
            .name("koe-recognizer".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    // 処理中の発話は、取り出した時点のエンジンで最後まで処理する（差し替えはその後）
                    let current = {
                        let e = eng.read().unwrap_or_else(|e| e.into_inner());
                        match &job.target {
                            Target::Primary => e.primary.as_deref().and_then(|id| e.get(id)),
                            Target::Model(id) => e.get(id),
                        }
                    };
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
            engines,
            pending,
        }
    }

    fn lock_read(&self) -> std::sync::RwLockReadGuard<'_, Engines> {
        self.engines.read().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_write(&self) -> std::sync::RwLockWriteGuard<'_, Engines> {
        self.engines.write().unwrap_or_else(|e| e.into_inner())
    }

    async fn submit(&self, samples: Arc<[f32]>, target: Target) -> Result<Recognized, QueueError> {
        let (reply, rx) = oneshot::channel();
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self
            .tx
            .send(Job {
                samples,
                target,
                reply,
            })
            .is_err()
        {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            return Err(QueueError::Closed);
        }
        rx.await.map_err(|_| QueueError::Closed)?
    }

    /// メインモデルで認識する
    pub async fn recognize(&self, samples: Vec<f32>) -> Result<Recognized, QueueError> {
        self.submit(samples.into(), Target::Primary).await
    }

    /// 指定したモデルで認識する（ファイルの文字起こしでモデルを選ぶため）
    pub async fn recognize_with(
        &self,
        model: &str,
        samples: Vec<f32>,
    ) -> Result<Recognized, QueueError> {
        self.submit(samples.into(), Target::Model(model.to_string()))
            .await
    }

    /// ロード済みの全モデルで認識する（メインモデルが先頭）。モデルごとの結果を返す
    pub async fn recognize_all(
        &self,
        samples: Vec<f32>,
    ) -> Vec<(String, Result<Recognized, QueueError>)> {
        let ids = self.loaded_models();
        let samples: Arc<[f32]> = samples.into();
        // 先に全部キューに入れてから待つ（ほかのセッションの発話が間に入りにくいように）
        let futs: Vec<_> = ids
            .iter()
            .map(|id| self.submit(samples.clone(), Target::Model(id.clone())))
            .collect();
        let results = futures_util::future::join_all(futs).await;
        ids.into_iter().zip(results).collect()
    }

    /// 待っている発話と処理中の発話の数
    pub fn len(&self) -> usize {
        self.pending.load(Ordering::SeqCst)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// エンジンを追加する。同じ id があれば置き換える。
    /// `primary` なら、これをメインにする（メインがなければ、指定によらずメインになる）
    pub fn insert_engine(&self, engine: Arc<dyn AsrEngine>, primary: bool) {
        let id = engine.id().to_string();
        let mut e = self.lock_write();
        e.list.retain(|x| x.id() != id);
        e.list.push(engine);
        if primary || e.primary.is_none() {
            e.primary = Some(id);
        }
    }

    /// エンジンを外す。メインを外したら、残りのうち最も古いものがメインになる
    pub fn remove_engine(&self, id: &str) -> bool {
        let mut e = self.lock_write();
        let before = e.list.len();
        e.list.retain(|x| x.id() != id);
        if e.primary.as_deref() == Some(id) {
            e.primary = e.list.first().map(|x| x.id().to_string());
        }
        e.list.len() != before
    }

    pub fn clear(&self) {
        *self.lock_write() = Engines::default();
    }

    /// ロード済みのモデルをメインにする。ロードされていなければ false
    pub fn set_primary(&self, id: &str) -> bool {
        let mut e = self.lock_write();
        if e.get(id).is_none() {
            return false;
        }
        e.primary = Some(id.to_string());
        true
    }

    /// メインモデルの id
    pub fn current_model(&self) -> Option<String> {
        self.lock_read().primary.clone()
    }

    /// ロード済みのモデルの id（メインが先頭、残りはロードした順）
    pub fn loaded_models(&self) -> Vec<String> {
        let e = self.lock_read();
        let mut ids: Vec<String> = Vec::with_capacity(e.list.len());
        if let Some(p) = &e.primary {
            ids.push(p.clone());
        }
        ids.extend(
            e.list
                .iter()
                .map(|x| x.id().to_string())
                .filter(|id| Some(id) != e.primary.as_ref()),
        );
        ids
    }

    pub fn is_loaded(&self, id: &str) -> bool {
        self.lock_read().get(id).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(&'static str);
    impl AsrEngine for Fake {
        fn id(&self) -> &str {
            self.0
        }
        fn sample_rate(&self) -> u32 {
            16000
        }
        fn transcribe(&self, samples: &[f32]) -> Result<Transcript, EngineError> {
            Ok(Transcript {
                text: format!("{}:{}", self.0, samples.len()),
                decode_ms: 0,
            })
        }
    }

    #[tokio::test]
    async fn primary_and_compare() {
        let q = RecognitionQueue::start();
        assert!(matches!(
            q.recognize(vec![0.0; 3]).await,
            Err(QueueError::ModelNotLoaded)
        ));
        q.insert_engine(Arc::new(Fake("a")), false);
        q.insert_engine(Arc::new(Fake("b")), false);
        assert_eq!(q.current_model().as_deref(), Some("a"));
        assert_eq!(
            q.recognize(vec![0.0; 3]).await.unwrap().transcript.text,
            "a:3"
        );
        assert!(q.set_primary("b"));
        assert_eq!(q.loaded_models(), vec!["b", "a"]);
        let all = q.recognize_all(vec![0.0; 2]).await;
        let texts: Vec<String> = all
            .into_iter()
            .map(|(_, r)| r.unwrap().transcript.text)
            .collect();
        assert_eq!(texts, vec!["b:2", "a:2"]);
        // メインを外すと、残りの最も古いものがメインになる
        assert!(q.remove_engine("b"));
        assert_eq!(q.current_model().as_deref(), Some("a"));
        q.clear();
        assert!(q.current_model().is_none());
        assert!(q.is_empty());
    }
}
