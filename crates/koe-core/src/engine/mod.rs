//! 認識エンジン。モデルごとに実装する（Kanaria/sherpa-onnx、将来は Haas/ort など）。

mod sherpa;

pub use sherpa::SherpaTransducerEngine;

#[derive(Debug, Clone)]
pub struct Transcript {
    /// エンジンが出力した生のテキスト
    pub text: String,
    pub decode_ms: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("モデルのファイルがありません: {0}")]
    MissingFile(String),
    #[error("モデルを読み込めませんでした（{0}）")]
    Load(String),
    #[error("認識に失敗しました: {0}")]
    Decode(String),
    #[error("対応していないエンジンです: {0}")]
    UnsupportedEngine(String),
}

pub trait AsrEngine: Send + Sync {
    /// 例："kanaria-v1-q8"
    fn id(&self) -> &str;
    fn sample_rate(&self) -> u32;
    /// 1発話分の 16kHz モノラル f32 音声を認識する（同期処理。呼び出し側が spawn_blocking する）
    fn transcribe(&self, samples: &[f32]) -> Result<Transcript, EngineError>;
}

/// プリセットの engine 名に応じてエンジンを作る
pub fn create_engine(
    home: &crate::paths::Home,
    preset: &crate::models::ModelPreset,
    num_threads: i32,
) -> Result<Box<dyn AsrEngine>, EngineError> {
    match preset.engine.as_str() {
        "sherpa-transducer" => Ok(Box::new(SherpaTransducerEngine::new(
            home,
            preset,
            num_threads,
        )?)),
        other => Err(EngineError::UnsupportedEngine(other.to_string())),
    }
}
